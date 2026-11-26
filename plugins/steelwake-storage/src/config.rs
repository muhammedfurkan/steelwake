//! Storage configuration and its validation.

use std::time::Duration;

use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, Secret, codes};

const DEFAULT_MAX_OBJECT: u64 = 64 * 1024 * 1024;
/// S3's own limit for one object.
pub(crate) const MAX_OBJECT_LIMIT: u64 = 5 * 1024 * 1024 * 1024;
/// S3 refuses presigned URLs valid for more than seven days.
pub(crate) const MAX_SIGNED_SECONDS: u64 = 7 * 24 * 3600;

const fn yes() -> bool {
    true
}
const fn default_region() -> String {
    String::new()
}
const fn default_signed() -> u64 {
    3600
}
const fn default_request_ms() -> u64 {
    120_000
}
const fn default_connect_ms() -> u64 {
    5_000
}
const fn default_retries() -> u32 {
    3
}
const fn default_retry_ms() -> u64 {
    30_000
}
const fn default_max() -> u64 {
    DEFAULT_MAX_OBJECT
}

/// Settings for an S3-compatible bucket. Unknown keys are rejected when loaded through strict configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StorageConfig {
    /// Endpoint URL of an S3-compatible service (`MinIO`, Ceph, R2, …). Absent: Amazon S3 for `region`.
    /// Plain `http://` is accepted **only** for `localhost` and loopback addresses; credentials never cross the network unencrypted.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Signing region (`us-east-1`, …); many S3-compatible services accept any value.
    #[serde(default = "default_region")]
    pub region: String,
    /// Bucket name (3–63 characters of `a-z`, `0-9`, `.` and `-`).
    pub bucket: String,
    /// Access key ID. Redacted in `Debug`.
    pub access_key_id: Secret<String>,
    /// Secret access key. Redacted in `Debug`.
    pub secret_access_key: Secret<String>,
    /// `https://endpoint/bucket/key` (true, the default) instead of `https://bucket.endpoint/key`.
    #[serde(default = "yes")]
    pub path_style: bool,
    /// Every key lives under this prefix (validated like a key; at most 256 bytes). Callers never see it.
    #[serde(default)]
    pub key_prefix: Option<String>,
    /// Largest object accepted for upload or download (1 byte – 5 GiB, default 64 MiB).
    #[serde(default = "default_max")]
    pub max_object_bytes: u64,
    /// Longest validity of a signed URL (1 second – 7 days, default 1 hour).
    #[serde(default = "default_signed")]
    pub max_signed_url_seconds: u64,
    /// Total time for one HTTP request including the body (100 ms – 1 hour, default 120 s). It bounds the **largest transfer**.
    #[serde(default = "default_request_ms")]
    pub request_timeout_ms: u64,
    /// Time to establish a connection (100 ms – 5 min, default 5 s).
    #[serde(default = "default_connect_ms")]
    pub connect_timeout_ms: u64,
    /// Retries per operation after the first attempt (0–10, default 3): connection errors, timeouts and 5xx, with backoff.
    #[serde(default = "default_retries")]
    pub max_retries: u32,
    /// Total time one operation may spend retrying (100 ms – 10 min, default 30 s).
    #[serde(default = "default_retry_ms")]
    pub retry_timeout_ms: u64,
    /// PEM file with the CA certificate(s) that sign the endpoint's certificate (self-hosted services with a private CA).
    #[serde(default)]
    pub root_ca_file: Option<String>,
}

impl StorageConfig {
    /// Defaults for everything except the bucket and the credentials.
    pub fn new(
        bucket: impl Into<String>,
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
    ) -> Self {
        Self {
            endpoint: None,
            region: "us-east-1".to_owned(),
            bucket: bucket.into(),
            access_key_id: Secret::new(access_key_id.into()),
            secret_access_key: Secret::new(secret_access_key.into()),
            path_style: true,
            key_prefix: None,
            max_object_bytes: DEFAULT_MAX_OBJECT,
            max_signed_url_seconds: default_signed(),
            request_timeout_ms: default_request_ms(),
            connect_timeout_ms: default_connect_ms(),
            max_retries: default_retries(),
            retry_timeout_ms: default_retry_ms(),
            root_ca_file: None,
        }
    }

