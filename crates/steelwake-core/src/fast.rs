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

use crate::body::{HttpBody, IdleTimeout};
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

/// The connection driver has validated framing and kept the request bytes for lazy header access.
pub(crate) struct BufferedHead<'a> {
    pub(crate) method: Method,
    pub(crate) uri: http::Uri,
    pub(crate) raw: &'a bytes::Bytes,
    pub(crate) head_len: usize,
    pub(crate) content_length: Option<u32>,
    pub(crate) json: bool,
    pub(crate) matched_line: bool,
    pub(crate) request_id: Option<Arc<str>>,
}

pub(crate) trait FastHead {
    const BUFFERED: bool;
    fn method(&self) -> &Method;
    fn uri(&self) -> &http::Uri;
    fn allowed_length(&self, limit: usize) -> bool;
    fn request_id(&mut self) -> Option<Arc<str>>;
    fn matched_line(&self) -> bool {
        false
    }
    fn json_body(&self, _limit: usize) -> Option<(&bytes::Bytes, usize)> {
        None
    }
    fn direct_handler(
        &self,
        core: &crate::router::RouteCore,
        params: &mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'static, Response>> {
        if !Self::BUFFERED
            || !core.hooks.pre_parsing.is_empty()
            || !core.hooks.pre_handler.is_empty()
        {
            return None;
        }
        core.handler
            .call_from_route(self.uri(), params)
            .or_else(|| {
                let (bytes, offset) = self.json_body(core.config.json_limit())?;
                core.handler.call_from_json(bytes, offset)
            })
    }
    fn into_parts(self) -> (http::request::Parts, Option<LazyHead>);
}

impl FastHead for http::request::Parts {
    const BUFFERED: bool = false;
    fn method(&self) -> &Method {
        &self.method
    }
    fn uri(&self) -> &http::Uri {
        &self.uri
    }
    fn allowed_length(&self, limit: usize) -> bool {
        self.headers
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .is_none_or(|len| len <= limit as u64)
    }
    fn request_id(&mut self) -> Option<Arc<str>> {
        request_id::from_headers(&self.headers)
    }
    fn into_parts(self) -> (Self, Option<LazyHead>) {
        (self, None)
    }
}

impl FastHead for BufferedHead<'_> {
    const BUFFERED: bool = true;
    fn method(&self) -> &Method {
        &self.method
    }
    fn uri(&self) -> &http::Uri {
        &self.uri
    }
    fn allowed_length(&self, _limit: usize) -> bool {
        true
    } // Checked before the connection driver buffers a body.
    fn request_id(&mut self) -> Option<Arc<str>> {
        self.request_id.take()
    }
    fn matched_line(&self) -> bool {
        self.matched_line
    }
    fn json_body(&self, limit: usize) -> Option<(&bytes::Bytes, usize)> {
        (self.json && self.raw.len() - self.head_len <= limit).then_some((self.raw, self.head_len))
    }
    fn into_parts(self) -> (http::request::Parts, Option<LazyHead>) {
        let mut request = http::Request::new(());
        *request.method_mut() = self.method;
        *request.uri_mut() = self.uri;
        *request.version_mut() = http::Version::HTTP_11;
        let head = LazyHead {
            head: self.raw.slice(..self.head_len),
            content_length: self.content_length,
            json: self.json,
        };
        (request.into_parts().0, Some(head))
    }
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
            response: Option<Reply>,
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
    /// The body as the handler sees it, limited in size and, if it streams, in the time the peer may leave it idle.
    fn into_http_body(self, config: &crate::config::ServerConfig) -> HttpBody;
}

impl RequestBody for Incoming {
    fn into_http_body(self, config: &crate::config::ServerConfig) -> HttpBody {
        HttpBody::new_limited(
            IdleTimeout::new(self, config.body_read_timeout),
            config.max_body_bytes,
        )
    }
}

/// The socket bytes stay alive through dispatch. Only a handler that takes the
/// full request needs an owned body handle.
pub(crate) struct BufferedPayload<'a>(pub(crate) &'a bytes::Bytes, pub(crate) usize);

impl RequestBody for BufferedPayload<'_> {
    fn into_http_body(self, _config: &crate::config::ServerConfig) -> HttpBody {
        if self.0.len() == self.1 {
            HttpBody::empty()
        } else {
            HttpBody::from_bytes(self.0.slice(self.1..))
        }
    }
}

