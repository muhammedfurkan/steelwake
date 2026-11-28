//! OIDC relying-party configuration and validation.

use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, Result, Secret, codes};

/// ID-token signature algorithms this crate can verify. `none` and the HMAC family are **not** representable: a relying party that
/// verifies with a public key must never accept a symmetric algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum IdTokenAlg {
    /// RSASSA-PKCS1-v1_5 with SHA-256 (the OIDC default).
    RS256,
    /// RSASSA-PKCS1-v1_5 with SHA-384.
    RS384,
    /// RSASSA-PKCS1-v1_5 with SHA-512.
    RS512,
    /// RSASSA-PSS with SHA-256.
    PS256,
    /// ECDSA P-256 with SHA-256.
    ES256,
    /// ECDSA P-384 with SHA-384.
    ES384,
}

impl IdTokenAlg {
    pub(crate) fn to_jwt(self) -> jsonwebtoken::Algorithm {
        use jsonwebtoken::Algorithm as A;
        match self {
            Self::RS256 => A::RS256,
            Self::RS384 => A::RS384,
            Self::RS512 => A::RS512,
            Self::PS256 => A::PS256,
            Self::ES256 => A::ES256,
            Self::ES384 => A::ES384,
        }
    }
}

fn default_scopes() -> Vec<String> {
    vec!["openid".to_owned()]
}
fn default_algs() -> Vec<IdTokenAlg> {
    vec![IdTokenAlg::RS256, IdTokenAlg::ES256]
}
const fn default_skew() -> u64 {
    60
}
const fn default_ttl() -> u64 {
    600
}
const fn default_pending() -> usize {
    10_000
}
const fn default_http() -> u64 {
    5_000
}
const fn default_bytes() -> usize {
    1024 * 1024
}
const fn default_refresh() -> u64 {
    30
}
const fn default_jwks_max_age() -> u64 {
    3600
}

/// Relying-party settings. Unknown keys are rejected when loaded through strict configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OidcConfig {
    /// The issuer identifier, exactly as the provider publishes it (`https://accounts.example.com`). Plain `http://` only for
    /// localhost and loopback addresses. The discovery document's `issuer` must equal it **byte for byte**.
    pub issuer: String,
    /// The client ID registered with the provider.
    pub client_id: String,
    /// The client secret of a confidential client (sent with HTTP Basic). Absent: a public client that relies on PKCE alone.
    /// Redacted in `Debug`.
    #[serde(default)]
    pub client_secret: Option<Secret<String>>,
    /// The registered callback URL (`https://` or loopback `http://`, no fragment). Sent as-is and required to match at the token
    /// endpoint.
    pub redirect_uri: String,
    /// Requested scopes; must include `openid` (default `["openid"]`).
    #[serde(default = "default_scopes")]
    pub scopes: Vec<String>,
    /// Accepted ID-token algorithms (default RS256 and ES256).
    #[serde(default = "default_algs")]
    pub allowed_algorithms: Vec<IdTokenAlg>,
    /// Tolerated clock difference for `exp`, `nbf` and `iat` (0–300 s, default 60).
    #[serde(default = "default_skew")]
    pub clock_skew_secs: u64,
    /// When set, `max_age` is requested and the ID token's `auth_time` must be at most this old.
    #[serde(default)]
    pub max_auth_age_secs: Option<u64>,
    /// How long a started sign-in stays valid (30 s – 1 h, default 10 min).
    #[serde(default = "default_ttl")]
    pub pending_ttl_secs: u64,
    /// Most sign-ins in flight at once (1–100 000, default 10 000). Beyond that `begin` fails with 503: the state store is bounded.
    #[serde(default = "default_pending")]
    pub max_pending: usize,
    /// Timeout of each request to the provider (100 ms – 1 min, default 5 s).
    #[serde(default = "default_http")]
    pub http_timeout_ms: u64,
    /// Largest provider response read (1 KiB – 4 MiB, default 1 MiB).
    #[serde(default = "default_bytes")]
    pub max_response_bytes: usize,
    /// Hosts, besides the issuer's own, that the provider's endpoints (authorization, token, JWKS) may live on. Default: none —
    /// the endpoints must be on the issuer's host. (Google, for example, needs `oauth2.googleapis.com` and `www.googleapis.com`.)
    #[serde(default)]
    pub extra_endpoint_hosts: Vec<String>,
    /// Minimum seconds between JWKS refreshes triggered by an unknown key ID (default 30).
    #[serde(default = "default_refresh")]
    pub jwks_min_refresh_secs: u64,
    /// How long a fetched JWKS is trusted before it is fetched again, in seconds (60 s – 1 day, default 1 hour). A key the
    /// provider has revoked stops being accepted at the latest after this long. The cache is also dropped whenever
    /// rediscovery reports a different `jwks_uri`.
    #[serde(default = "default_jwks_max_age")]
    pub jwks_max_age_secs: u64,
    /// PEM file with the CA certificate(s) that sign the provider's certificate (a private CA). Default: the system trust store.
    #[serde(default)]
    pub root_ca_file: Option<String>,
}

