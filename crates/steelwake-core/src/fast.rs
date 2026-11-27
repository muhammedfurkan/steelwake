//! The network server's per-request entry point, with a short path for the common request.
//!
//! Going through `TowerToHyperService`, an async block and `AppService::handle` costs an allocation of several
//! kilobytes per request and a copy of that state each time it is moved. Most requests need none of the machinery
//! that justifies it (outer layers, Tower layers on the route, `on_request`/`on_send`/`on_response` hooks, an error
//! before routing). For those the work is decided synchronously, here, and what is left to poll is one small future:
//! the handler, under the panic guard and the handler deadline. Everything else takes the general path
//! ([`AppService::handle`]), which has the same behaviour by construction and is the one the in-process test client
//! always uses; `tests/` exercise both over a real socket.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};
use std::time::Instant;

use futures_util::future::BoxFuture;
use http::Method;
use http::header::CONTENT_LENGTH;
use hyper::body::Incoming;
use pin_project_lite::pin_project;

use crate::body::HttpBody;
use crate::context::{Context, LazyHead, RequestHead};
use crate::error::AppError;
use crate::request_id;
use crate::response::{IntoResponse, Response};
use crate::service::{AppService, Guard, Guarded, Lookup, complete, lookup, render};
use crate::signals::ConnInfo;

/// What every request of one connection shares. One `Arc` of it is cloned per request, and no other connection
/// touches that reference count.
pub(crate) struct ConnShared {
    pub(crate) app: AppService,
    /// The TCP peer and the shutdown signals, made visible to handlers through the request extensions.
    pub(crate) conn: Arc<ConnInfo>,
}

/// The Hyper service of one connection.
#[derive(Clone)]
pub(crate) struct ConnService(pub(crate) Arc<ConnShared>);

/// Holds one in-flight admission slot, and the connection state it was taken from, until dropped.
struct Admission(Arc<ConnShared>);

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.app.inner.in_flight.release();
    }
}

/// What the connection loop of [`crate::h1`] knows about a request whose header map it has not built.
pub(crate) struct Lazy {
    pub(crate) head: LazyHead,
    /// The valid `X-Request-Id` the client sent, if any.
    pub(crate) request_id: Option<Arc<str>>,
}

pin_project! {
    #[project = CallProj]
    pub(crate) enum CallFuture {
        /// The common request: a routed handler with nothing around it.
        Fast {
            #[pin]
            work: Guarded<BoxFuture<'static, Response>>,
            admission: Admission,
            request_id: Arc<str>,
            span: tracing::Span,
            is_head: bool,
            started: Option<Instant>,
            // The transport writes the request-ID header itself.
            defer_id: bool,
        },
        /// A request that matched no route, answered without ever being polled.
        Unrouted {
            response: Option<http::Response<HttpBody>>,
            request_id: Arc<str>,
        },
        /// Anything else: the general pipeline.
        General {
            fut: BoxFuture<'static, Result<http::Response<HttpBody>, Infallible>>,
        },
    }
}

impl hyper::service::Service<http::Request<Incoming>> for ConnService {
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = CallFuture;

    fn call(&self, request: http::Request<Incoming>) -> CallFuture {
        self.dispatch(request)
    }
}

/// A request body the short path can take over: either Hyper's streaming body, or bytes the connection loop of
/// [`crate::h1`] has already read.
pub(crate) trait RequestBody: Sized {
    /// The body as the handler sees it, limited to `limit` bytes.
    fn into_http_body(self, limit: usize) -> HttpBody;
}

impl RequestBody for Incoming {
    fn into_http_body(self, limit: usize) -> HttpBody {
        HttpBody::new_limited(self, limit)
    }
}

impl RequestBody for HttpBody {
    /// Already in memory, and already known to be within the limit.
    fn into_http_body(self, _limit: usize) -> HttpBody {
        self
    }
}

impl ConnService {
    fn dispatch(&self, request: http::Request<Incoming>) -> CallFuture {
        let (parts, body) = request.into_parts();
        match self.try_fast(parts, body, None) {
            Ok(call) => call,
            Err((mut parts, body)) => {
                let shared = &self.0;
                // Whatever can look at the request (outer layers, Tower layers, hooks) sees the connection's entries in
                // the extensions from the start, and `RouteInput` is added next to them.
                shared.conn.insert_into(&mut parts.extensions);
                let mut app = shared.app.clone();
                let request = http::Request::from_parts(parts, body);
                CallFuture::General {
                    fut: Box::pin(tower_service::Service::call(&mut app, request)),
                }
            }
        }
    }

