//! Handler adaptation: plain async functions with 0–8 extractor arguments.

use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use crate::context::Context;
use crate::extract::{FromRequest, FromRequestParts};
use crate::hooks::{RequestHook, StageHooks, Stages, run_forward};
use crate::response::{IntoResponse, Response};
use crate::scope::Requirement;

/// An async function usable as a route handler.
///
/// The type parameter encodes the argument list and exists only to let one
/// trait cover every arity; it is inferred and never written by users.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a valid Steelwake handler",
    label = "invalid handler",
    note = "a handler is an `async fn` with 0 to 8 arguments whose future is `Send` and whose output implements `IntoResponse`",
    note = "every argument except the last must be parts-only (`Path`, `Query`, `Headers`, `Service`, ...); the last may also consume the body (`Body<T>` or `Context`)",
    note = "two body consumers, or a body consumer that is not last, are rejected at compile time"
)]
pub trait Handler<T>: Clone + Send + Sync + 'static {
    /// Extracts the arguments, runs the function and converts its output.
    fn call(self, ctx: Context, hooks: Stages) -> BoxFuture<'static, Response>;

    /// Invokes a handler that requires no request data. Used for buffered requests without hooks.
    #[doc(hidden)]
    fn call_without_request(&self) -> Option<BoxFuture<'static, Response>> {
        None
    }

    /// Called only for buffered requests without hooks. A declining handler leaves the captures untouched.
    #[doc(hidden)]
    fn call_from_route(
        &self,
        _uri: &http::Uri,
        _params: &mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'static, Response>> {
        self.call_without_request()
    }

    /// Invokes a single body extractor on an already bounded JSON payload.
    #[doc(hidden)]
    fn call_from_json(
        &self,
        _request: &bytes::Bytes,
        _offset: usize,
    ) -> Option<BoxFuture<'static, Response>> {
        None
    }

    /// Providers required by the extractors.
    fn requirements(out: &mut Vec<Requirement>);
}

trait ErasedHandler: Send + Sync {
    #[cfg(feature = "server")]
    fn call_from_route(
        &self,
        uri: &http::Uri,
        params: &mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'static, Response>>;
    #[cfg(feature = "server")]
    fn call_from_json(
        &self,
        request: &bytes::Bytes,
        offset: usize,
    ) -> Option<BoxFuture<'static, Response>>;
    fn call(&self, ctx: Context, hooks: Stages) -> BoxFuture<'static, Response>;
    fn requirements(&self, out: &mut Vec<Requirement>);
}

struct Adapter<H, T> {
    handler: H,
    _args: PhantomData<fn() -> T>,
}

impl<H, T> ErasedHandler for Adapter<H, T>
where
    H: Handler<T>,
    T: 'static,
{
    fn call(&self, ctx: Context, hooks: Stages) -> BoxFuture<'static, Response> {
        self.handler.clone().call(ctx, hooks)
    }

    #[cfg(feature = "server")]
    fn call_from_route(
        &self,
        uri: &http::Uri,
        params: &mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'static, Response>> {
        self.handler.call_from_route(uri, params)
    }

    #[cfg(feature = "server")]
    fn call_from_json(
        &self,
        request: &bytes::Bytes,
        offset: usize,
    ) -> Option<BoxFuture<'static, Response>> {
        self.handler.call_from_json(request, offset)
    }

    fn requirements(&self, out: &mut Vec<Requirement>) {
        H::requirements(out);
    }
}

/// A type-erased, cheaply clonable handler.
#[derive(Clone)]
pub(crate) struct BoxedHandler(Arc<dyn ErasedHandler>);

impl BoxedHandler {
    pub(crate) fn new<H, T>(handler: H) -> Self
    where
        H: Handler<T>,
        T: 'static,
    {
        Self(Arc::new(Adapter {
            handler,
            _args: PhantomData,
        }))
    }

    pub(crate) fn call(&self, ctx: Context) -> BoxFuture<'static, Response> {
        self.0.call(ctx, Stages(()))
    }

    #[cfg(feature = "server")]
    pub(crate) fn call_from_route(
        &self,
        uri: &http::Uri,
        params: &mut Vec<(String, String)>,
    ) -> Option<BoxFuture<'static, Response>> {
        self.0.call_from_route(uri, params)
    }

    #[cfg(feature = "server")]
    pub(crate) fn call_from_json(
        &self,
        request: &bytes::Bytes,
        offset: usize,
    ) -> Option<BoxFuture<'static, Response>> {
        self.0.call_from_json(request, offset)
    }

    pub(crate) fn requirements(&self) -> Vec<Requirement> {
        let mut out = Vec::new();
        self.0.requirements(&mut out);
        out
    }
}

impl std::fmt::Debug for BoxedHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BoxedHandler")
    }
}

