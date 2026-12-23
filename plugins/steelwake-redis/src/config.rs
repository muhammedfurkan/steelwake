//! Validated configuration. Nothing here is ever logged with the URL.

use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, Secret, codes};

const MAX_TIMEOUT_MS: u64 = 3_600_000;
/// Longest TTL a cache entry may have (30 days): a cache is not storage.
pub(crate) const MAX_TTL_MS: u64 = 30 * 24 * 3_600_000;

fn default_ttl_ms() -> u64 {
    300_000
}
fn default_connect_timeout_ms() -> u64 {
    3_000
}
fn default_operation_timeout_ms() -> u64 {
    500
}
fn default_reconnect_retries() -> u32 {
    3
}
fn default_reconnect_min_delay_ms() -> u64 {
    50
}
fn default_reconnect_max_delay_ms() -> u64 {
    2_000
}
fn default_max_value_bytes() -> usize {
    1024 * 1024
}

/// What a cache operation does when Redis fails (unreachable, timed out, protocol error).
///
/// There is deliberately **no default**: every application states which one it wants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    /// Treat the cache as absent: reads are misses, writes and deletes are skipped, the failure is logged.
    /// Use for pure caches where the database is the source of truth.
    FailOpen,
    /// Surface the failure as `503` (with `Retry-After`) or `504`. Use when a wrong answer is worse than no answer.
    FailClosed,
}

/// Redis settings. Unknown keys are rejected when loaded through [`steelwake_core::ConfigBuilder`] strict mode.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedisConfig {
    /// `redis://[user:password@]host:port[/db]`, `rediss://…` for TLS, or `unix://…`. Redacted in `Debug`.
    pub url: Secret<String>,
    /// Key prefix owned by this application/module: `[A-Za-z0-9_.-]`, 1–64 characters. Keys are stored as `<namespace>:<key>`.
    pub namespace: String,
    /// What to do when Redis fails. Required.
    pub failure_policy: FailurePolicy,
    /// TTL used by [`crate::Redis::set_default`] (1 ms – 30 days).
    #[serde(default = "default_ttl_ms")]
    pub default_ttl_ms: u64,
    /// How long the initial connection attempt (and each reconnect attempt) may take. With TLS this includes loading the
    /// system trust store, which the `redis` crate does for every connection, also when `tls_ca_file` is set (about 0.2 s on macOS).
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    /// Upper bound for every cache operation, including waiting for a reconnect.
    #[serde(default = "default_operation_timeout_ms")]
    pub operation_timeout_ms: u64,
    /// Reconnect attempts per failure before the operation fails (0–20).
    #[serde(default = "default_reconnect_retries")]
    pub reconnect_retries: u32,
    /// First reconnect delay; it grows exponentially up to `reconnect_max_delay_ms`.
    #[serde(default = "default_reconnect_min_delay_ms")]
    pub reconnect_min_delay_ms: u64,
    /// Longest reconnect delay.
    #[serde(default = "default_reconnect_max_delay_ms")]
    pub reconnect_max_delay_ms: u64,
    /// Largest value accepted by a write (1 byte – 64 MiB).
    #[serde(default = "default_max_value_bytes")]
    pub max_value_bytes: usize,
    /// PEM file with the CA certificate(s) that sign the server certificate (`rediss://` only). When absent the
    /// operating system's trust store is used. The server certificate and its host name are always verified.
    #[serde(default)]
    pub tls_ca_file: Option<String>,
    /// PEM client certificate chain for mutual TLS (`rediss://` only; requires `tls_client_key_file`).
    #[serde(default)]
    pub tls_client_cert_file: Option<String>,
    /// PEM client private key for mutual TLS (`rediss://` only; requires `tls_client_cert_file`).
    #[serde(default)]
    pub tls_client_key_file: Option<String>,
    /// Accept a URL that sends a password over plain `redis://` to a host that is not loopback (`localhost`,
    /// `127.0.0.0/8`, `::1`). Default `false`: validation refuses it, because the password (and every cached value)
    /// would cross the network in cleartext. Set it only on a network you fully trust; prefer `rediss://`.
    #[serde(default)]
    pub allow_plaintext: bool,
}

impl RedisConfig {
    /// Defaults for everything except the URL, namespace and failure policy.
    pub fn new(
        url: impl Into<String>,
        namespace: impl Into<String>,
        failure_policy: FailurePolicy,
    ) -> Self {
        Self {
            url: Secret::new(url.into()),
            namespace: namespace.into(),
            failure_policy,
            default_ttl_ms: default_ttl_ms(),
            connect_timeout_ms: default_connect_timeout_ms(),
            operation_timeout_ms: default_operation_timeout_ms(),
            reconnect_retries: default_reconnect_retries(),
            reconnect_min_delay_ms: default_reconnect_min_delay_ms(),
            reconnect_max_delay_ms: default_reconnect_max_delay_ms(),
            max_value_bytes: default_max_value_bytes(),
            tls_ca_file: None,
            tls_client_cert_file: None,
            tls_client_key_file: None,
            allow_plaintext: false,
        }
    }

    /// Allow a password over plain `redis://` to a non-loopback host (see [`RedisConfig::allow_plaintext`]).
    #[must_use]
    pub fn allow_plaintext(mut self, allow: bool) -> Self {
        self.allow_plaintext = allow;
        self
    }