    /// Takes the request through the short path if it qualifies; hands it back untouched if it needs the general
    /// pipeline (outer layers, Tower layers, hooks, an error before routing).
    // The declined request is returned by value: it is the rare outcome, and boxing it would cost an allocation on
    // exactly the path that already takes the general pipeline.
    #[allow(clippy::result_large_err)]
    pub(crate) fn try_fast<B: RequestBody>(
        &self,
        mut parts: http::request::Parts,
        body: B,
        lazy: Option<Lazy>,
    ) -> Result<CallFuture, (http::request::Parts, B)> {
        let shared = &self.0;
        let inner = &*shared.app.inner;
        let config = &inner.config;

        // The conditions under which the general pipeline would add anything to what the handler does.
        let eligible = shared.app.outer.is_none()
            && !inner.in_flight.is_full()
            && parts.uri.path().starts_with('/')
            && parts
                .headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .is_none_or(|len| len <= config.max_body_bytes as u64);
        if eligible {
            match lookup(inner.router.resolve(&parts.method, parts.uri.path())) {
                Lookup::Route(route, params, pattern) => {
                    let hooks = &route.core.hooks;
                    if route.layered.is_none()
                        && hooks.on_request.is_empty()
                        && hooks.on_send.is_empty()
                        && hooks.on_response.is_empty()
                        && inner.in_flight.acquire()
                    {
                        let admission = Admission(Arc::clone(shared));
                        let defer_id = lazy.is_some();
                        let client_id = lazy.as_ref().map(|lazy| lazy.request_id.clone());
                        let (request_id, span, started) = begin(inner, &parts, client_id);
                        span.record("route", pattern);
                        let is_head = parts.method == Method::HEAD;
                        let body = body.into_http_body(config.max_body_bytes);
                        // What handlers may read from the request extensions: the TCP peer and the shutdown signals.
                        // The map is built only if the request's extensions are looked at. Hyper adds an entry of
                        // its own to an upgrade request: that one gets the general treatment.
                        let core = Arc::clone(&route.core);
                        let head_id = Arc::clone(&request_id);
                        let head = if parts.extensions.is_empty() {
                            RequestHead::with_conn(
                                parts,
                                params,
                                core,
                                head_id,
                                Arc::clone(&shared.conn),
                            )
                        } else {
                            shared.conn.insert_into(&mut parts.extensions);
                            RequestHead::new(parts, params, core, head_id)
                        };
                        let head = match lazy {
                            Some(lazy) => head.with_lazy_headers(lazy.head),
                            None => head,
                        };
                        let work = route
                            .core
                            .handler
                            .call(Context::from_parts(head, Some(body)));
                        return Ok(CallFuture::Fast {
                            work: Guarded::new(work, config.handler_deadline, config.catch_panics),
                            admission,
                            request_id,
                            span,
                            is_head,
                            started,
                            defer_id,
                        });
                    }
                }
                Lookup::Unrouted(response)
                    if inner.root_hooks.on_send.is_empty()
                        && inner.root_hooks.on_response.is_empty() =>
                {
                    let defer_id = lazy.is_some();
                    let client_id = lazy.as_ref().map(|lazy| lazy.request_id.clone());
                    let (request_id, span, started) = begin(inner, &parts, client_id);
                    let _entered = span.enter();
                    let response = render(response, &request_id, config);
                    return Ok(CallFuture::Unrouted {
                        response: Some(complete(
                            response,
                            &request_id,
                            parts.method == Method::HEAD,
                            None,
                            &span,
                            started,
                            defer_id,
                        )),
                        request_id,
                    });
                }
                Lookup::Unrouted(_) => {}
            }
        }

        Err((parts, body))
    }
}

/// The request ID, the span and (when someone is listening for it) the start time of a request.
///
/// `client_id` is the client's ID when the caller has already looked at the headers (`Some(None)`: there is none).
fn begin(
    inner: &crate::service::Inner,
    parts: &http::request::Parts,
    client_id: Option<Option<Arc<str>>>,
) -> (Arc<str>, tracing::Span, Option<Instant>) {
    let request_id: Arc<str> = client_id
        .unwrap_or_else(|| request_id::from_headers(&parts.headers))
        .unwrap_or_else(|| inner.ids.next());
    let started = tracing::enabled!(tracing::Level::DEBUG).then(Instant::now);
    // One span per request, as in the general pipeline (see `AppService::handle`), unless no subscriber wants spans
    // at this level: then it would be built only to be thrown away.
    let span = if tracing::level_enabled!(tracing::Level::INFO) {
        tracing::info_span!(
            "http.request",
            request_id = %request_id,
            method = %parts.method,
            route = tracing::field::Empty,
            status = tracing::field::Empty,
        )
    } else {
        tracing::Span::none()
    };
    (request_id, span, started)
}

impl CallFuture {
    /// The ID of the request, for a future of the short path (the general pipeline owns its own).
    pub(crate) fn request_id(&self) -> Option<&Arc<str>> {
        match self {
            Self::Fast { request_id, .. } | Self::Unrouted { request_id, .. } => Some(request_id),
            Self::General { .. } => None,
        }
    }
}

impl Future for CallFuture {
    type Output = Result<http::Response<HttpBody>, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        match self.project() {
            CallProj::General { fut } => fut.as_mut().poll(cx),
            CallProj::Unrouted { response, .. } => {
                Poll::Ready(Ok(response.take().unwrap_or_else(|| {
                    // Polled again after completing: a contract violation by the caller, answered rather than panicked.
                    let mut gone = http::Response::new(HttpBody::empty());
                    *gone.status_mut() = http::StatusCode::INTERNAL_SERVER_ERROR;
                    gone
                })))
            }
            CallProj::Fast {
                work,
                admission,
                request_id,
                span,
                is_head,
                started,
                defer_id,
            } => {
                // The span stays entered for the whole poll: the handler's events, error rendering and the
                // completion event all belong to the request.
                let _entered = span.enter();
                let outcome = match work.poll(cx) {
                    Poll::Ready(outcome) => outcome,
                    Poll::Pending => return Poll::Pending,
                };
                let response = match outcome {
                    Guard::Done(response) => response,
                    Guard::Panicked => {
                        tracing::error!("handler panicked; returning a sanitised 500");
                        AppError::internal("handler panicked").into_response()
                    }
                    Guard::Elapsed => AppError::deadline_exceeded().into_response(),
                };
                let response = render(response, request_id, &admission.0.app.inner.config);
                Poll::Ready(Ok(complete(
                    response, request_id, *is_head, None, span, *started, *defer_id,
                )))
            }
        }
    }
}