    /// Sets the endpoint of an S3-compatible service.
    #[must_use]
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Trusts the CA certificates in `path` (PEM) for the endpoint.
    #[must_use]
    pub fn with_root_ca_file(mut self, path: impl Into<String>) -> Self {
        self.root_ca_file = Some(path.into());
        self
    }

    pub(crate) fn request_timeout(&self) -> Duration {
        Duration::from_millis(self.request_timeout_ms)
    }

    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004` naming each offending field (never its value).
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(
                format!("storage.{path}"),
                "invalid",
                message,
            ));
        };
        if !valid_bucket(&self.bucket) {
            bad(
                "bucket",
                "must be 3-63 characters of a-z, 0-9, '.' and '-', starting and ending with a letter or digit",
            );
        }
        let region_ok = !self.region.is_empty()
            && self.region.len() <= 32
            && self
                .region
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !region_ok {
            bad("region", "must be 1-32 characters of a-z, 0-9 and '-'");
        }
        let credential_ok = |v: &str, max: usize| {
            !v.is_empty()
                && v.len() <= max
                && !v.chars().any(|c| c.is_control() || c.is_whitespace())
        };
        if !credential_ok(self.access_key_id.expose(), 128) {
            bad(
                "access_key_id",
                "must be 1-128 characters without whitespace",
            );
        }
        if !credential_ok(self.secret_access_key.expose(), 256) {
            bad(
                "secret_access_key",
                "must be 1-256 characters without whitespace",
            );
        }
        if let Some(endpoint) = &self.endpoint {
            if let Err(why) = check_endpoint(endpoint) {
                bad("endpoint", why);
            }
        }
        if let Some(prefix) = &self.key_prefix {
            if prefix.len() > 256 || crate::validate_key(prefix).is_err() {
                bad(
                    "key_prefix",
                    "must be a valid key of at most 256 bytes without a trailing '/'",
                );
            }
        }
        if !(1..=MAX_OBJECT_LIMIT).contains(&self.max_object_bytes) {
            bad("max_object_bytes", "must be between 1 byte and 5 GiB");
        }
        if !(1..=MAX_SIGNED_SECONDS).contains(&self.max_signed_url_seconds) {
            bad(
                "max_signed_url_seconds",
                "must be between 1 second and 7 days",
            );
        }
        if !(100..=3_600_000).contains(&self.request_timeout_ms) {
            bad("request_timeout_ms", "must be between 100 ms and 1 hour");
        }
        if !(100..=300_000).contains(&self.connect_timeout_ms) {
            bad("connect_timeout_ms", "must be between 100 ms and 5 minutes");
        }
        if self.max_retries > 10 {
            bad("max_retries", "must be at most 10");
        }
        if !(100..=600_000).contains(&self.retry_timeout_ms) {
            bad("retry_timeout_ms", "must be between 100 ms and 10 minutes");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The storage configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }

    /// Whether the endpoint is plain HTTP to this machine (the only plaintext allowed).
    pub(crate) fn endpoint_is_local_http(&self) -> bool {
        self.endpoint
            .as_deref()
            .and_then(|e| url::Url::parse(e).ok())
            .is_some_and(|u| u.scheme() == "http" && is_loopback_host(&u))
    }
}

fn valid_bucket(name: &str) -> bool {
    let bytes = name.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && !name.contains("..")
}

fn is_loopback_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn check_endpoint(endpoint: &str) -> std::result::Result<(), &'static str> {
    let url = url::Url::parse(endpoint).map_err(|_| "is not a valid URL")?;
    if url.username() != "" || url.password().is_some() {
        return Err("must not contain credentials");
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("must not contain a query or fragment");
    }
    match url.scheme() {
        "https" => {}
        "http" if is_loopback_host(&url) => {}
        "http" => return Err("plain http is allowed only for localhost and loopback addresses"),
        _ => return Err("must be an http(s) URL"),
    }
    if url.host().is_none() {
        return Err("must have a host");
    }
    Ok(())
}
