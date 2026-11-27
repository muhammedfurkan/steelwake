//! Typed extractors.
//!
//! Handler arguments are extracted in order. Every argument except the last
//! must be *parts-only* ([`FromRequestParts`]: `Path`, `Query`, `Headers`,
//! `Service`, ...). The last argument may additionally be a *body consumer*
//! ([`FromRequest`]: `Body`, or `Context`). Because only parts-only types can
//! sit before the last position, two body consumers, or a body consumer that is
//! not last, are compile errors.

use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;

use http::HeaderMap;
use serde::de::DeserializeOwned;

use crate::codes;
use crate::context::{Context, RequestHead};
use crate::error::{AppError, Result};
use crate::path_de::ParamsDeserializer;
use crate::scope::Requirement;

/// Marker: a parts-only extractor used in the body-consumer position.
#[doc(hidden)]
#[derive(Debug)]
pub enum ViaParts {}

/// Marker: a genuine body-consuming extractor.
#[doc(hidden)]
#[derive(Debug)]
pub enum ViaRequest {}

type JsonExtractor<T> = fn(&[u8]) -> Result<T>;

/// Synchronous extraction for arguments that depend only on the routed URI and validated captures.
#[doc(hidden)]
pub(crate) type RouteExtractor<T> = fn(&http::Uri, &[(String, String)]) -> Result<T>;

/// Extracts a value from the request head without touching the body.
pub trait FromRequestParts: Sized + Send {
    /// Optional extractor for a routed request without hooks or middleware.
    #[doc(hidden)]
    const FROM_ROUTE: Option<RouteExtractor<Self>> = None;

    /// Performs the extraction.
    fn from_request_parts(head: &mut RequestHead) -> impl Future<Output = Result<Self>> + Send;

    /// Providers this extractor needs; checked at build time so a missing one
    /// fails before the app listens.
    fn requirements(_out: &mut Vec<Requirement>) {}
}

/// Extracts a value from the whole request, possibly consuming the body.
pub trait FromRequest<M = ViaRequest>: Sized + Send {
    /// Optional extractor for a routed request without hooks or middleware.
    #[doc(hidden)]
    const FROM_ROUTE: Option<RouteExtractor<Self>> = None;

    /// Extracts from a complete JSON body after media type and size checks.
    #[doc(hidden)]
    const FROM_JSON: Option<JsonExtractor<Self>> = None;

    /// True if this extractor takes the whole request (head included). `pre_handler` hooks then
    /// run just before extraction instead of just after it.
    const TAKES_CONTEXT: bool = false;

    /// Performs the extraction. May consume the body; must leave `ctx` usable by hooks unless
    /// [`FromRequest::TAKES_CONTEXT`] is true.
    fn from_request(ctx: &mut Context) -> impl Future<Output = Result<Self>> + Send;

    /// Providers this extractor needs (see [`FromRequestParts::requirements`]).
    fn requirements(_out: &mut Vec<Requirement>) {}
}

impl<T: FromRequestParts> FromRequest<ViaParts> for T {
    const FROM_ROUTE: Option<RouteExtractor<Self>> = T::FROM_ROUTE;

    async fn from_request(ctx: &mut Context) -> Result<Self> {
        T::from_request_parts(&mut ctx.head).await
    }

    fn requirements(out: &mut Vec<Requirement>) {
        T::requirements(out);
    }
}

impl FromRequest<ViaRequest> for Context {
    const TAKES_CONTEXT: bool = true;

    async fn from_request(ctx: &mut Context) -> Result<Self> {
        Ok(ctx.take())
    }
}

/// Path parameters deserialised into `T`: a scalar, a tuple in route order, or a struct by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Path<T>(pub T);

impl<T: DeserializeOwned + Send> FromRequestParts for Path<T> {
    const FROM_ROUTE: Option<RouteExtractor<Self>> = Some(|_, params| Self::from_params(params));

    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        Self::from_params(head.params())
    }
}

impl<T: DeserializeOwned> Path<T> {
    fn from_params(params: &[(String, String)]) -> Result<Self> {
        T::deserialize(ParamsDeserializer { params })
            .map(Self)
            .map_err(|err| {
                AppError::from_code(&codes::INVALID_PATH_PARAM, "A path parameter is invalid.")
                    .with_source(err)
            })
    }
}

/// The query string deserialised into `T`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<T>(pub T);

impl<T: DeserializeOwned + Send> FromRequestParts for Query<T> {
    const FROM_ROUTE: Option<RouteExtractor<Self>> =
        Some(|uri, _| crate::context::parse_query(uri).map(Self));

    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        head.query::<T>().map(Query)
    }
}

/// A copy of the request headers.
#[derive(Debug, Clone)]
pub struct Headers(pub HeaderMap);

impl FromRequestParts for Headers {
    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        Ok(Headers(head.headers().clone()))
    }
}

/// A registered provider, resolved from the registry as a shared `Arc<T>`.
#[derive(Debug)]
pub struct Service<T>(pub Arc<T>);

impl<T> Deref for Service<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: std::any::Any + Send + Sync> FromRequestParts for Service<T> {
    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        head.service::<T>().map(Service)
    }

    fn requirements(out: &mut Vec<Requirement>) {
        out.push(Requirement::of::<T>());
    }
}

/// A JSON request body deserialised into `T` (a body consumer; must be the last argument).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Body<T>(pub T);

impl<T: DeserializeOwned + Send> FromRequest<ViaRequest> for Body<T> {
    const FROM_JSON: Option<JsonExtractor<Self>> =
        Some(|bytes| crate::context::parse_json(bytes).map(Body));

    async fn from_request(ctx: &mut Context) -> Result<Self> {
        ctx.json::<T>().await.map(Body)
    }
}

/// A JSON body that is deserialised **and then validated** with [`crate::schema::Validate`].
///
/// This is deliberately a separate type from [`Body`]: Rust has no stable specialisation, so a
/// route opts into validation by naming `ValidatedBody<T>`. A malformed body is `400`
/// (`SWK-E102`); a well-formed body that violates a constraint is `422` (`SWK-E150`) with one
/// issue per violation, ordered by field declaration. Issues never contain input values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedBody<T>(pub T);

impl<T: DeserializeOwned + crate::schema::Validate + Send> FromRequest<ViaRequest>
    for ValidatedBody<T>
{
    async fn from_request(ctx: &mut Context) -> Result<Self> {
        Self::validate(ctx.json::<T>().await?)
    }

    const FROM_JSON: Option<JsonExtractor<Self>> =
        Some(|bytes| Self::validate(crate::context::parse_json(bytes)?));
}

impl<T: crate::schema::Validate> ValidatedBody<T> {
    fn validate(value: T) -> Result<Self> {
        match value.validate() {
            Ok(()) => Ok(Self(value)),
            Err(issues) => {
                let mut error = AppError::unprocessable("The request body failed validation.");
                for issue in issues {
                    error = error.with_issue(issue);
                }
                Err(error)
            }
        }
    }
}

/// An immutable, typed shared value (typically configuration), resolved from the same
/// provider registry as [`Service`]. Use `State` for read-only configuration and `Service`
/// for behaviour; both are registered with `provide`.
#[derive(Debug)]
pub struct State<T>(pub Arc<T>);

impl<T> Deref for State<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: std::any::Any + Send + Sync> FromRequestParts for State<T> {
    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        head.service::<T>().map(State)
    }

    fn requirements(out: &mut Vec<Requirement>) {
        out.push(Requirement::of::<T>());
    }
}
