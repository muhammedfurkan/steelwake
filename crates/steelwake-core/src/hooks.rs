//! Lifecycle hooks and response observation.
//!
//! Stages, in request order (see ADR 0006 for which stages exist):
//!
//! 1. **`on_request`** – after routing, before any extraction. Typical use: authentication.
//! 2. *(parts extractors run: `Path`, `Query`, `Headers`, `Service`, ...)*
//! 3. **`pre_parsing`** – before the body is read or parsed.
//! 4. *(body extractor runs: `Body<T>`; raw `Context` handlers read the body lazily)*
//! 5. **`pre_handler`** – after extraction, immediately before the handler. Typical use: permission checks.
//! 6. *(handler runs)*
//! 7. **`on_send`** – after the response (including a rendered error) exists, before it is written.
//! 8. **`on_response`** – observes status, duration, bytes and completion/abort exactly once; cannot modify.
//!
//! `pre_validation`, schema validation and `pre_serialization` arrive with the schema phase;
//! they are intentionally not exposed yet rather than advertised as no-ops.
//!
//! Order: forward hooks run root → leaf, in insertion order within a scope; `on_send` and
//! `on_response` run in the exact reverse. A forward hook that returns [`Flow::Respond`] or an
//! error short-circuits: remaining forward hooks and the handler are skipped, the error is
//! rendered, then `on_send` and `on_response` still run. Hooks of sibling scopes never run.
//! Requests that match no route run only the root scope's `on_send`/`on_response` hooks.

use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::{Method, StatusCode};
use http_body::{Body, Frame, SizeHint};

use crate::body::{BodyError, HttpBody};
use crate::context::RequestHead;
use crate::error::Result;
use crate::response::{IntoResponse, Response};

/// The request, owned by a hook for the duration of the hook.
///
/// A hook must hand the request back through [`HookRequest::proceed`] to continue, or end the
/// request with [`HookRequest::respond`] or an error. Because the request is moved in and out,
/// it is impossible to continue twice or to keep using it after responding.
#[derive(Debug)]
pub struct HookRequest {
    head: RequestHead,
}

impl HookRequest {
    pub(crate) fn new(head: RequestHead) -> Self {
        Self { head }
    }

    pub(crate) fn into_head(self) -> RequestHead {
        self.head
    }

    /// Continue with the (possibly modified) request.
    ///
    /// # Errors
    ///
    /// Never fails; the `Result` lets a hook return the value directly.
    pub fn proceed(self) -> Result<Flow> {
        Ok(Flow::Continue(self))
    }

    /// Stop here and answer with `response` (remaining forward hooks and the handler are skipped).
    ///
    /// # Errors
    ///
    /// Never fails; the `Result` lets a hook return the value directly.
    pub fn respond(self, response: impl IntoResponse) -> Result<Flow> {
        Ok(Flow::Respond(response.into_response()))
    }
}

impl Deref for HookRequest {
    type Target = RequestHead;

    fn deref(&self) -> &RequestHead {
        &self.head
    }
}

impl DerefMut for HookRequest {
    fn deref_mut(&mut self) -> &mut RequestHead {
        &mut self.head
    }
}

/// What a forward hook decides.
#[derive(Debug)]
#[non_exhaustive]
// `Continue` carries the request by value, as the hook API has always passed it; the other variants are small and
// rare. Boxing the request would change a public signature and add an allocation to every hooked request.
#[allow(clippy::large_enum_variant)]
pub enum Flow {
    /// Run the next stage with this request.
    Continue(HookRequest),
    /// Short-circuit with this response.
    Respond(Response),
}

pub(crate) type RequestHook =
    Arc<dyn Fn(HookRequest) -> BoxFuture<'static, Result<Flow>> + Send + Sync>;
pub(crate) type SendHook =
    Arc<dyn Fn(Response) -> BoxFuture<'static, Result<Response>> + Send + Sync>;
