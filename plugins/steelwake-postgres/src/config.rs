//! Validated configuration. Nothing here is ever logged with the URL.

use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, Secret, codes};

const MAX_TIMEOUT_MS: u64 = 3_600_000;

fn default_max_connections() -> u32 {
    10
}
fn default_acquire_timeout_ms() -> u64 {
    5_000
}
fn default_connect_timeout_ms() -> u64 {
    5_000
}
fn default_statement_timeout_ms() -> u64 {
    30_000
}
fn default_idle_timeout_ms() -> u64 {
    600_000
}
fn default_max_lifetime_ms() -> u64 {
    1_800_000
}
fn default_application_name() -> String {
    "steelwake".to_owned()
}

/// How the connection is encrypted and authenticated (libpq's `sslmode`). There is no silent downgrade for the
/// `verify-*` and `require` modes: if the server does not offer TLS, connecting fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SslMode {
    /// Never use TLS.
    Disable,
    /// Use TLS if the server offers it, otherwise fall back to plain text (an active attacker can force the fallback).
    Prefer,
    /// Require TLS but do **not** verify the server certificate (protects against passive eavesdropping only).
    Require,
    /// Require TLS and a server certificate signed by a trusted CA. The host name is **not** checked: with the system
    /// trust store that accepts a certificate for any host, so use it only with `ssl_root_cert` (a private CA).
    VerifyCa,
    /// Require TLS, a certificate signed by a trusted CA **and** matching the host name. The setting for production.
    VerifyFull,
}

impl SslMode {
    pub(crate) fn to_sqlx(self) -> sqlx::postgres::PgSslMode {
        use sqlx::postgres::PgSslMode;
        match self {
            Self::Disable => PgSslMode::Disable,
            Self::Prefer => PgSslMode::Prefer,
            Self::Require => PgSslMode::Require,
            Self::VerifyCa => PgSslMode::VerifyCa,
            Self::VerifyFull => PgSslMode::VerifyFull,
        }
    }

    fn from_sqlx(mode: sqlx::postgres::PgSslMode) -> Self {
        use sqlx::postgres::PgSslMode;
        match mode {
            PgSslMode::Disable => Self::Disable,
            PgSslMode::Allow | PgSslMode::Prefer => Self::Prefer,
            PgSslMode::Require => Self::Require,
            PgSslMode::VerifyCa => Self::VerifyCa,
            PgSslMode::VerifyFull => Self::VerifyFull,
        }
    }

    fn verifies(self) -> bool {
        matches!(self, Self::VerifyCa | Self::VerifyFull)
    }
}

/// PostgreSQL settings. Unknown keys are rejected when loaded through [`steelwake_core::ConfigBuilder`] strict mode.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostgresConfig {
    /// `postgres://user:password@host:port/database`. Redacted in `Debug`.
    pub url: Secret<String>,
    /// Largest pool size (1–1000).
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
    /// Connections kept open when idle (at most `max_connections`).
    #[serde(default)]
    pub min_connections: u32,
    /// How long a request waits for a free connection before failing with 503.
    #[serde(default = "default_acquire_timeout_ms")]
    pub acquire_timeout_ms: u64,
    /// How long the initial connection attempt may take.
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    /// Server-side `statement_timeout` for every connection (a slow query fails with 504).
    #[serde(default = "default_statement_timeout_ms")]
    pub statement_timeout_ms: u64,
    /// Idle connections are closed after this long.
    #[serde(default = "default_idle_timeout_ms")]
    pub idle_timeout_ms: u64,
    /// Connections are recycled after this long.
    #[serde(default = "default_max_lifetime_ms")]
    pub max_lifetime_ms: u64,
    /// `application_name` shown in `pg_stat_activity`.
    #[serde(default = "default_application_name")]
    pub application_name: String,
    /// Run the migrations passed to [`crate::install`] once at startup. Refused when `production` is set.
    #[serde(default)]
    pub auto_migrate: bool,
    /// Marks this as a production database: no automatic migration, and a connection over the network must use
    /// `verify-full` (`verify-ca` is accepted only together with `ssl_root_cert`, i.e. a private CA: `verify-ca` against
    /// the operating system's trust store accepts a certificate issued to *any* host name); loopback and Unix-socket
    /// connections are exempt.
    #[serde(default)]
    pub production: bool,
    /// TLS mode. When absent the URL's `sslmode` parameter applies (`SQLx`'s default is `prefer`).
    #[serde(default)]
    pub ssl_mode: Option<SslMode>,
    /// PEM file with the CA certificate(s) that sign the server certificate (needs `verify-ca` or `verify-full`).
    /// When absent the operating system's trust store is used.
    #[serde(default)]
    pub ssl_root_cert: Option<String>,
    /// PEM client certificate for mutual TLS (needs `ssl_client_key`).
    #[serde(default)]
    pub ssl_client_cert: Option<String>,
    /// PEM client private key for mutual TLS (needs `ssl_client_cert`).
    #[serde(default)]
    pub ssl_client_key: Option<String>,
}

