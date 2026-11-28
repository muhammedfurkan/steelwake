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

/// Longest timeout or deadline `validate` accepts (24 hours). Larger values are never useful and, added to the
/// current time, can overflow the clock.
const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// Largest `max_in_flight` and `max_connections`: the most permits a Tokio semaphore can hold.
const MAX_PERMITS: usize = tokio::sync::Semaphore::MAX_PERMITS;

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
    /// Time allowed to receive complete request headers (default 10 s). Bodies of up to 32 KiB are read together
    /// with the head under the same deadline.
    pub header_read_timeout: Duration,
    /// How long a streamed request body (larger than 32 KiB, or chunked) may make no progress (default 10 s). The
    /// timer restarts whenever body bytes arrive; when it runs out the body read fails with `408` (`SWK-E106`),
    /// which frees the in-flight slot a stalled upload would otherwise hold until `handler_deadline`. It applies
    /// only to the time spent waiting for the peer, not to a handler that is slow to read what has arrived.
    pub body_read_timeout: Duration,
    /// Deadline for one handler invocation (default 30 s).
    pub handler_deadline: Duration,
    /// Time allowed for in-flight work to drain at shutdown before it is cancelled (default 30 s).
    pub shutdown_deadline: Duration,
    /// How long a single write to a peer may make no progress before the connection is dropped (default 30 s). It
    /// frees the resources a client that stopped reading would otherwise pin (streamed bodies, `WebSockets`, cap
    /// slots). This is a per-write progress check, not a throughput floor: the timer restarts every time the peer
    /// accepts any bytes, so a client that reads a few bytes more often than this can hold the connection (and a
    /// streamed response or upgraded socket on it) for as long as it likes. Bound such connections with a handler
    /// deadline or a total time limit of your own.
    pub write_stall_timeout: Duration,
    /// Maximum concurrently executing requests; excess requests get `503` (default 1024).
    pub max_in_flight: usize,
    /// Maximum open connections; the accept loop waits when reached (default 4096).
    pub max_connections: usize,
    /// HTTP/2 only (feature `tls`): time a connection has, from the moment TLS is established, to send the client
    /// preface and the first complete request before it is closed (default 10 s).
    pub http2_first_stream_timeout: Duration,
    /// HTTP/2 only (feature `tls`): how long a connection with no request in flight may stay open before the server
    /// ends it with a graceful `GOAWAY` (default 5 min). PING and SETTINGS traffic does not count as activity.
    pub http2_idle_timeout: Duration,
    /// HTTP/2 only (feature `tls`): the longest a connection lives (default 1 hour). After that it gets a graceful
    /// `GOAWAY`, requests in flight may finish for up to `handler_deadline`, and then the connection is closed.
    pub http2_max_connection_age: Duration,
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
            body_read_timeout: Duration::from_secs(10),
            handler_deadline: Duration::from_secs(30),
            shutdown_deadline: Duration::from_secs(30),
            write_stall_timeout: Duration::from_secs(30),
            max_in_flight: 1024,
            max_connections: 4096,
            http2_first_stream_timeout: Duration::from_secs(10),
            http2_idle_timeout: Duration::from_secs(5 * 60),
            http2_max_connection_age: Duration::from_secs(60 * 60),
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
    /// in-flight or connection limit, an in-flight or connection limit above what a Tokio semaphore can hold
    /// (`usize::MAX >> 3`), a header limit below the minimum, or a zero timeout or deadline, or one above 24 hours.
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
        for (name, value) in [
            ("header_read_timeout", self.header_read_timeout),
            ("body_read_timeout", self.body_read_timeout),
            ("handler_deadline", self.handler_deadline),
            ("shutdown_deadline", self.shutdown_deadline),
            ("write_stall_timeout", self.write_stall_timeout),
            (
                "http2_first_stream_timeout",
                self.http2_first_stream_timeout,
            ),
            ("http2_idle_timeout", self.http2_idle_timeout),
            ("http2_max_connection_age", self.http2_max_connection_age),
        ] {
            if value.is_zero() {
                return Err(timeout_error(name, "must be greater than zero"));
            }
            if value > MAX_TIMEOUT {
                return Err(timeout_error(name, "must not exceed 24 hours"));
            }
        }
        if self.max_in_flight == 0 {
            return bad("max_in_flight must be greater than zero");
        }
        if self.max_in_flight > MAX_PERMITS {
            return bad("max_in_flight is too large");
        }
        if self.max_connections == 0 {
            return bad("max_connections must be greater than zero");
        }
        if self.max_connections > MAX_PERMITS {
            return bad("max_connections is too large");
        }
        Ok(())
    }

    /// The effective JSON limit.
    pub(crate) fn json_limit(&self) -> usize {
        self.max_json_bytes.min(self.max_body_bytes)
    }
}