pub(crate) type ResponseObserver = Arc<dyn Fn(&ResponseObservation) + Send + Sync>;

pub(crate) fn request_hook<F, Fut>(hook: F) -> RequestHook
where
    F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Flow>> + Send + 'static,
{
    Arc::new(move |req| Box::pin(hook(req)))
}

pub(crate) fn send_hook<F, Fut>(hook: F) -> SendHook
where
    F: Fn(Response) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Response>> + Send + 'static,
{
    Arc::new(move |res| Box::pin(hook(res)))
}

/// Hooks registered in one scope, in insertion order.
#[derive(Default, Clone)]
pub(crate) struct HookSet {
    pub(crate) on_request: Vec<RequestHook>,
    pub(crate) pre_parsing: Vec<RequestHook>,
    pub(crate) pre_handler: Vec<RequestHook>,
    pub(crate) on_send: Vec<SendHook>,
    pub(crate) on_response: Vec<ResponseObserver>,
}

impl HookSet {
    pub(crate) fn extend(&mut self, other: HookSet) {
        self.on_request.extend(other.on_request);
        self.pre_parsing.extend(other.pre_parsing);
        self.pre_handler.extend(other.pre_handler);
        self.on_send.extend(other.on_send);
        self.on_response.extend(other.on_response);
    }
}

/// Hooks flattened for one route: forward lists root → leaf, unwind lists already reversed.
#[derive(Default, Clone)]
pub(crate) struct StageHooks {
    pub(crate) on_request: Vec<RequestHook>,
    pub(crate) pre_parsing: Vec<RequestHook>,
    pub(crate) pre_handler: Vec<RequestHook>,
    pub(crate) on_send: Vec<SendHook>,
    pub(crate) on_response: Arc<[ResponseObserver]>,
}

impl StageHooks {
    /// Flattens scopes given root → leaf.
    pub(crate) fn flatten<'a>(chain: impl Iterator<Item = &'a HookSet>) -> Self {
        let mut flat = HookSet::default();
        for set in chain {
            flat.extend(set.clone());
        }
        flat.on_send.reverse();
        flat.on_response.reverse();
        Self {
            on_request: flat.on_request,
            pre_parsing: flat.pre_parsing,
            pre_handler: flat.pre_handler,
            on_send: flat.on_send,
            on_response: flat.on_response.into(),
        }
    }
}

/// Opaque marker the framework passes to [`crate::Handler::call`]; it exists so that trait can stay public without
/// exposing hook internals. The hooks that apply to the route are read from the request itself.
#[derive(Clone)]
pub struct Stages(pub(crate) ());

impl std::fmt::Debug for Stages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stages").finish_non_exhaustive()
    }
}

/// Runs forward hooks over `head`. `Err` carries the short-circuit response.
pub(crate) async fn run_forward(
    hooks: &[RequestHook],
    mut head: RequestHead,
) -> std::result::Result<RequestHead, Box<Response>> {
    for hook in hooks {
        // The hook owns the request; on a short-circuit only an empty shell remains here.
        let shell = head.hollow();
        match hook(HookRequest::new(std::mem::replace(&mut head, shell))).await {
            Ok(Flow::Continue(req)) => head = req.into_head(),
            Ok(Flow::Respond(response)) => return Err(Box::new(response)),
            Err(error) => return Err(Box::new(error.into_response())),
        }
    }
    Ok(head)
}

/// Runs `on_send` hooks. A failing hook turns the response into an error response and the
/// remaining hooks still run (they observe the final response).
pub(crate) async fn run_send(
    hooks: &[SendHook],
    mut response: Response,
    render: impl Fn(Response) -> Response,
) -> Response {
    for hook in hooks {
        let shell = Response::empty(response.status());
        let current = std::mem::replace(&mut response, shell);
        response = match hook(current).await {
            Ok(next) => next,
            Err(error) => render(error.into_response()),
        };
    }
    response
}

/// How a response ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// The whole body was handed to the transport.
    Completed,
    /// The request was cancelled before a response, or the body stream failed or was dropped early.
    Aborted,
}

