//! The frozen request pipeline, exposed as a Tower [`Service`].
//!
//! Both the real HTTP server and the in-process test client call this exact service, so
//! behaviour is identical on both paths.
//!
//! Order: request ID → in-flight admission → route resolution (404/405/OPTIONS/HEAD) → declared
//! size check → per-route Tower layers → `on_request` hooks → extraction (with `pre_parsing` and
//! `pre_handler` hooks) → handler → error rendering → `on_send` hooks → request-ID header, HEAD
//! body suppression and response observation. The whole routed part runs under the handler
//! deadline and a panic guard.

use std::convert::Infallible;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::header::{ALLOW, CONTENT_LENGTH, CONTENT_TYPE};
use http::request::Parts;
use http::{HeaderValue, Method, StatusCode};
use http_body::Body;
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use tower_service::Service;
use tracing::Instrument;

use crate::body::HttpBody;
use crate::codes;
use crate::config::ServerConfig;
use crate::context::{Context, RequestHead};
use crate::error::{AppError, BoxError};
use crate::hooks::{Observed, StageHooks, run_forward, run_send};
use crate::request_id::{self, RequestIdGenerator};
use crate::response::{IntoResponse, Response};
use crate::router::{Resolution, Route, RouteCore, Router};

/// Admission control for in-flight requests: a counter, not a semaphore. `tokio::sync::Semaphore` takes a lock on its
/// waiter list every time a permit is returned, which on a busy server is one lock shared by every request.
// Keep traffic on the admission counter off the cache lines holding immutable routing state.
#[repr(align(64))]
pub(crate) struct InFlight {
    active: AtomicUsize,
    limit: usize,
}

/// Holds one admission slot until dropped.
struct InFlightGuard<'a>(&'a AtomicUsize);

impl InFlight {
    fn new(limit: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            limit,
        }
    }

    /// Takes a slot without a guard; the caller must [`Self::release`] it exactly once.
    #[cfg(feature = "server")]
    pub(crate) fn acquire(&self) -> bool {
        let mut seen = self.active.load(Ordering::Relaxed);
        loop {
            if seen >= self.limit {
                return false;
            }
            match self.active.compare_exchange_weak(
                seen,
                seen + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(now) => seen = now,
            }
        }
    }

    /// Whether a request would be shed right now (a hint: slots may free or fill the next instant).
    #[cfg(feature = "server")]
    pub(crate) fn is_full(&self) -> bool {
        self.active.load(Ordering::Relaxed) >= self.limit
    }

    #[cfg(feature = "server")]
    pub(crate) fn release(&self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }

    fn try_enter(&self) -> Option<InFlightGuard<'_>> {
        let mut seen = self.active.load(Ordering::Relaxed);
        loop {
            if seen >= self.limit {
                return None;
            }
            match self.active.compare_exchange_weak(
                seen,
                seen + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(InFlightGuard(&self.active)),
                Err(now) => seen = now,
            }
        }
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub(crate) struct Inner {
    pub(crate) router: Router,
    pub(crate) config: Arc<ServerConfig>,
    pub(crate) root_hooks: Arc<StageHooks>,
    pub(crate) in_flight: InFlight,
    pub(crate) ids: RequestIdGenerator,
}

/// The service outer layers wrap: the whole application pipeline (request ID, routing including
/// 404/405/`OPTIONS`, hooks, handler, error rendering). It never fails: errors are responses.
pub type OuterService =
    BoxCloneSyncService<http::Request<HttpBody>, http::Response<HttpBody>, Infallible>;

/// Builds one outer layer around the service below it.
pub(crate) type OuterLayerFn = Arc<dyn Fn(OuterService) -> OuterService + Send + Sync>;

/// The built application as a cheaply clonable Tower service.
#[derive(Clone)]
pub struct AppService {
    pub(crate) inner: Arc<Inner>,
    /// The outer layers (see [`crate::App::outer_layer`]) around the core pipeline, if any.
    pub(crate) outer: Option<OuterService>,
}

impl std::fmt::Debug for AppService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppService").finish_non_exhaustive()
    }
}

/// Per-request routing facts handed to the innermost service through request extensions.
#[derive(Clone)]
struct RouteInput {
    params: Vec<(String, String)>,
    request_id: Arc<str>,
}

