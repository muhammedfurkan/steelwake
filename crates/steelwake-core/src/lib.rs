//! Steelwake core: application builder, router, context, extraction, responses and errors.
//!
//! Most users depend on the `steelwake` facade crate instead. Everything public
//! here is re-exported there where it is part of the stable surface.
//!
//! ```
//! use steelwake_core::prelude::*;
//!
//! # async fn run() -> Result<()> {
//! let mut app = App::new();
//! app.get("/", || async { "Hello World" })?;
//! let running = app.build().await?;
//! # let _ = running;
//! # Ok(())
//! # }
//! ```

mod app;
mod body;
pub mod cli;
pub mod codes;
pub mod compat;
mod config;
mod context;
mod describe;
mod doc;
mod error;
mod extract;
#[cfg(feature = "server")]
mod fast;
#[cfg(feature = "server")]
mod h1;
#[cfg(feature = "tls")]
mod h2_conn;
mod handler;
pub mod hooks;
#[cfg(feature = "server")]
mod lazy_timer;
pub mod manifest;
mod module;
mod node;
pub mod openapi;
mod patch;
mod path_de;
pub mod percent;
mod plan;
mod request_id;
mod response;
mod router;
pub mod schema;
mod scope;
pub mod sdk;
mod secret;
#[cfg(feature = "server")]
mod server;
mod service;
mod settings;
#[cfg(feature = "server")]
mod signals;
#[cfg(feature = "server")]
mod stall;
#[cfg(feature = "tls")]
mod tls;

pub use app::{App, RunningApp};
pub use body::{BodyError, HttpBody};
pub use config::{ServerConfig, ServerSettings};
pub use context::{Context, PeerAddr, RequestHead};
pub use describe::{AppDescriptor, ModuleInfo, PluginInfo, ProviderInfo, RouteInfo};
pub use doc::{ErrorInfo, ParameterInfo, ResponseInfo, RouteDoc, RouteDocInfo};
pub use error::{AppError, BoxError, FieldIssue, Result};
pub use extract::{
    Body, FromRequest, FromRequestParts, Headers, Path, Query, Service, State, ValidatedBody,
    ViaParts, ViaRequest,
};
pub use handler::Handler;
pub use hooks::{Flow, HookRequest, Outcome, ResponseObservation, Stages};
pub use module::{
    Factory, IntoFactory, Module, Plugin, Registration, RegistrationTarget, RouteService,
};
pub use patch::Patch;
pub use response::{IntoResponse, Json, Response};
pub use scope::{Requirement, Scope};
pub use secret::{REDACTED, Secret};
#[cfg(feature = "server")]
pub use server::ListenAddr;
pub use service::{AppService, OuterService};
pub use settings::{ConfigBuilder, ConfigDiagnostic, ConfigErrors, ConfigSource, Loaded};
#[cfg(feature = "server")]
pub use signals::Shutdown;
#[cfg(feature = "tls")]
pub use tls::TlsConfig;

/// Frequently used items, for `use steelwake_core::prelude::*;`.
pub mod prelude {
    pub use crate::{
        App, AppError, Body, Context, FieldIssue, Flow, Headers, HookRequest, IntoResponse, Json,
        Module, Path, Plugin, Query, Response, Result, Service, State, ValidatedBody,
    };
    pub use http::{Method, StatusCode};
}