/// Only routing and validated target metadata are retained. Every invocation runs the handler
/// and checks admission and hooks again. A miss fingerprint controls admission, never lookup.
#[derive(Default)]
pub(crate) struct RouteCache<'r> {
    pub(crate) last: Option<LastRoute<'r>>,
    previous_miss: Option<u64>,
}

enum CachedMatch<'r> {
    Handler(&'r crate::router::Route, &'r str, Vec<(String, String)>),
    NotFound,
}

pub(crate) struct LastRoute<'r> {
    pub(crate) method: Method,
    pub(crate) request_line: Vec<u8>,
    pub(crate) target: std::ops::Range<usize>,
    pub(crate) uri: http::Uri,
    matched: CachedMatch<'r>,
}

impl<'r> RouteCache<'r> {
    fn lookup(
        router: &'r crate::router::Router,
        method: &Method,
        uri: &http::Uri,
        cache: Option<&mut Self>,
        matched_line: bool,
    ) -> Lookup<'r> {
        let Some(cache) = cache else {
            return lookup(router.resolve(method, uri.path()));
        };
        if let Some(hit) = &cache.last {
            if matched_line || (hit.method == *method && hit.uri.path() == uri.path()) {
                return match &hit.matched {
                    CachedMatch::Handler(route, pattern, captures) => {
                        let mut params = crate::router::PathParams::buffer(captures.len());
                        params.clone_from_slice(captures);
                        Lookup::Route(route, params, pattern)
                    }
                    CachedMatch::NotFound => Lookup::Unrouted(crate::service::Unrouted::NotFound),
                };
            }
        }
        let found = lookup(router.resolve(method, uri.path()));
        let target = uri
            .path_and_query()
            .map_or(uri.path(), http::uri::PathAndQuery::as_str);
        if method.as_str().len() + target.len() > 512 {
            return found;
        }
        let literal = matches!(&found, Lookup::Route(_, params, pattern) if params.is_empty() && *pattern == target);
        if !literal {
            use std::hash::{Hash, Hasher};
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (method, target).hash(&mut hash);
            let signature = hash.finish();
            if cache.previous_miss.replace(signature) != Some(signature) {
                return found;
            }
        }
        let matched = match &found {
            Lookup::Route(route, params, pattern) if params.len() <= 8 => {
                CachedMatch::Handler(route, pattern, params.clone())
            }
            Lookup::Unrouted(crate::service::Unrouted::NotFound) => CachedMatch::NotFound,
            _ => return found,
        };
        // Detach the bounded target from the socket read allocation before retaining it.
        if let Ok(uri) = http::Uri::try_from(target) {
            let start = method.as_str().len() + 1;
            cache.last = Some(LastRoute {
                method: method.clone(),
                request_line: format!("{} {} HTTP/1.1\r\n", method.as_str(), target).into_bytes(),
                target: start..start + target.len(),
                uri,
                matched,
            });
        }
        found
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
                let body = IdleTimeout::new(body, shared.app.inner.config.body_read_timeout);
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
    pub(crate) fn try_fast<'r, H: FastHead, B: RequestBody>(
        &'r self,
        mut input: H,
        body: B,
        cache: Option<&mut RouteCache<'r>>,
    ) -> Result<CallFuture, (H, B)> {
        let shared = &self.0;
        let inner = &*shared.app.inner;
        let config = &inner.config;

        // The conditions under which the general pipeline would add anything to what the handler does.
        let eligible = shared.app.outer.is_none()
            && !inner.in_flight.is_full()
            && input.uri().path().starts_with('/')
            && input.allowed_length(config.max_body_bytes);
        if eligible {
            match RouteCache::lookup(
                &inner.router,
                input.method(),
                input.uri(),
                cache,
                input.matched_line(),
            ) {
                Lookup::Route(route, mut params, pattern) => {
                    let hooks = &route.core.hooks;
                    if route.layered.is_none()
                        && hooks.on_request.is_empty()
                        && hooks.on_send.is_empty()
                        && hooks.on_response.is_empty()
                        && inner.in_flight.acquire()
                    {
                        let admission = Admission(Arc::clone(shared));
                        let defer_id = H::BUFFERED;
                        let client_id = input.request_id();
                        let (request_id, span, started) = begin(inner, input.method(), client_id);
                        span.record("route", pattern);
                        let is_head = *input.method() == Method::HEAD;
                        let direct = input.direct_handler(&route.core, &mut params);
                        let work = direct.unwrap_or_else(|| {
                            let (mut parts, lazy) = input.into_parts();
                            let body = body.into_http_body(config);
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
                                Some(lazy) => head.with_lazy_headers(lazy),
                                None => head,
                            };
                            route
                                .core
                                .handler
                                .call(Context::from_parts(head, Some(body)))
                        });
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
                    let defer_id = H::BUFFERED;
                    let client_id = input.request_id();
                    let (request_id, span, started) = begin(inner, input.method(), client_id);
                    let _entered = span.enter();
                    let is_head = *input.method() == Method::HEAD;
                    let reply = finish_unrouted(
                        response,
                        &request_id,
                        is_head,
                        &span,
                        started,
                        defer_id,
                        config,
                    );
                    return Ok(CallFuture::Unrouted {
                        response: Some(reply),
                        request_id,
                    });
                }
                Lookup::Unrouted(_) => {}
            }
        }

        Err((input, body))
    }
}