/// Renders a pending error into a problem+json response; a no-op for ordinary responses.
pub(crate) fn render(mut response: Response, request_id: &str, config: &ServerConfig) -> Response {
    if let Some(mut error) = response.take_error() {
        if error.status().is_server_error() {
            tracing::error!(
                request_id = %request_id,
                code = error.code(),
                status = error.status().as_u16(),
                cause = error.cause_chain().as_deref().unwrap_or("-"),
                "request failed"
            );
        } else {
            tracing::debug!(
                request_id = %request_id,
                code = error.code(),
                status = error.status().as_u16(),
                "request rejected"
            );
        }
        let body = error.render_body(request_id, config.expose_error_causes);
        let status = error.status();
        let inner = response.parts_mut();
        *inner.status_mut() = status;
        // The error owns its extra headers (Allow, Retry-After, WWW-Authenticate, ...): move the map instead of
        // cloning it and copying it over. Replacing the response's map also drops whatever it held, as `clear` did.
        let headers = inner.headers_mut();
        *headers = error.take_headers();
        if headers.is_empty() {
            *headers = crate::response::single_content_type("application/problem+json");
        } else {
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/problem+json"),
            );
        }
        *inner.body_mut() = HttpBody::from_bytes(body);
    }
    response
}

/// What a route lookup found, with the response already built when nothing matched.
pub(crate) enum Lookup<'r> {
    /// A handler matched: its route, the decoded path parameters and the route template.
    Route(&'r Route, Vec<(String, String)>, &'r str),
    /// No route: the response to send (`OPTIONS`, 405, 404, bad path).
    Unrouted(Unrouted),
}

pub(crate) enum Unrouted {
    NotFound,
    Other(Response),
}

const NO_ROUTE: &str = "No route matches this path.";

impl Unrouted {
    fn into_response(self) -> Response {
        match self {
            Self::NotFound => AppError::not_found(NO_ROUTE).into_response(),
            Self::Other(response) => response,
        }
    }

    #[cfg(feature = "server")]
    pub(crate) fn render(self, id: &str, config: &ServerConfig) -> Response {
        match self {
            Self::NotFound => {
                static MISSING: std::sync::LazyLock<AppError> =
                    std::sync::LazyLock::new(|| AppError::not_found(NO_ROUTE));
                tracing::debug!(request_id = %id, code = MISSING.code(), status = 404u16, "request rejected");
                Response::typed(
                    HttpBody::from_bytes(MISSING.render_body(id, config.expose_error_causes)),
                    "application/problem+json",
                )
                .with_status(StatusCode::NOT_FOUND)
            }
            Self::Other(response) => render(response, id, config),
        }
    }
}

pub(crate) fn lookup<'r>(resolution: Resolution<'r>) -> Lookup<'r> {
    Lookup::Unrouted(Unrouted::Other(match resolution {
        Resolution::Handler {
            route,
            params,
            pattern,
        } => return Lookup::Route(route, params, pattern),
        Resolution::Options { allow } => {
            Response::empty(StatusCode::NO_CONTENT).with_header(ALLOW, allow.clone())
        }
        Resolution::MethodNotAllowed { allow } => AppError::from_code(
            &codes::METHOD_NOT_ALLOWED,
            "The method is not allowed for this path.",
        )
        .with_header(ALLOW, allow.clone())
        .into_response(),
        Resolution::NotFound => return Lookup::Unrouted(Unrouted::NotFound),
        Resolution::BadPath(err) => err.into_response(),
    }))
}

/// The last step of every request: the response as the transport sees it (request-ID header, `HEAD` handling,
/// observation, the span's status and the completion event).
pub(crate) fn complete(
    response: Response,
    request_id: &str,
    is_head: bool,
    observed: Option<Observed>,
    span: &tracing::Span,
    started: Option<Instant>,
    defer_request_id: bool,
) -> http::Response<HttpBody> {
    let mut http_response = response.into_http();
    // A transport that writes the response itself puts the request-ID header on the wire without it passing through
    // the header map (see `crate::h1`).
    if !defer_request_id {
        if let Ok(value) = HeaderValue::from_str(request_id) {
            http_response
                .headers_mut()
                .insert(request_id::HEADER_NAME, value);
        }
    }
    if is_head {
        // Keep the length the GET representation would have, drop the body.
        if !http_response.headers().contains_key(CONTENT_LENGTH) {
            if let Some(exact) = http_response.body().size_hint().exact() {
                http_response
                    .headers_mut()
                    .insert(CONTENT_LENGTH, HeaderValue::from(exact));
            }
        }
        *http_response.body_mut() = HttpBody::empty();
    }
    let status = http_response.status();
    if let Some(observed) = observed {
        let body = std::mem::take(http_response.body_mut());
        *http_response.body_mut() = observed.observe(status, body);
    }

    span.record("status", status.as_u16());
    if let Some(started) = started {
        span.in_scope(|| {
            tracing::debug!(
                elapsed_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "request complete"
            );
        });
    }
    http_response
}

