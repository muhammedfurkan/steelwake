//! Email configuration and validation.

use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, Secret, codes};

/// How the connection to the SMTP server is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Security {
    /// Implicit TLS from the first byte (usually port 465).
    Tls,
    /// Plain connection upgraded with `STARTTLS`, which is **required**: a server that does not offer it is an error, never a
    /// silent downgrade (usually port 587).
    StartTls,
    /// No encryption. Accepted only for `localhost` and loopback addresses (a local relay or a test sink).
    None,
}

const fn default_timeout() -> u64 {
    15_000
}
const fn default_retries() -> u32 {
    2
}
const fn default_retry_base() -> u64 {
    200
}
const fn default_message() -> usize {
    10 * 1024 * 1024
}
const fn default_recipients() -> usize {
    50
}
const fn default_pool() -> u32 {
    4
}

/// SMTP settings. Unknown keys are rejected when loaded through strict configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailConfig {
    /// SMTP server host name or address.
    pub host: String,
    /// Port (1–65535).
    pub port: u16,
    /// Transport protection. There is no default: choose.
    pub security: Security,
    /// SMTP user name (set together with `password`). Redacted in `Debug`.
    #[serde(default)]
    pub username: Option<Secret<String>>,
    /// SMTP password. Redacted in `Debug`. Credentials are never sent over [`Security::None`] to a non-loopback host (that
    /// combination is refused at validation).
    #[serde(default)]
    pub password: Option<Secret<String>>,
    /// Default sender address, e.g. `noreply@example.com` or `Example <noreply@example.com>`.
    pub from: String,
    /// Time allowed for **one attempt** to send a message — connecting, TLS, authentication and the transfer — and for each SMTP
    /// command within it (100 ms – 5 min, default 15 s). Raise it for large attachments over slow links.
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// Retries after the first attempt for transient failures (0–5, default 2).
    #[serde(default = "default_retries")]
    pub max_retries: u32,
    /// First retry delay ceiling in milliseconds; it doubles per attempt with full jitter (10 ms – 1 min, default 200 ms).
    #[serde(default = "default_retry_base")]
    pub retry_base_ms: u64,
    /// Largest accepted message, after encoding (1 KiB – 50 MiB, default 10 MiB).
    #[serde(default = "default_message")]
    pub max_message_bytes: usize,
    /// Most recipients (to + cc + bcc) of one message (1–500, default 50).
    #[serde(default = "default_recipients")]
    pub max_recipients: usize,
    /// When non-empty, every recipient's domain must be on this list (case-insensitive, exact match). A safety rail for staging
    /// and development: a misconfigured environment cannot mail real customers.
    #[serde(default)]
    pub allowed_recipient_domains: Vec<String>,
    /// PEM file with the CA certificate(s) that sign the server's certificate (a private CA). Default: the system trust store.
    #[serde(default)]
    pub root_ca_file: Option<String>,
    /// Connections kept in the pool (1–32, default 4).
    #[serde(default = "default_pool")]
    pub pool_size: u32,
}

impl EmailConfig {
    /// Defaults for everything except where to connect.
    pub fn new(
        host: impl Into<String>,
        port: u16,
        security: Security,
        from: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            security,
            username: None,
            password: None,
            from: from.into(),
            timeout_ms: default_timeout(),
            max_retries: default_retries(),
            retry_base_ms: default_retry_base(),
            max_message_bytes: default_message(),
            max_recipients: default_recipients(),
            allowed_recipient_domains: Vec::new(),
            root_ca_file: None,
            pool_size: default_pool(),
        }
    }

    /// Sets the credentials.
    #[must_use]
    pub fn with_credentials(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.username = Some(Secret::new(username.into()));
        self.password = Some(Secret::new(password.into()));
        self
    }

    /// Trusts the CA certificate(s) in `path` (PEM) for the server.
    #[must_use]
    pub fn with_root_ca_file(mut self, path: impl Into<String>) -> Self {
        self.root_ca_file = Some(path.into());
        self
    }

    /// Whether the host is this machine.
    pub(crate) fn host_is_loopback(&self) -> bool {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    }

    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004` naming each offending field (never its value).
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(format!("email.{path}"), "invalid", message));
        };
        let host_ok = !self.host.is_empty()
            && self.host.len() <= 253
            && self.host.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
            });
        if !host_ok {
            bad(
                "host",
                "must be a host name or IP address (at most 253 characters)",
            );
        }
        if self.port == 0 {
            bad("port", "must be between 1 and 65535");
        }
        if self.security == Security::None && !self.host_is_loopback() {
            bad(
                "security",
                "unencrypted SMTP is allowed only to localhost and loopback addresses",
            );
        }
        if self.username.is_some() != self.password.is_some() {
            bad("username", "username and password must be set together");
        }
        for (name, value) in [("username", &self.username), ("password", &self.password)] {
            if let Some(secret) = value {
                let v = secret.expose();
                if v.is_empty() || v.len() > 256 || v.chars().any(char::is_control) {
                    bad(name, "must be 1-256 characters without control characters");
                }
            }
        }
        if crate::parse_mailbox(&self.from).is_err() {
            bad(
                "from",
                "must be an email address, optionally with a display name",
            );
        }
        if !(100..=300_000).contains(&self.timeout_ms) {
            bad("timeout_ms", "must be between 100 ms and 5 minutes");
        }
        if self.max_retries > 5 {
            bad("max_retries", "must be at most 5");
        }
        if !(10..=60_000).contains(&self.retry_base_ms) {
            bad("retry_base_ms", "must be between 10 ms and 1 minute");
        }
        if !(1024..=50 * 1024 * 1024).contains(&self.max_message_bytes) {
            bad("max_message_bytes", "must be between 1 KiB and 50 MiB");
        }
        if !(1..=500).contains(&self.max_recipients) {
            bad("max_recipients", "must be between 1 and 500");
        }
        if self.allowed_recipient_domains.iter().any(|d| {
            d.is_empty()
                || d.len() > 253
                || d.contains('@')
                || d.chars().any(|c| c.is_whitespace() || c.is_control())
        }) {
            bad(
                "allowed_recipient_domains",
                "must be domain names without '@' or whitespace",
            );
        }
        if !(1..=32).contains(&self.pool_size) {
            bad("pool_size", "must be between 1 and 32");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The email configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}
