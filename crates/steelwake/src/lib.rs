//! Steelwake — simple by design, powerful by Rust. (Provisional name.)
//!
//! A human-first, agent-first backend framework on Hyper, Tokio and Tower.
//!
//! ```
//! use steelwake::prelude::*;
//!
//! async fn get_user(ctx: Context) -> Result<Response> {
//!     let id = ctx.param::<u64>("id")?;
//!     Response::json(&serde_json::json!({ "id": id }))
//! }
//!
//! # async fn build() -> Result<()> {
//! let mut app = App::new();
//! app.get("/", || async { "Hello World" })?;
//! app.get("/users/{id}", get_user)?;
//! let _running = app.build().await?;
//! # Ok(())
//! # }
//! ```

#[cfg(feature = "tls")]
pub use steelwake_core::TlsConfig;
pub use steelwake_core::{
    App, AppDescriptor, AppError, AppService, Body, BodyError, BoxError, ConfigBuilder,
    ConfigDiagnostic, ConfigErrors, ConfigSource, Context, Factory, FieldIssue, Flow, FromRequest,
    FromRequestParts, Handler, Headers, HookRequest, HttpBody, IntoFactory, IntoResponse, Json,
    Loaded, Module, ModuleInfo, Outcome, OuterService, Path, PeerAddr, Plugin, PluginInfo,
    ProviderInfo, Query, Registration, RequestHead, Requirement, Response, ResponseObservation,
    Result, RouteDoc, RouteDocInfo, RouteInfo, RouteService, RunningApp, Scope, Secret,
    ServerConfig, ServerSettings, Service, State, codes, hooks,
};
#[cfg(feature = "server")]
pub use steelwake_core::{ListenAddr, Shutdown};

/// Schema and validation: the traits, the canonical model and the helpers the derives use.
pub mod schema {
    pub use steelwake_core::schema::*;
}
pub use steelwake_core::schema::{Schema, Validate};
pub use steelwake_core::{cli, compat, manifest, openapi, sdk};
pub use steelwake_macros::{Schema, Validate};

/// Re-exports of the HTTP vocabulary types used in handlers.
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};

/// Frequently used items, for `use steelwake::prelude::*;`.
pub mod prelude {
    pub use crate::{Schema, Validate};
    pub use steelwake_core::prelude::*;
}

/// Compiles (and, where not marked `no_run`, runs) every Rust snippet in the user documentation under `docs/`, so that the
/// public examples cannot rot. Only built for doc tests, with the default `server` feature.
#[cfg(all(doctest, feature = "server"))]
mod documentation_snippets {
    #![allow(missing_docs, unreachable_pub)]

    #[doc = include_str!("../../../README.md")]
    pub struct Readme;

    #[doc = include_str!("../../../docs/guide/01-getting-started.md")]
    pub struct GettingStarted;

    #[doc = include_str!("../../../docs/guide/02-modules-and-services.md")]
    pub struct ModulesAndServices;

    #[doc = include_str!("../../../docs/guide/03-schema-and-openapi.md")]
    pub struct SchemaAndOpenapi;

    #[doc = include_str!("../../../docs/migration/from-axum.md")]
    pub struct FromAxum;

    #[doc = include_str!("../../../docs/migration/from-fastify.md")]
    pub struct FromFastify;

    #[doc = include_str!("../../../docs/migration/from-fiber.md")]
    pub struct FromFiber;
}