/// Error rendering followed by the scope's `on_send` hooks.
///
/// Futures in this module are kept small on purpose: a request's future is moved a few times on its way to the
/// transport, and every move copies all of its bytes. So the machinery that most requests never use (the hook runners,
/// the Tower layer stack) is boxed at the point of use and costs an allocation only for the requests that need it.
async fn finish(
    hooks: &StageHooks,
    response: Response,
    request_id: &str,
    config: &ServerConfig,
) -> Response {
    let response = render(response, request_id, config);
    if hooks.on_send.is_empty() {
        return response;
    }
    Box::pin(run_send(&hooks.on_send, response, |r| {
        render(r, request_id, config)
    }))
    .await
}

/// [`finish`] for the paths where something went wrong. Building the future inside this function, rather than at the
/// call site, keeps its state out of the (hot) caller's own future.
#[inline(never)]
fn finish_cold<'a>(
    hooks: &'a StageHooks,
    response: Response,
    request_id: &'a str,
    config: &'a ServerConfig,
) -> BoxFuture<'a, Response> {
    Box::pin(finish(hooks, response, request_id, config))
}

pin_project_lite::pin_project! {
    /// Runs `work` under the panic guard and the handler deadline, as one future that holds `work` exactly once.
    ///
    /// (Wrapping it in `async fn`s, `FutureExt::catch_unwind` and `tokio::time::timeout` instead stores the future
    /// several times over, because every wrapper keeps its argument next to the local it is moved into. The request
    /// future was 8 KiB that way, and it is moved a few times per request.)
    ///
    /// The timer is created only when `work` returns `Pending`, and the deadline is measured from that moment:
    /// `tokio::time::timeout` allocates a timer entry up front, and registering and removing it takes a lock shared by
    /// every task on the runtime. A handler that finishes on its first poll, as most do, never needed it. The part of
    /// a handler that runs before its first `.await` is synchronous and cannot be interrupted by a deadline anyway.
    pub(crate) struct Guarded<F> {
        #[pin]
        work: F,
        limit: Duration,
        catch_panics: bool,
        sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    }
}

/// How guarded work ended.
pub(crate) enum Guard<T> {
    Done(T),
    Panicked,
    Elapsed,
}

impl<F> Guarded<F> {
    pub(crate) fn new(work: F, limit: Duration, catch_panics: bool) -> Self {
        Self {
            work,
            limit,
            catch_panics,
            sleep: None,
        }
    }
}

impl<F: Future> Future for Guarded<F> {
    type Output = Guard<F::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let mut this = self.project();
        let polled = if *this.catch_panics {
            // After a panic the future is never polled again: the caller drops it.
            match std::panic::catch_unwind(AssertUnwindSafe(|| this.work.as_mut().poll(cx))) {
                Ok(polled) => polled,
                Err(_) => return Poll::Ready(Guard::Panicked),
            }
        } else {
            this.work.as_mut().poll(cx)
        };
        if let Poll::Ready(output) = polled {
            return Poll::Ready(Guard::Done(output));
        }
        let limit = *this.limit;
        let sleep = this
            .sleep
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        match sleep.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(Guard::Elapsed),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The routed pipeline: hooks, extraction, handler, rendering, `on_send`.
async fn pipeline(
    core: &Arc<RouteCore>,
    config: &Arc<ServerConfig>,
    parts: Parts,
    params: Vec<(String, String)>,
    request_id: &Arc<str>,
    body: HttpBody,
) -> Response {
    let head = RequestHead::new(parts, params, Arc::clone(core), Arc::clone(request_id));
    let forwarded = if core.hooks.on_request.is_empty() {
        Ok(head)
    } else {
        Box::pin(run_forward(&core.hooks.on_request, head)).await
    };
    let response = match forwarded {
        Err(response) => *response,
        Ok(head) => {
            core.handler
                .call(Context::from_parts(head, Some(body)))
                .await
        }
    };
    finish(&core.hooks, response, request_id, config).await
}

/// A route with Tower layers: the request goes through them into [`PipelineService`]. Boxed in here so that its state
/// is not part of the future of the (far more common) route without layers.
#[inline(never)]
fn layered<'a>(
    core: &'a Arc<RouteCore>,
    layers: &'a BoxCloneSyncService<http::Request<HttpBody>, http::Response<HttpBody>, BoxError>,
    config: &'a Arc<ServerConfig>,
    parts: Parts,
    params: Vec<(String, String)>,
    request_id: &'a Arc<str>,
    body: HttpBody,
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        let mut request = http::Request::from_parts(parts, body);
        request.extensions_mut().insert(RouteInput {
            params,
            request_id: Arc::clone(request_id),
        });
        match layers.clone().oneshot(request).await {
            Ok(response) => Response::from_http(response),
            Err(error) => {
                let response = layer_error(error).into_response();
                finish(&core.hooks, response, request_id, config).await
            }
        }
    })
}

