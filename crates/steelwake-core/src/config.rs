//! Runtime limits and policies.
//!
//! Every limit is explicit and validated before the app can listen. The typed
//! file/environment loader (`steelwake.toml`, `STEELWAKE_*`) is built on top of this
//! struct in the configuration phase.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::codes;
use crate::error::AppError;

/// Smallest header buffer Hyper accepts.
const MIN_HEADER_BYTES: usize = 8 * 1024;

/// Server limits, deadlines and error policy.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ServerConfig {
    /// Maximum request body size in bytes (default 2 MiB). Enforced with or without `Content-Length`.
    pub max_body_bytes: usize,
    /// Maximum JSON body size in bytes (default 1 MiB); the smaller of this and `max_body_bytes` applies.
    pub max_json_bytes: usize,
    /// Maximum size of the request head (default 64 KiB).
    pub max_header_bytes: usize,
    /// Time allowed to receive complete request headers (default 10 s).
    pub header_read_timeout: Duration,
    /// Deadline for one handler invocation (default 30 s).
    pub handler_deadline: Duration,
    /// Time allowed for in-flight work to drain at shutdown before it is cancelled (default 30 s).
    pub shutdown_deadline: Duration,
    /// How long a write to a peer may make no progress before the connection is dropped (default 30 s). It frees
    /// the resources a client that stopped reading would otherwise pin (streamed bodies, `WebSockets`, cap slots).
    pub write_stall_timeout: Duration,
    /// Maximum concurrently executing requests; excess requests get `503` (default 1024).
    pub max_in_flight: usize,
    /// Maximum open connections; the accept loop waits when reached (default 4096).
    pub max_connections: usize,
    /// Convert handler panics into a sanitised `500` instead of dropping the connection (default true).
    pub catch_panics: bool,
    /// Development-only: include the internal cause chain in problem bodies (default false).
    pub expose_error_causes: bool,
    /// Production profile (default false). Development conveniences such as the `OpenAPI` endpoint
    /// are off in production unless explicitly allowed.
    pub production: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            max_body_bytes: 2 * 1024 * 1024,
            max_json_bytes: 1024 * 1024,
            max_header_bytes: 64 * 1024,
            header_read_timeout: Duration::from_secs(10),
            handler_deadline: Duration::from_secs(30),
            shutdown_deadline: Duration::from_secs(30),
            write_stall_timeout: Duration::from_secs(30),
            max_in_flight: 1024,
            max_connections: 4096,
            catch_panics: true,
            expose_error_causes: false,
            production: false,
        }
    }
}

impl ServerConfig {
    /// Checks every limit; called by `App::build` so bad values fail before listen.
    ///
    /// # Errors
    ///
    /// Returns an `INVALID_CONFIG` error naming the first limit that is invalid: a zero body, JSON,
    /// in-flight or connection limit, a header limit below the minimum, or a zero timeout or deadline.
    pub fn validate(&self) -> Result<(), AppError> {
        let bad = |what: &'static str| {
            Err(AppError::from_code(
                &codes::INVALID_CONFIG,
                format!("Invalid server configuration: {what}."),
            ))
        };
        if self.max_body_bytes == 0 {
            return bad("max_body_bytes must be greater than zero");
        }
        if self.max_json_bytes == 0 {
            return bad("max_json_bytes must be greater than zero");
        }
        if self.max_header_bytes < MIN_HEADER_BYTES {
            return bad("max_header_bytes must be at least 8192");
        }
        if self.header_read_timeout.is_zero() {
            return bad("header_read_timeout must be greater than zero");
        }
        if self.handler_deadline.is_zero() {
            return bad("handler_deadline must be greater than zero");
        }
        if self.shutdown_deadline.is_zero() {
            return bad("shutdown_deadline must be greater than zero");
        }
        if self.write_stall_timeout.is_zero() {
            return bad("write_stall_timeout must be greater than zero");
        }
        if self.max_in_flight == 0 {
            return bad("max_in_flight must be greater than zero");
        }
        if self.max_connections == 0 {
            return bad("max_connections must be greater than zero");
        }
        Ok(())
    }

    /// The effective JSON limit.
    pub(crate) fn json_limit(&self) -> usize {
        self.max_json_bytes.min(self.max_body_bytes)
    }
}