/// The request ID, the span and (when someone is listening for it) the start time of a request.
fn begin(
    inner: &crate::service::Inner,
    method: &Method,
    client_id: Option<Arc<str>>,
) -> (Arc<str>, tracing::Span, Option<Instant>) {
    let request_id: Arc<str> = client_id.unwrap_or_else(|| inner.ids.next());
    let started = tracing::enabled!(tracing::Level::DEBUG).then(Instant::now);
    // One span per request, as in the general pipeline (see `AppService::handle`), unless no subscriber wants spans
    // at this level: then it would be built only to be thrown away.
    let span = if tracing::level_enabled!(tracing::Level::INFO) {
        tracing::info_span!(
            "http.request",
            request_id = %request_id,
            method = %method,
            route = tracing::field::Empty,
            status = tracing::field::Empty,
        )
    } else {
        tracing::Span::none()
    };
    (request_id, span, started)
}

pub(crate) enum Reply {
    Missing(&'static crate::error::ProblemTemplate, Arc<str>),
    Buffered(Response),
    Http(http::Response<HttpBody>),
}

fn finish_unrouted(
    response: crate::service::Unrouted,
    id: &Arc<str>,
    is_head: bool,
    span: &tracing::Span,
    started: Option<Instant>,
    buffered: bool,
    config: &crate::config::ServerConfig,
) -> Reply {
    if buffered && !is_head {
        if let Some(template) = response.fixed_template() {
            tracing::debug!(request_id = %id, code = crate::codes::NOT_FOUND.id, status = 404u16, "request rejected");
            crate::service::record_completion(span, started, http::StatusCode::NOT_FOUND);
            return Reply::Missing(template, Arc::clone(id));
        }
    }
    finish(
        response.render(id, config),
        id,
        is_head,
        span,
        started,
        buffered,
    )
}

fn finish(
    response: Response,
    id: &str,
    is_head: bool,
    span: &tracing::Span,
    started: Option<Instant>,
    buffered: bool,
) -> Reply {
    if buffered && !is_head {
        crate::service::record_completion(span, started, response.status());
        Reply::Buffered(response)
    } else {
        Reply::Http(complete(
            response, id, is_head, None, span, started, buffered,
        ))
    }
}

impl CallFuture {
    pub(crate) fn into_request_id(self) -> Option<Arc<str>> {
        match self {
            Self::Fast { request_id, .. } | Self::Unrouted { request_id, .. } => Some(request_id),
            Self::General { .. } => None,
        }
    }

    pub(crate) fn poll_reply(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Result<Reply, Infallible>> {
        match self.project() {
            CallProj::General { fut } => {
                fut.as_mut().poll(cx).map(|result| result.map(Reply::Http))
            }
            CallProj::Unrouted { response, .. } => {
                Poll::Ready(Ok(response.take().unwrap_or_else(|| {
                    // Polled again after completing: a contract violation by the caller, answered rather than panicked.
                    let mut gone = http::Response::new(HttpBody::empty());
                    *gone.status_mut() = http::StatusCode::INTERNAL_SERVER_ERROR;
                    Reply::Http(gone)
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
                Poll::Ready(Ok(finish(
                    response, request_id, *is_head, span, *started, *defer_id,
                )))
            }
        }
    }
}

impl Future for CallFuture {
    type Output = Result<http::Response<HttpBody>, Infallible>;
    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        self.poll_reply(cx).map(|result| {
            result.map(|response| match response {
                Reply::Http(response) => response,
                Reply::Buffered(response) => response.into_http(),
                Reply::Missing(template, id) => Response::typed(
                    HttpBody::from(template.body(&id)),
                    crate::response::ContentType::Problem,
                )
                .with_status(http::StatusCode::NOT_FOUND)
                .into_http(),
            })
        })
    }
}