/// The innermost Tower service for a route; Tower layers wrap this.
#[derive(Clone)]
pub(crate) struct PipelineService {
    pub(crate) core: Arc<RouteCore>,
    pub(crate) config: Arc<ServerConfig>,
}

impl Service<http::Request<HttpBody>> for PipelineService {
    type Response = http::Response<HttpBody>;
    type Error = BoxError;
    type Future = BoxFuture<'static, Result<Self::Response, BoxError>>;

    fn poll_ready(&mut self, _cx: &mut TaskContext<'_>) -> Poll<Result<(), BoxError>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<HttpBody>) -> Self::Future {
        let core = Arc::clone(&self.core);
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let (mut parts, body) = request.into_parts();
            let Some(input) = parts.extensions.remove::<RouteInput>() else {
                return Err(BoxError::from(
                    "route input missing from request extensions",
                ));
            };
            let response =
                pipeline(&core, &config, parts, input.params, &input.request_id, body).await;
            Ok(response.into_http())
        })
    }
}

/// Maps an error returned by a Tower layer into a sanitised application error.
fn layer_error(error: BoxError) -> AppError {
    let error = match error.downcast::<AppError>() {
        Ok(app) => return *app,
        Err(other) => other,
    };
    if error.is::<tower::timeout::error::Elapsed>() {
        return AppError::deadline_exceeded();
    }
    if error.is::<tower::load_shed::error::Overloaded>() {
        return AppError::overloaded();
    }
    AppError::internal(error)
}

impl AppService {
    pub(crate) fn new(router: Router, config: ServerConfig, root_hooks: StageHooks) -> Self {
        let in_flight = InFlight::new(config.max_in_flight);
        Self {
            inner: Arc::new(Inner {
                router,
                config: Arc::new(config),
                root_hooks: Arc::new(root_hooks),
                in_flight,
                ids: RequestIdGenerator::new(),
            }),
            outer: None,
        }
    }

    /// Wraps the whole pipeline in `layers` (the first is outermost).
    pub(crate) fn with_outer(self, layers: &[OuterLayerFn]) -> Self {
        if layers.is_empty() {
            return self;
        }
        let core = Self {
            inner: Arc::clone(&self.inner),
            outer: None,
        };
        let mut service: OuterService = BoxCloneSyncService::new(core);
        for layer in layers.iter().rev() {
            service = layer(service);
        }
        Self {
            inner: self.inner,
            outer: Some(service),
        }
    }

    /// The effective server configuration.
    pub fn config(&self) -> &ServerConfig {
        &self.inner.config
    }

    /// Every registered `(method, full path pattern)` pair.
    pub fn routes(&self) -> Vec<(Method, String)> {
        self.inner
            .router
            .routes()
            .map(|(m, p)| (m.clone(), p.to_owned()))
            .collect()
    }

    pub(crate) async fn handle(&self, parts: Parts, body: HttpBody) -> http::Response<HttpBody> {
        let started = Instant::now();
        let request_id: Arc<str> =
            request_id::from_headers(&parts.headers).unwrap_or_else(|| self.inner.ids.next());
        let is_head = parts.method == Method::HEAD;
        let method = parts.method.clone();
        let mut observed = Observed::start(
            &self.inner.root_hooks.on_response,
            &request_id,
            &method,
            started,
        );

        // One span per request. Its fields are the request ID, the method, the route *template* (never the raw
        // URL: paths and queries can carry identifiers and secrets) and the final status, so every event a
        // handler logs inside it is correlated with the `x-request-id` response header.
        let span = tracing::info_span!(
            "http.request",
            request_id = %request_id,
            method = %method,
            route = tracing::field::Empty,
            status = tracing::field::Empty,
        );
        let response = self
            .dispatch(parts, body, &request_id, &mut observed)
            .instrument(span.clone())
            .await;

        complete(
            response,
            &request_id,
            is_head,
            Some(observed),
            &span,
            Some(started),
            false,
        )
    }