fn timeout_error(name: &str, why: &str) -> AppError {
    AppError::from_code(
        &codes::INVALID_CONFIG,
        format!("Invalid server configuration: {name} {why}."),
    )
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
    /// See [`ServerConfig::body_read_timeout`], in milliseconds.
    pub body_read_timeout_ms: u64,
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
    /// See [`ServerConfig::http2_first_stream_timeout`], in milliseconds.
    pub http2_first_stream_timeout_ms: u64,
    /// See [`ServerConfig::http2_idle_timeout`], in milliseconds.
    pub http2_idle_timeout_ms: u64,
    /// See [`ServerConfig::http2_max_connection_age`], in milliseconds.
    pub http2_max_connection_age_ms: u64,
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
            body_read_timeout_ms: millis(c.body_read_timeout),
            handler_deadline_ms: millis(c.handler_deadline),
            shutdown_deadline_ms: millis(c.shutdown_deadline),
            write_stall_timeout_ms: millis(c.write_stall_timeout),
            max_in_flight: c.max_in_flight,
            max_connections: c.max_connections,
            http2_first_stream_timeout_ms: millis(c.http2_first_stream_timeout),
            http2_idle_timeout_ms: millis(c.http2_idle_timeout),
            http2_max_connection_age_ms: millis(c.http2_max_connection_age),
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
            body_read_timeout: Duration::from_millis(self.body_read_timeout_ms),
            handler_deadline: Duration::from_millis(self.handler_deadline_ms),
            shutdown_deadline: Duration::from_millis(self.shutdown_deadline_ms),
            write_stall_timeout: Duration::from_millis(self.write_stall_timeout_ms),
            max_in_flight: self.max_in_flight,
            max_connections: self.max_connections,
            http2_first_stream_timeout: Duration::from_millis(self.http2_first_stream_timeout_ms),
            http2_idle_timeout: Duration::from_millis(self.http2_idle_timeout_ms),
            http2_max_connection_age: Duration::from_millis(self.http2_max_connection_age_ms),
            catch_panics: self.catch_panics,
            expose_error_causes: self.expose_error_causes,
            production: self.production,
        };
        config.validate()?;
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected(mutate: impl FnOnce(&mut ServerConfig)) -> String {
        let mut config = ServerConfig::default();
        mutate(&mut config);
        let err = config.validate().expect_err("the configuration is invalid");
        assert_eq!(err.code(), "SWK-E004");
        err.detail().to_owned()
    }

    #[test]
    fn the_defaults_are_valid() {
        ServerConfig::default().validate().unwrap();
        ServerSettings::default().into_config().unwrap();
    }

    #[test]
    fn every_timeout_must_be_non_zero_and_at_most_a_day() {
        type Set = fn(&mut ServerConfig, Duration);
        let fields: [(&str, Set); 8] = [
            ("header_read_timeout", |c, d| c.header_read_timeout = d),
            ("body_read_timeout", |c, d| c.body_read_timeout = d),
            ("handler_deadline", |c, d| c.handler_deadline = d),
            ("shutdown_deadline", |c, d| c.shutdown_deadline = d),
            ("write_stall_timeout", |c, d| c.write_stall_timeout = d),
            ("http2_first_stream_timeout", |c, d| {
                c.http2_first_stream_timeout = d;
            }),
            ("http2_idle_timeout", |c, d| c.http2_idle_timeout = d),
            ("http2_max_connection_age", |c, d| {
                c.http2_max_connection_age = d;
            }),
        ];
        for (name, set) in fields {
            let detail = rejected(|c| set(c, Duration::ZERO));
            assert!(detail.contains(name) && detail.contains("zero"), "{detail}");
            for huge in [
                MAX_TIMEOUT + Duration::from_millis(1),
                Duration::from_secs(u64::MAX / 4),
                Duration::MAX,
            ] {
                let detail = rejected(|c| set(c, huge));
                assert!(
                    detail.contains(name) && detail.contains("24 hours"),
                    "{detail}"
                );
            }
            let mut config = ServerConfig::default();
            set(&mut config, MAX_TIMEOUT);
            config.validate().unwrap();
        }
    }

    #[test]
    fn connection_and_in_flight_limits_must_fit_a_semaphore() {
        assert!(rejected(|c| c.max_connections = usize::MAX).contains("max_connections"));
        assert!(rejected(|c| c.max_connections = MAX_PERMITS + 1).contains("too large"));
        assert!(rejected(|c| c.max_in_flight = usize::MAX).contains("max_in_flight"));
        let config = ServerConfig {
            max_connections: MAX_PERMITS,
            max_in_flight: MAX_PERMITS,
            ..ServerConfig::default()
        };
        config.validate().unwrap();
        // The accept loop builds exactly this semaphore: the largest accepted value must not panic.
        let semaphore = tokio::sync::Semaphore::new(config.max_connections);
        assert_eq!(semaphore.available_permits(), MAX_PERMITS);
    }

    #[test]
    fn settings_in_milliseconds_are_validated_too() {
        let settings = ServerSettings {
            body_read_timeout_ms: u64::MAX,
            ..ServerSettings::default()
        };
        assert!(
            settings
                .into_config()
                .expect_err("a huge timeout")
                .detail()
                .contains("body_read_timeout")
        );
        let settings = ServerSettings {
            max_connections: usize::MAX,
            ..ServerSettings::default()
        };
        assert!(settings.into_config().is_err());
        let settings = ServerSettings {
            body_read_timeout_ms: 250,
            http2_idle_timeout_ms: 2_000,
            ..ServerSettings::default()
        };
        let config = settings.into_config().unwrap();
        assert_eq!(config.body_read_timeout, Duration::from_millis(250));
        assert_eq!(config.http2_idle_timeout, Duration::from_secs(2));
    }
}