impl<F, Fut, Res> Handler<((),)> for F
where
    F: FnOnce() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Res> + Send + 'static,
    Res: IntoResponse,
{
    fn call(self, mut ctx: Context, hooks: Stages) -> BoxFuture<'static, Response> {
        let _ = hooks;
        Box::pin(async move {
            if let Some(stage) = run_stage(|h| &h.pre_parsing, &mut ctx) {
                if let Err(response) = stage.await {
                    return *response;
                }
            }
            if let Some(stage) = run_stage(|h| &h.pre_handler, &mut ctx) {
                if let Err(response) = stage.await {
                    return *response;
                }
            }
            self().await.into_response()
        })
    }

    fn call_without_request(&self) -> Option<BoxFuture<'static, Response>> {
        let handler = self.clone();
        Some(Box::pin(async move { handler().await.into_response() }))
    }

    fn requirements(_out: &mut Vec<Requirement>) {}
}

/// The short-circuit outcome of a hook stage: `Err` carries the response that ends the request.
type StageResult = std::result::Result<(), Box<Response>>;

/// Selects one hook list (`pre_parsing` or `pre_handler`) from a route's hooks.
type StageSelect = fn(&StageHooks) -> &[RequestHook];

/// Prepares one request-hook stage (`select` picks the list from the route's hooks) over the context's head.
/// `None` when the stage has no hooks, which is nearly every route: the check is all that is paid, in particular
/// the route's reference count (bounced between cores by every request of every connection) is not touched, and
/// nothing is added to the handler future's state. Otherwise the returned future runs the hooks; its `Err` is the
/// short-circuit response. Hooks are fixed per route, so a stage that is empty now stays empty.
fn run_stage(select: StageSelect, ctx: &mut Context) -> Option<BoxFuture<'_, StageResult>> {
    if select(&ctx.head.core.hooks).is_empty() {
        return None;
    }
    Some(run_stage_cold(select, ctx))
}

/// Builds the future for a stage that has hooks. Doing it inside this function, rather than inline in the handler's
/// `async` block, keeps `run_forward`'s state (two `RequestHead`s) out of the handler future, which every request
/// allocates (the same trick as `finish_cold` in the service).
#[inline(never)]
fn run_stage_cold(select: StageSelect, ctx: &mut Context) -> BoxFuture<'_, StageResult> {
    Box::pin(async move {
        let route = Arc::clone(&ctx.head.core);
        let shell = ctx.head.hollow();
        let head = std::mem::replace(&mut ctx.head, shell);
        ctx.head = run_forward(select(&route.hooks), head).await?;
        Ok(())
    })
}

macro_rules! single_json_handler {
    ([]) => {
        fn call_from_json(
            &self,
            request: &bytes::Bytes,
            offset: usize,
        ) -> Option<BoxFuture<'static, Response>> {
            let extract = <Last as FromRequest<M>>::FROM_JSON?;
            let body = request.slice(offset..);
            let handler = self.clone();
            Some(Box::pin(async move {
                match extract(&body) {
                    Ok(value) => handler(value).await.into_response(),
                    Err(error) => error.into_response(),
                }
            }))
        }
    };
    ([$($part:ident),+]) => {};
}

macro_rules! impl_handler {
    ([$($ty:ident),*]) => {
        #[allow(non_snake_case)]
        impl<F, Fut, Res, M, $($ty,)* Last> Handler<(M, $($ty,)* Last)> for F
        where
            F: FnOnce($($ty,)* Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output = Res> + Send + 'static,
            Res: IntoResponse,
            M: 'static,
            $($ty: FromRequestParts + 'static,)*
            Last: FromRequest<M> + 'static,
        {
            fn call(self, mut ctx: Context, hooks: Stages) -> BoxFuture<'static, Response> {
                let _ = hooks;
                Box::pin(async move {
                    $(
                        let $ty = match $ty::from_request_parts(&mut ctx.head).await {
                            Ok(value) => value,
                            Err(err) => return err.into_response(),
                        };
                    )*
                    if let Some(stage) = run_stage(|h| &h.pre_parsing, &mut ctx) {
                        if let Err(response) = stage.await {
                            return *response;
                        }
                    }
                    // A body consumer that takes the whole `Context` leaves nothing for hooks to
                    // inspect afterwards, so `pre_handler` runs first in that case.
                    if Last::TAKES_CONTEXT {
                        if let Some(stage) = run_stage(|h| &h.pre_handler, &mut ctx) {
                            if let Err(response) = stage.await {
                                return *response;
                            }
                        }
                    }
                    let last = match Last::from_request(&mut ctx).await {
                        Ok(value) => value,
                        Err(err) => return err.into_response(),
                    };
                    if !Last::TAKES_CONTEXT {
                        if let Some(stage) = run_stage(|h| &h.pre_handler, &mut ctx) {
                            if let Err(response) = stage.await {
                                return *response;
                            }
                        }
                    }
                    self($($ty,)* last).await.into_response()
                })
            }

            single_json_handler!([$($ty),*]);

            fn call_from_route(&self, uri: &http::Uri, params: &mut Vec<(String, String)>) -> Option<BoxFuture<'static, Response>> {
                $(let $ty = <$ty as FromRequestParts>::FROM_ROUTE?;)*
                let extract_last = <Last as FromRequest<M>>::FROM_ROUTE?;
                let params = crate::router::PathParams(std::mem::take(params));
                let uri = uri.clone();
                let handler = self.clone();
                Some(Box::pin(async move {
                    $(let $ty = match $ty(&uri, &params.0) {
                        Ok(value) => value,
                        Err(error) => return error.into_response(),
                    };)*
                    match extract_last(&uri, &params.0) {
                        Ok(last) => handler($($ty,)* last).await.into_response(),
                        Err(error) => error.into_response(),
                    }
                }))
            }

            fn requirements(out: &mut Vec<Requirement>) {
                $( <$ty as FromRequestParts>::requirements(out); )*
                <Last as FromRequest<M>>::requirements(out);
            }
        }
    };
}