/// What `on_response` observers receive, exactly once per request.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ResponseObservation {
    /// The request ID.
    pub request_id: String,
    /// The request method.
    pub method: Method,
    /// The matched route template, or `None` when no route matched.
    pub route: Option<String>,
    /// The response status, or `None` if the request was cancelled before a response existed.
    pub status: Option<StatusCode>,
    /// Time from request receipt to completion/abort.
    pub duration: Duration,
    /// Body bytes produced.
    pub bytes: u64,
    /// Completed or aborted.
    pub outcome: Outcome,
}

struct ObservedState {
    observers: Arc<[ResponseObserver]>,
    request_id: String,
    method: Method,
    route: Option<String>,
    status: Option<StatusCode>,
    started: Instant,
    bytes: AtomicU64,
}

/// Fires the observers once. Dropping without finishing reports `Aborted`.
pub(crate) struct Observed {
    state: Option<Box<ObservedState>>,
}

impl Observed {
    pub(crate) fn start(
        observers: &Arc<[ResponseObserver]>,
        request_id: &str,
        method: &Method,
        started: Instant,
    ) -> Self {
        if observers.is_empty() {
            return Self { state: None };
        }
        Self {
            state: Some(Box::new(ObservedState {
                observers: Arc::clone(observers),
                request_id: request_id.to_owned(),
                method: method.clone(),
                route: None,
                status: None,
                started,
                bytes: AtomicU64::new(0),
            })),
        }
    }

    pub(crate) fn set_route(&mut self, route: &str) {
        if let Some(state) = &mut self.state {
            state.route = Some(route.to_owned());
        }
    }

    /// Switches the observers (the route's hooks replace the root's once a route matched).
    pub(crate) fn retarget(&mut self, observers: &Arc<[ResponseObserver]>) {
        match (&mut self.state, observers.is_empty()) {
            (Some(state), false) => state.observers = Arc::clone(observers),
            (Some(_), true) => self.state = None,
            (None, _) => {}
        }
    }

    fn finish(&mut self, outcome: Outcome) {
        if let Some(state) = self.state.take() {
            let observation = ResponseObservation {
                request_id: state.request_id,
                method: state.method,
                route: state.route,
                status: state.status,
                duration: state.started.elapsed(),
                bytes: state.bytes.load(Ordering::Relaxed),
                outcome,
            };
            for observer in state.observers.iter() {
                observer(&observation);
            }
        }
    }

    /// Wraps the body so the observers fire when it ends, fails or is dropped.
    pub(crate) fn observe(mut self, status: StatusCode, body: HttpBody) -> HttpBody {
        let Some(state) = &mut self.state else {
            return body;
        };
        state.status = Some(status);
        if body.is_end_stream() {
            self.finish(Outcome::Completed);
            return body;
        }
        HttpBody::new(ObservedBody {
            inner: body,
            observed: self,
        })
    }
}

impl Drop for Observed {
    fn drop(&mut self) {
        self.finish(Outcome::Aborted);
    }
}

struct ObservedBody {
    inner: HttpBody,
    observed: Observed,
}

impl Body for ObservedBody {
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<std::result::Result<Frame<Bytes>, BodyError>>> {
        let this = &mut *self;
        let polled = Pin::new(&mut this.inner).poll_frame(cx);
        match &polled {
            Poll::Ready(Some(Ok(frame))) => {
                if let (Some(data), Some(state)) = (frame.data_ref(), &this.observed.state) {
                    state.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                }
                // The transport may stop polling after the final frame, so check for the end here.
                if this.inner.is_end_stream() {
                    this.observed.finish(Outcome::Completed);
                }
            }
            Poll::Ready(None) => this.observed.finish(Outcome::Completed),
            Poll::Ready(Some(Err(_))) => this.observed.finish(Outcome::Aborted),
            Poll::Pending => {}
        }
        polled
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}
