//! Handler adaptation: plain async functions with 0–8 extractor arguments.

use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use crate::context::Context;
use crate::extract::{FromRequest, FromRequestParts};
use crate::hooks::{StageHooks, Stages, run_forward};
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

    /// Providers required by the extractors.
    fn requirements(out: &mut Vec<Requirement>);
}

trait ErasedHandler: Send + Sync {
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
    fn call(self, ctx: Context, hooks: Stages) -> BoxFuture<'static, Response> {
        let _ = hooks;
        Box::pin(async move {
            let mut ctx = ctx;
            if let Err(response) = run_stage(|h| &h.pre_parsing, &mut ctx).await {
                return *response;
            }
            if let Err(response) = run_stage(|h| &h.pre_handler, &mut ctx).await {
                return *response;
            }
            self().await.into_response()
        })
    }

    fn requirements(_out: &mut Vec<Requirement>) {}
}

/// Runs one request-hook stage (`select` picks the list from the route's hooks) over the context's head. `Err` is the
/// short-circuit response. A stage with no hooks costs a check and nothing else: in particular it does not touch the
/// route's reference count, which every request of every connection would otherwise bounce between cores.
async fn run_stage(
    select: fn(&StageHooks) -> &[crate::hooks::RequestHook],
    ctx: &mut Context,
) -> std::result::Result<(), Box<Response>> {
    if select(&ctx.head.core.hooks).is_empty() {
        return Ok(());
    }
    let route = Arc::clone(&ctx.head.core);
    let shell = ctx.head.hollow();
    let head = std::mem::replace(&mut ctx.head, shell);
    ctx.head = run_forward(select(&route.hooks), head).await?;
    Ok(())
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
            fn call(self, ctx: Context, hooks: Stages) -> BoxFuture<'static, Response> {
                let _ = hooks;
                Box::pin(async move {
                    let mut ctx = ctx;
                    $(
                        let $ty = match $ty::from_request_parts(&mut ctx.head).await {
                            Ok(value) => value,
                            Err(err) => return err.into_response(),
                        };
                    )*
                    if let Err(response) = run_stage(|h| &h.pre_parsing, &mut ctx).await {
                        return *response;
                    }
                    // A body consumer that takes the whole `Context` leaves nothing for hooks to
                    // inspect afterwards, so `pre_handler` runs first in that case.
                    if Last::TAKES_CONTEXT {
                        if let Err(response) = run_stage(|h| &h.pre_handler, &mut ctx).await {
                            return *response;
                        }
                    }
                    let last = match Last::from_request(&mut ctx).await {
                        Ok(value) => value,
                        Err(err) => return err.into_response(),
                    };
                    if !Last::TAKES_CONTEXT {
                        if let Err(response) = run_stage(|h| &h.pre_handler, &mut ctx).await {
                            return *response;
                        }
                    }
                    self($($ty,)* last).await.into_response()
                })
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