    /// A response produced before any route ran (404, 405, OPTIONS, overload, bad path).
    async fn unrouted(&self, response: Response, request_id: &str) -> Response {
        finish(
            &self.inner.root_hooks,
            response,
            request_id,
            &self.inner.config,
        )
        .await
    }

    /// [`Self::unrouted`], boxed inside this function for the same reason as [`finish_cold`].
    #[inline(never)]
    fn unrouted_cold<'a>(
        &'a self,
        response: Response,
        request_id: &'a str,
    ) -> BoxFuture<'a, Response> {
        Box::pin(self.unrouted(response, request_id))
    }

    async fn dispatch(
        &self,
        parts: Parts,
        body: HttpBody,
        request_id: &Arc<str>,
        observed: &mut Observed,
    ) -> Response {
        let config = &self.inner.config;
        let Some(_permit) = self.inner.in_flight.try_enter() else {
            return self
                .unrouted_cold(AppError::overloaded().into_response(), request_id)
                .await;
        };
        if !parts.uri.path().starts_with('/') {
            let response = AppError::bad_request("Unsupported request target.").into_response();
            return self.unrouted_cold(response, request_id).await;
        }

        let (route, params) =
            match lookup(self.inner.router.resolve(&parts.method, parts.uri.path())) {
                Lookup::Route(route, params, pattern) => {
                    tracing::Span::current().record("route", pattern);
                    observed.set_route(pattern);
                    observed.retarget(&route.core.hooks.on_response);
                    (route, params)
                }
                Lookup::Unrouted(response) => {
                    return self
                        .unrouted_cold(response.into_response(), request_id)
                        .await;
                }
            };

        let max_body = config.max_body_bytes;
        let declared = parts
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        if declared.is_some_and(|len| len > max_body as u64) {
            let response = AppError::payload_too_large(max_body).into_response();
            return finish_cold(&route.core.hooks, response, request_id, config).await;
        }

        let work = async {
            match &route.layered {
                None => pipeline(&route.core, config, parts, params, request_id, body).await,
                Some(layers) => {
                    layered(&route.core, layers, config, parts, params, request_id, body).await
                }
            }
        };

        let hooks = &route.core.hooks;
        match Guarded::new(work, config.handler_deadline, config.catch_panics).await {
            Guard::Done(response) => response,
            Guard::Panicked => {
                tracing::error!("handler panicked; returning a sanitised 500");
                let response = AppError::internal("handler panicked").into_response();
                finish_cold(hooks, response, request_id, config).await
            }
            Guard::Elapsed => {
                let response = AppError::deadline_exceeded().into_response();
                finish_cold(hooks, response, request_id, config).await
            }
        }
    }
}

impl<B> Service<http::Request<B>> for AppService
where
    B: Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = BoxFuture<'static, Result<Self::Response, Infallible>>;

    /// Always ready: overload is shed per request with `503` rather than by
    /// holding the caller, so a ready service never blocks a connection.
    fn poll_ready(&mut self, _cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<B>) -> Self::Future {
        let service = self.clone();
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            // The body limit lives here, not in the server, so every caller gets it.
            let body = HttpBody::new_limited(body, service.inner.config.max_body_bytes);
            match service.outer {
                None => Ok(service.handle(parts, body).await),
                Some(outer) => {
                    match Box::pin(outer.oneshot(http::Request::from_parts(parts, body))).await {
                        Ok(response) => Ok(response),
                        Err(never) => match never {},
                    }
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_flight_admits_up_to_the_limit_and_frees_slots_on_drop() {
        let gate = InFlight::new(2);
        let first = gate.try_enter().expect("first slot");
        let second = gate.try_enter().expect("second slot");
        assert!(gate.try_enter().is_none(), "the third request is shed");
        drop(first);
        let third = gate.try_enter().expect("a freed slot is reusable");
        assert!(gate.try_enter().is_none());
        drop((second, third));
        assert_eq!(gate.active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn in_flight_never_exceeds_the_limit_under_contention() {
        let gate = Arc::new(InFlight::new(3));
        let peak = Arc::new(AtomicUsize::new(0));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (gate, peak) = (Arc::clone(&gate), Arc::clone(&peak));
                std::thread::spawn(move || {
                    for _ in 0..20_000 {
                        if let Some(guard) = gate.try_enter() {
                            let now = gate.active.load(Ordering::SeqCst);
                            peak.fetch_max(now, Ordering::SeqCst);
                            drop(guard);
                        }
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("worker thread");
        }
        assert!(peak.load(Ordering::SeqCst) <= 3, "limit exceeded");
        assert_eq!(gate.active.load(Ordering::SeqCst), 0, "slot leaked");
    }
}