    /// Verify the server against the CA bundle in `ca_file` (PEM). Only meaningful with a `rediss://` URL.
    #[must_use]
    pub fn with_tls_ca_file(mut self, ca_file: impl Into<String>) -> Self {
        self.tls_ca_file = Some(ca_file.into());
        self
    }

    /// Present a client certificate (mutual TLS). Only meaningful with a `rediss://` URL.
    #[must_use]
    pub fn with_tls_client_identity(
        mut self,
        cert_file: impl Into<String>,
        key_file: impl Into<String>,
    ) -> Self {
        self.tls_client_cert_file = Some(cert_file.into());
        self.tls_client_key_file = Some(key_file.into());
        self
    }

    /// Whether the URL asks for TLS.
    pub(crate) fn uses_tls(&self) -> bool {
        self.url.expose().starts_with("rediss://")
    }

    /// What is wrong with the URL, if anything: `(code, message)`. The message never contains the URL.
    fn url_problem(&self) -> Option<(&'static str, &'static str)> {
        let url = self.url.expose();
        if !(url.starts_with("redis://")
            || url.starts_with("rediss://")
            || url.starts_with("unix://"))
        {
            return Some((
                "scheme",
                "must start with redis://, rediss:// (TLS) or unix://",
            ));
        }
        let Ok(client) = redis::Client::open(url.as_str()) else {
            return Some(("format", "is not a valid Redis connection URL"));
        };
        if url.starts_with("rediss://") && url.contains("#insecure") {
            return Some((
                "insecure",
                "certificate verification cannot be disabled (remove #insecure)",
            ));
        }
        if !self.allow_plaintext && sends_password_in_cleartext(&client) {
            return Some((
                "plaintext",
                "sends a password over plain redis:// to a host that is not loopback: use rediss:// (or set allow_plaintext on a fully trusted network)",
            ));
        }
        None
    }

    /// Checks every field; the error lists each problem by field path and never contains the URL.
    ///
    /// # Errors
    /// `SWK-E004` with one [`FieldIssue`] per invalid field.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, code: &'static str, message: &'static str| {
            issues.push(FieldIssue::new(format!("redis.{path}"), code, message));
        };
        if let Some((code, message)) = self.url_problem() {
            bad("url", code, message);
        }
        let tls_options = [
            ("tls_ca_file", &self.tls_ca_file),
            ("tls_client_cert_file", &self.tls_client_cert_file),
            ("tls_client_key_file", &self.tls_client_key_file),
        ];
        if !self.uses_tls() {
            for (path, value) in tls_options {
                if value.is_some() {
                    bad(path, "tls", "is only valid with a rediss:// URL");
                }
            }
        }
        if self.tls_client_cert_file.is_some() != self.tls_client_key_file.is_some() {
            bad(
                "tls_client_cert_file",
                "tls",
                "tls_client_cert_file and tls_client_key_file must be set together",
            );
        }
        for (path, value) in tls_options {
            if value.as_deref().is_some_and(str::is_empty) {
                bad(path, "format", "must not be empty");
            }
        }
        if let Err(message) = validate_namespace(&self.namespace) {
            bad("namespace", "format", message);
        }
        if !(1..=MAX_TTL_MS).contains(&self.default_ttl_ms) {
            bad(
                "default_ttl_ms",
                "range",
                "must be between 1 millisecond and 30 days",
            );
        }
        for (path, value) in [
            ("connect_timeout_ms", self.connect_timeout_ms),
            ("operation_timeout_ms", self.operation_timeout_ms),
            ("reconnect_min_delay_ms", self.reconnect_min_delay_ms),
            ("reconnect_max_delay_ms", self.reconnect_max_delay_ms),
        ] {
            if !(1..=MAX_TIMEOUT_MS).contains(&value) {
                bad(
                    path,
                    "range",
                    "must be between 1 and 3600000 milliseconds (timeouts are always bounded)",
                );
            }
        }
        if self.reconnect_min_delay_ms > self.reconnect_max_delay_ms {
            bad(
                "reconnect_min_delay_ms",
                "range",
                "must not exceed reconnect_max_delay_ms",
            );
        }
        if self.reconnect_retries > 20 {
            bad("reconnect_retries", "range", "must be at most 20");
        }
        if !(1..=64 * 1024 * 1024).contains(&self.max_value_bytes) {
            bad(
                "max_value_bytes",
                "range",
                "must be between 1 byte and 64 MiB",
            );
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The Redis configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

/// A password that would travel over an unencrypted TCP connection to another machine.
fn sends_password_in_cleartext(client: &redis::Client) -> bool {
    let info = client.get_connection_info();
    let redis::ConnectionAddr::Tcp(host, _) = info.addr() else {
        return false; // TLS, or a unix socket: nothing crosses a network in the clear
    };
    if info.redis_settings().password().is_none() {
        return false;
    }
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    !(host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback()))
}

/// A namespace is a plain label: it never contains `:` (the separator) or glob characters, so one
/// namespace's `SCAN MATCH <ns>:*` can never match another namespace's keys.
pub(crate) fn validate_namespace(namespace: &str) -> std::result::Result<(), &'static str> {
    if namespace.is_empty() || namespace.len() > 64 {
        return Err("must be 1-64 characters");
    }
    if !namespace
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err("may only contain letters, digits, '_', '.' and '-'");
    }
    Ok(())
}