impl PostgresConfig {
    /// Defaults for everything except the URL.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: Secret::new(url.into()),
            max_connections: default_max_connections(),
            min_connections: 0,
            acquire_timeout_ms: default_acquire_timeout_ms(),
            connect_timeout_ms: default_connect_timeout_ms(),
            statement_timeout_ms: default_statement_timeout_ms(),
            idle_timeout_ms: default_idle_timeout_ms(),
            max_lifetime_ms: default_max_lifetime_ms(),
            application_name: default_application_name(),
            auto_migrate: false,
            production: false,
            ssl_mode: None,
            ssl_root_cert: None,
            ssl_client_cert: None,
            ssl_client_key: None,
        }
    }

    /// Sets the TLS mode (overrides the URL's `sslmode`).
    #[must_use]
    pub fn with_ssl_mode(mut self, mode: SslMode) -> Self {
        self.ssl_mode = Some(mode);
        self
    }

    /// Verifies the server against the CA bundle in `path` (PEM); use with `verify-ca` or `verify-full`.
    #[must_use]
    pub fn with_ssl_root_cert(mut self, path: impl Into<String>) -> Self {
        self.ssl_root_cert = Some(path.into());
        self
    }

    /// Presents a client certificate (mutual TLS).
    #[must_use]
    pub fn with_ssl_client_identity(
        mut self,
        cert: impl Into<String>,
        key: impl Into<String>,
    ) -> Self {
        self.ssl_client_cert = Some(cert.into());
        self.ssl_client_key = Some(key.into());
        self
    }

    /// Whether the connection never leaves this machine (a loopback address, `localhost` or a Unix socket), where
    /// certificate verification protects nothing.
    fn stays_on_this_machine(&self) -> bool {
        let Ok(options) = self
            .url
            .expose()
            .parse::<sqlx::postgres::PgConnectOptions>()
        else {
            return false;
        };
        if options.get_socket().is_some() {
            return true;
        }
        let host = options
            .get_host()
            .trim_start_matches('[')
            .trim_end_matches(']');
        host == "localhost"
            || host.starts_with('/')
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    /// The TLS mode that will be used: the explicit setting, else the URL's `sslmode`, else `prefer`.
    pub(crate) fn effective_ssl_mode(&self) -> SslMode {
        self.ssl_mode.unwrap_or_else(|| {
            self.url
                .expose()
                .parse::<sqlx::postgres::PgConnectOptions>()
                .map_or(SslMode::Prefer, |o| SslMode::from_sqlx(o.get_ssl_mode()))
        })
    }

    /// Checks every field; the error lists each problem by field path and never contains the URL.
    ///
    /// # Errors
    /// `SWK-E004` with one [`FieldIssue`] per invalid field.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, code: &'static str, message: &'static str| {
            issues.push(FieldIssue::new(format!("postgres.{path}"), code, message));
        };
        let url = self.url.expose();
        if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
            bad(
                "url",
                "scheme",
                "must start with postgres:// or postgresql://",
            );
        } else if url.parse::<sqlx::postgres::PgConnectOptions>().is_err() {
            bad("url", "format", "is not a valid PostgreSQL connection URL");
        }
        let mode = self.effective_ssl_mode();
        if (self.ssl_root_cert.is_some()) && !mode.verifies() {
            bad(
                "ssl_root_cert",
                "tls",
                "a CA file is only used with ssl_mode verify-ca or verify-full",
            );
        }
        if self.ssl_client_cert.is_some() != self.ssl_client_key.is_some() {
            bad(
                "ssl_client_cert",
                "tls",
                "ssl_client_cert and ssl_client_key must be set together",
            );
        }
        for (path, value) in [
            ("ssl_root_cert", &self.ssl_root_cert),
            ("ssl_client_cert", &self.ssl_client_cert),
            ("ssl_client_key", &self.ssl_client_key),
        ] {
            if value.as_deref().is_some_and(str::is_empty) {
                bad(path, "format", "must not be empty");
            }
        }
        if self.production && !self.stays_on_this_machine() {
            let strong = mode == SslMode::VerifyFull
                || (mode == SslMode::VerifyCa && self.ssl_root_cert.is_some());
            if !strong {
                bad(
                    "ssl_mode",
                    "production",
                    "a production database reached over the network must use ssl_mode verify-full (verify-ca only together with ssl_root_cert, a private CA: against the system trust store it accepts a certificate for any host name)",
                );
            }
        }
        if !(1..=1000).contains(&self.max_connections) {
            bad("max_connections", "range", "must be between 1 and 1000");
        }
        if self.min_connections > self.max_connections {
            bad(
                "min_connections",
                "range",
                "must not exceed max_connections",
            );
        }
        for (path, value) in [
            ("acquire_timeout_ms", self.acquire_timeout_ms),
            ("connect_timeout_ms", self.connect_timeout_ms),
            ("statement_timeout_ms", self.statement_timeout_ms),
            ("idle_timeout_ms", self.idle_timeout_ms),
            ("max_lifetime_ms", self.max_lifetime_ms),
        ] {
            if !(1..=MAX_TIMEOUT_MS).contains(&value) {
                bad(
                    path,
                    "range",
                    "must be between 1 and 3600000 milliseconds (timeouts are always bounded)",
                );
            }
        }
        let name = &self.application_name;
        if name.is_empty() || name.len() > 63 || name.chars().any(char::is_control) {
            bad(
                "application_name",
                "format",
                "must be 1-63 characters without control characters",
            );
        }
        if self.auto_migrate && self.production {
            bad(
                "auto_migrate",
                "production",
                "automatic migration is refused for production databases; run migrations explicitly",
            );
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The PostgreSQL configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}