impl_handler!([]);
impl_handler!([T1]);
impl_handler!([T1, T2]);
impl_handler!([T1, T2, T3]);
impl_handler!([T1, T2, T3, T4]);
impl_handler!([T1, T2, T3, T4, T5]);
impl_handler!([T1, T2, T3, T4, T5, T6]);
impl_handler!([T1, T2, T3, T4, T5, T6, T7]);

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use http::StatusCode;
    use serde::Deserialize;

    use super::*;
    use crate::body::HttpBody;
    use crate::config::ServerConfig;
    use crate::context::RequestHead;
    use crate::extract::{Body, Path, Query};
    use crate::hooks::{Flow, HookRequest, RequestHook, request_hook};
    use crate::router::RouteCore;
    use crate::scope::Scope;

    #[derive(Deserialize)]
    struct Echo {
        #[allow(dead_code)]
        name: String,
    }

    async fn zero() -> &'static str {
        "ok"
    }

    async fn parts(Path(_id): Path<String>, Query(_q): Query<Echo>) -> &'static str {
        "ok"
    }

    async fn body(Body(_value): Body<Echo>) -> &'static str {
        "ok"
    }

    async fn whole(_ctx: Context) -> &'static str {
        "ok"
    }

    type Log = Arc<Mutex<Vec<&'static str>>>;

    fn params() -> Vec<(String, String)> {
        vec![("id".to_owned(), "7".to_owned())]
    }

    fn context(hooks: StageHooks, params: Vec<(String, String)>, payload: &'static str) -> Context {
        let core = Arc::new(RouteCore {
            handler: BoxedHandler::new(zero),
            hooks: Arc::new(hooks),
            scope: Arc::new(Scope::default()),
            config: Arc::new(ServerConfig::default()),
        });
        let (parts, ()) = http::Request::builder()
            .uri("/users/7?name=ada")
            .header("content-type", "application/json")
            .body(())
            .expect("request")
            .into_parts();
        let head = RequestHead::new(parts, params, core, Arc::from("test-request"));
        Context::from_parts(head, Some(HttpBody::from(payload)))
    }

    /// The boxed future is the one allocation every request pays for, and it is moved a few times, so its size is
    /// worth pinning. Before this was tightened (debug build) it was 1272 bytes for `zero`, 1320 for `parts`, 1296
    /// for `body` and 1584 for `whole`: the `Context` was stored twice and every hook stage inlined a whole
    /// `run_forward` future. glibc's tcache serves only allocations up to 1032 bytes. The bounds sit between the
    /// current sizes (336, 400, 584, 648) and the old ones: they catch a regression to the old layout, not noise.
    #[test]
    fn the_boxed_handler_future_stays_small() {
        let cases: [(&str, BoxedHandler, &str, usize); 4] = [
            ("zero", BoxedHandler::new(zero), "", 600),
            ("parts", BoxedHandler::new(parts), "", 700),
            ("body", BoxedHandler::new(body), r#"{"name":"a"}"#, 900),
            ("whole", BoxedHandler::new(whole), "", 1000),
        ];
        let mut too_big = Vec::new();
        for (name, handler, payload, limit) in cases {
            let ctx = context(StageHooks::default(), params(), payload);
            let future = handler.call(ctx);
            let size = std::mem::size_of_val(&*future);
            eprintln!("boxed handler future `{name}`: {size} bytes");
            if size >= limit {
                too_big.push(format!("`{name}` is {size} bytes (limit {limit})"));
            }
        }
        assert!(too_big.is_empty(), "handler futures grew: {too_big:?}");
    }

    fn recorder(
        log: &Log,
        label: &'static str,
        flow: fn(HookRequest) -> crate::error::Result<Flow>,
    ) -> RequestHook {
        let log = Arc::clone(log);
        request_hook(move |req| {
            log.lock().expect("log").push(label);
            let result = flow(req);
            async move { result }
        })
    }

    fn proceed(req: HookRequest) -> crate::error::Result<Flow> {
        req.proceed()
    }

    fn respond_418(req: HookRequest) -> crate::error::Result<Flow> {
        req.respond(StatusCode::IM_A_TEAPOT)
    }

    fn hooks_with(pre_parsing: Vec<RequestHook>, pre_handler: Vec<RequestHook>) -> StageHooks {
        StageHooks {
            pre_parsing,
            pre_handler,
            ..StageHooks::default()
        }
    }

    fn entries(log: &Log) -> Vec<&'static str> {
        log.lock().expect("log").clone()
    }

    #[tokio::test]
    async fn hook_stages_run_in_order_around_the_extractors() {
        // Body extractor: pre_parsing, then the body is read, then pre_handler, then the handler.
        let log = Log::default();
        let hooks = hooks_with(
            vec![recorder(&log, "pre_parsing", proceed)],
            vec![recorder(&log, "pre_handler", proceed)],
        );
        let ctx = context(hooks, params(), r#"{"name":"a"}"#);
        let response = BoxedHandler::new(body).call(ctx).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(entries(&log), ["pre_parsing", "pre_handler"]);

        // A body that fails to parse never reaches pre_handler: extraction precedes it.
        let log = Log::default();
        let hooks = hooks_with(
            vec![recorder(&log, "pre_parsing", proceed)],
            vec![recorder(&log, "pre_handler", proceed)],
        );
        let ctx = context(hooks, params(), "not json");
        let response = BoxedHandler::new(body).call(ctx).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(entries(&log), ["pre_parsing"]);

        // A `Context` extractor takes the whole request, so pre_handler runs before it, still after pre_parsing.
        let log = Log::default();
        let hooks = hooks_with(
            vec![recorder(&log, "pre_parsing", proceed)],
            vec![recorder(&log, "pre_handler", proceed)],
        );
        let response = BoxedHandler::new(whole)
            .call(context(hooks, params(), ""))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(entries(&log), ["pre_parsing", "pre_handler"]);

        // Zero-argument handlers run both stages too; several hooks in a stage keep their insertion order.
        let log = Log::default();
        let hooks = hooks_with(
            vec![
                recorder(&log, "pre_parsing 1", proceed),
                recorder(&log, "pre_parsing 2", proceed),
            ],
            vec![recorder(&log, "pre_handler", proceed)],
        );
        let response = BoxedHandler::new(zero)
            .call(context(hooks, params(), ""))
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            entries(&log),
            ["pre_parsing 1", "pre_parsing 2", "pre_handler"]
        );
    }

    #[tokio::test]
    async fn a_short_circuit_in_either_stage_is_the_response_and_skips_the_rest() {
        for handler in [
            BoxedHandler::new(zero),
            BoxedHandler::new(parts),
            BoxedHandler::new(body),
            BoxedHandler::new(whole),
        ] {
            let log = Log::default();
            let hooks = hooks_with(
                vec![recorder(&log, "pre_parsing", respond_418)],
                vec![recorder(&log, "pre_handler", proceed)],
            );
            let ctx = context(hooks, params(), r#"{"name":"a"}"#);
            let response = handler.call(ctx).await;
            assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
            assert_eq!(entries(&log), ["pre_parsing"]);

            let log = Log::default();
            let hooks = hooks_with(
                vec![recorder(&log, "pre_parsing", proceed)],
                vec![recorder(&log, "pre_handler", respond_418)],
            );
            let ctx = context(hooks, params(), r#"{"name":"a"}"#);
            let response = handler.call(ctx).await;
            assert_eq!(response.status(), StatusCode::IM_A_TEAPOT);
            assert_eq!(entries(&log), ["pre_parsing", "pre_handler"]);
        }
    }

    #[tokio::test]
    async fn parts_extractors_run_before_any_hook() {
        // `Path<u32>` cannot parse "abc": the extractor's 400 wins and no hook runs. (Only the last argument is
        // extracted after `pre_parsing`, so the failing extractor must not be last.)
        async fn numeric(Path(_id): Path<u32>, Query(_q): Query<Echo>) -> &'static str {
            "ok"
        }
        let log = Log::default();
        let hooks = hooks_with(
            vec![recorder(&log, "pre_parsing", proceed)],
            vec![recorder(&log, "pre_handler", proceed)],
        );
        let ctx = context(hooks, vec![("id".to_owned(), "abc".to_owned())], "");
        let response = BoxedHandler::new(numeric).call(ctx).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(entries(&log).is_empty());
    }
}