/// The file/environment view of [`ServerConfig`]: plain numbers (durations in milliseconds) so it
/// reads naturally from `steelwake.toml` and `STEELWAKE_SERVER__*` variables. Missing keys keep the
/// [`ServerConfig`] defaults. Convert with [`ServerSettings::into_config`], which validates.
///
/// ```toml
/// [server]
/// max_body_bytes = 1048576
/// handler_deadline_ms = 5000
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerSettings {
    /// See [`ServerConfig::max_body_bytes`].
    pub max_body_bytes: usize,
    /// See [`ServerConfig::max_json_bytes`].
    pub max_json_bytes: usize,
    /// See [`ServerConfig::max_header_bytes`].
    pub max_header_bytes: usize,
    /// See [`ServerConfig::header_read_timeout`], in milliseconds.
    pub header_read_timeout_ms: u64,
    /// See [`ServerConfig::handler_deadline`], in milliseconds.
    pub handler_deadline_ms: u64,
    /// See [`ServerConfig::shutdown_deadline`], in milliseconds.
    pub shutdown_deadline_ms: u64,
    /// See [`ServerConfig::write_stall_timeout`], in milliseconds.
    pub write_stall_timeout_ms: u64,
    /// See [`ServerConfig::max_in_flight`].
    pub max_in_flight: usize,
    /// See [`ServerConfig::max_connections`].
    pub max_connections: usize,
    /// See [`ServerConfig::catch_panics`].
    pub catch_panics: bool,
    /// See [`ServerConfig::expose_error_causes`].
    pub expose_error_causes: bool,
    /// See [`ServerConfig::production`].
    pub production: bool,
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

impl Default for ServerSettings {
    fn default() -> Self {
        let c = ServerConfig::default();
        Self {
            max_body_bytes: c.max_body_bytes,
            max_json_bytes: c.max_json_bytes,
            max_header_bytes: c.max_header_bytes,
            header_read_timeout_ms: millis(c.header_read_timeout),
            handler_deadline_ms: millis(c.handler_deadline),
            shutdown_deadline_ms: millis(c.shutdown_deadline),
            write_stall_timeout_ms: millis(c.write_stall_timeout),
            max_in_flight: c.max_in_flight,
            max_connections: c.max_connections,
            catch_panics: c.catch_panics,
            expose_error_causes: c.expose_error_causes,
            production: c.production,
        }
    }
}

impl ServerSettings {
    /// Builds and validates the runtime [`ServerConfig`]; a bad value is a `SWK-E004` startup error.
    ///
    /// # Errors
    ///
    /// Returns an `INVALID_CONFIG` error if the converted configuration fails [`ServerConfig::validate`].
    pub fn into_config(self) -> Result<ServerConfig, AppError> {
        let config = ServerConfig {
            max_body_bytes: self.max_body_bytes,
            max_json_bytes: self.max_json_bytes,
            max_header_bytes: self.max_header_bytes,
            header_read_timeout: Duration::from_millis(self.header_read_timeout_ms),
            handler_deadline: Duration::from_millis(self.handler_deadline_ms),
            shutdown_deadline: Duration::from_millis(self.shutdown_deadline_ms),
            write_stall_timeout: Duration::from_millis(self.write_stall_timeout_ms),
            max_in_flight: self.max_in_flight,
            max_connections: self.max_connections,
            catch_panics: self.catch_panics,
            expose_error_causes: self.expose_error_causes,
            production: self.production,
        };
        config.validate()?;
        Ok(config)
    }
}