impl OidcConfig {
    /// Defaults for everything except the identity of the client.
    pub fn new(
        issuer: impl Into<String>,
        client_id: impl Into<String>,
        redirect_uri: impl Into<String>,
    ) -> Self {
        Self {
            issuer: issuer.into(),
            client_id: client_id.into(),
            client_secret: None,
            redirect_uri: redirect_uri.into(),
            scopes: default_scopes(),
            allowed_algorithms: default_algs(),
            clock_skew_secs: default_skew(),
            max_auth_age_secs: None,
            pending_ttl_secs: default_ttl(),
            max_pending: default_pending(),
            http_timeout_ms: default_http(),
            max_response_bytes: default_bytes(),
            extra_endpoint_hosts: Vec::new(),
            jwks_min_refresh_secs: default_refresh(),
            jwks_max_age_secs: default_jwks_max_age(),
            root_ca_file: None,
        }
    }

    /// Makes this a confidential client.
    #[must_use]
    pub fn with_client_secret(mut self, secret: impl Into<String>) -> Self {
        self.client_secret = Some(Secret::new(secret.into()));
        self
    }

    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004` naming each offending field (never its value).
    #[allow(
        clippy::too_many_lines,
        reason = "one flat list of independent field checks; splitting it would scatter them"
    )]
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(format!("oidc.{path}"), "invalid", message));
        };
        match url::Url::parse(&self.issuer) {
            Ok(url)
                if crate::origin_ok(&url)
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && url.username().is_empty()
                    && url.password().is_none() => {}
            _ => bad(
                "issuer",
                "must be an https URL (http only for loopback) without credentials, query or fragment",
            ),
        }
        let text_ok = |v: &str, max: usize| {
            !v.is_empty()
                && v.len() <= max
                && !v.chars().any(|c| c.is_control() || c.is_whitespace())
        };
        if !text_ok(&self.client_id, 255) {
            bad("client_id", "must be 1-255 characters without whitespace");
        }
        if let Some(secret) = &self.client_secret {
            let v = secret.expose();
            if v.is_empty() || v.len() > 1024 || v.chars().any(char::is_control) {
                bad(
                    "client_secret",
                    "must be 1-1024 characters without control characters",
                );
            }
        }
        match url::Url::parse(&self.redirect_uri) {
            Ok(url)
                if crate::origin_ok(&url)
                    && url.fragment().is_none()
                    && url.username().is_empty()
                    && url.password().is_none() => {}
            _ => bad(
                "redirect_uri",
                "must be an absolute https URL (http only for loopback) without credentials or fragment",
            ),
        }
        if !self.scopes.iter().any(|s| s == "openid") {
            bad("scopes", "must include 'openid'");
        }
        if self.scopes.is_empty()
            || self.scopes.len() > 32
            || self
                .scopes
                .iter()
                .any(|s| !text_ok(s, 128) || s.contains('"') || s.contains('\\'))
        {
            bad(
                "scopes",
                "must be at most 32 scope tokens without whitespace",
            );
        }
        if self.allowed_algorithms.is_empty() {
            bad("allowed_algorithms", "must list at least one algorithm");
        }
        if self.clock_skew_secs > 300 {
            bad("clock_skew_secs", "must be at most 300");
        }
        if self.max_auth_age_secs == Some(0) {
            bad("max_auth_age_secs", "must be positive");
        }
        if !(30..=3600).contains(&self.pending_ttl_secs) {
            bad("pending_ttl_secs", "must be between 30 seconds and 1 hour");
        }
        if !(1..=100_000).contains(&self.max_pending) {
            bad("max_pending", "must be between 1 and 100000");
        }
        if !(100..=60_000).contains(&self.http_timeout_ms) {
            bad("http_timeout_ms", "must be between 100 ms and 1 minute");
        }
        if !(1024..=4 * 1024 * 1024).contains(&self.max_response_bytes) {
            bad("max_response_bytes", "must be between 1 KiB and 4 MiB");
        }
        if !(60..=86_400).contains(&self.jwks_max_age_secs) {
            bad("jwks_max_age_secs", "must be between 60 seconds and 1 day");
        }
        if self
            .extra_endpoint_hosts
            .iter()
            .any(|h| !text_ok(h, 253) || h.contains('/') || h.contains(':') || h.contains('@'))
        {
            bad("extra_endpoint_hosts", "must be bare host names");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The OpenID Connect configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}
