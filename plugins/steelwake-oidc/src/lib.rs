//! `OpenID` Connect relying party (authorization-code flow) for Steelwake.
//!
//! What this crate *enforces* (each point has a test against a protocol double, see ADR 0020):
//! * **State, nonce, PKCE and a browser binding.** `begin` creates a random `state`, `nonce` and PKCE verifier (S256 only)
//!   and a random *binding* value that the application stores in an `HttpOnly` cookie. `complete` needs all of them: a
//!   callback whose state is unknown, expired, already used, or presented by a browser that does not hold the binding is
//!   refused (this is what stops login CSRF and session fixation; `state` alone does not). A state works **once**, even when
//!   the sign-in then fails.
//! * **Strict ID-token validation:** algorithm from an allow-list (never `none`, never HMAC), signature from the issuer's
//!   JWKS (key type and curve must fit the algorithm: no algorithm confusion), exact `iss`, `aud` containing the client ID
//!   (and `azp` when there are several audiences), `exp`/`nbf`/`iat` with bounded skew, `nonce`, optional `auth_time`.
//! * **Bounded provider traffic:** the discovery document's `issuer` must equal the configured one byte for byte, every
//!   endpoint must be https (loopback http only) on the issuer's host (or one listed in `extra_endpoint_hosts`), redirects
//!   are never followed, responses are size-limited and every request has a timeout. The proxy environment variables are
//!   ignored.
//! * **Bounded memory:** at most `max_pending` sign-ins in flight; a flood of `begin` calls gets `503`, not an out-of-memory.
//!
//! What it does **not** do: it returns the verified identity and nothing else. The access token and refresh token the
//! provider sends are **dropped**, not stored or returned; there is no `UserInfo` call, no logout/session management, no
//! dynamic client registration, no JWE (encrypted ID tokens), no `private_key_jwt`/`client_secret_jwt`, no back-channel
//! logout. The application owns its own session after `complete` returns (issue it with `steelwake-auth`).
//!
//! Known limitations: [`Oidc::begin`] is normally behind a public route, so a client that sends about 17 requests per second can
//! keep `max_pending` full and real sign-ins then get `SWKOI-005`; **rate-limit the login-start route** (`steelwake_auth::RateLimiter`, or at the proxy).
//! Discovery and the JWKS fetch hold a lock across the network request and there is no stale-on-error: while the provider is slow
//! or unreachable, sign-ins wait and then fail. A fetched JWKS is trusted for `jwks_max_age_secs` (default 1 hour) and dropped
//! when rediscovery reports another `jwks_uri`.
//!
//! Tested against an in-process protocol double, **not** against a real provider (Google, Microsoft, Keycloak, …): their
//! quirks (non-standard `iss`, `email_verified` as a string, extra endpoint hosts) are the application's to verify.

mod config;
mod error;

pub use config::{IdTokenAlg, OidcConfig};

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{DecodingKey, Validation};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use steelwake_core::{App, AppError, FieldIssue, Result};

/// Longest ID token accepted (bytes).
const MAX_ID_TOKEN_BYTES: usize = 16 * 1024;
/// Longest callback query string accepted (bytes).
const MAX_QUERY_BYTES: usize = 8 * 1024;
/// How long a discovery document is trusted.
const DISCOVERY_TTL: Duration = Duration::from_secs(3600);

pub(crate) fn origin_ok(url: &url::Url) -> bool {
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => match url.host() {
            Some(url::Host::Domain(name)) => name == "localhost" || name.ends_with(".localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    }
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| error::provider_failure())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn sha256(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// Constant-time equality of two byte strings of any length (hashing first hides the length too).
fn ct_eq(a: &str, b: &str) -> bool {
    let (x, y) = (sha256(a), sha256(b));
    x.iter()
        .zip(y.iter())
        .fold(0u8, |acc, (p, q)| acc | (p ^ q))
        == 0
}

/// Parses the callback query into a map; a parameter that appears twice is ambiguous (parameter pollution), so it
/// is refused instead of choosing one.
fn parse_callback_params(query: &str) -> Result<HashMap<String, String>> {
    let mut params: HashMap<String, String> = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if params
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(error::state_invalid());
        }
    }
    Ok(params)
}

/// Compares the binding cookie against the stored hash without early exit.
fn check_binding(pending: &Pending, binding: &str) -> Result<()> {
    let presented = sha256(binding);
    if presented
        .iter()
        .zip(pending.binding_hash.iter())
        .fold(0u8, |a, (p, q)| a | (p ^ q))
        != 0
    {
        tracing::warn!(reason = "binding mismatch", "oidc callback refused");
        return Err(error::state_invalid());
    }
    Ok(())
}

/// Refuses a callback in which the provider reported an error or identified itself as a different issuer.
fn check_provider_response(params: &HashMap<String, String>, issuer: &str) -> Result<()> {
    if let Some(provider_error) = params.get("error") {
        let label: String = provider_error
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .take(40)
            .collect();
        tracing::warn!(provider_error = %label, "oidc provider reported an error");
        return Err(error::provider_denied());
    }
    if let Some(iss) = params.get("iss") {
        // RFC 9207: if the provider identifies itself in the response, it must be the issuer we started with.
        if iss != issuer {
            tracing::warn!(reason = "iss parameter mismatch", "oidc callback refused");
            return Err(error::rejected());
        }
    }
    Ok(())
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// `reqwest` is built with `rustls-no-provider`; install `ring` if the process has no provider yet (as `steelwake-storage` does).
fn ensure_crypto_provider() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
}

/// The sign-in to start: send the browser to [`AuthorizationRequest::url`] and store [`AuthorizationRequest::binding`] in a
/// short-lived `HttpOnly`, `Secure`, `SameSite=Lax` cookie. Hand the cookie's value back to [`Oidc::complete`].
pub struct AuthorizationRequest {
    /// The provider's authorization URL (with state, nonce, PKCE challenge and scopes).
    pub url: String,
    /// Random value to put in the browser cookie; the server keeps only its hash.
    pub binding: String,
}

impl std::fmt::Debug for AuthorizationRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorizationRequest")
            .field("url", &"[REDACTED]")
            .field("binding", &"[REDACTED]")
            .finish()
    }
}

/// A verified identity. Only what the provider asserted in a validated ID token.
#[derive(Clone)]
pub struct Identity {
    /// `sub`: the provider's stable user identifier (unique **per issuer**: key your users by `(issuer, subject)`).
    pub subject: String,
    /// `iss`.
    pub issuer: String,
    /// `email` as sent. **Not proof of ownership** unless [`Identity::email_verified`] is `Some(true)`.
    pub email: Option<String>,
    /// `email_verified` when the provider sent a boolean.
    pub email_verified: Option<bool>,
    /// `name`.
    pub name: Option<String>,
    /// `auth_time` (seconds since the epoch) when present.
    pub auth_time: Option<i64>,
    /// Every claim of the token, for application-specific ones (`groups`, `hd`, …).
    pub claims: Map<String, Value>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("issuer", &self.issuer)
            .field("subject", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

struct Pending {
    nonce: String,
    verifier: String,
    binding_hash: [u8; 32],
    created: Instant,
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    code_challenge_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    id_token_signing_alg_values_supported: Option<Vec<String>>,
}

#[derive(Deserialize, Clone)]
struct Jwk {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default, rename = "use")]
    use_: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default)]
    n: Option<String>,
    #[serde(default)]
    e: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<Jwk>,
}

#[derive(Default)]
struct JwksCache {
    keys: Vec<Jwk>,
    fetched: Option<Instant>,
    /// The `jwks_uri` the keys were fetched from.
    uri: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: Option<String>,
}

struct Inner {
    config: OidcConfig,
    http: reqwest::Client,
    pending: Mutex<HashMap<String, Pending>>,
    discovery: tokio::sync::Mutex<Option<(Arc<Discovery>, Instant)>>,
    jwks: tokio::sync::Mutex<JwksCache>,
}

/// The relying party. Cheap to clone.
#[derive(Clone)]
pub struct Oidc {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Oidc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Oidc")
            .field("issuer", &self.inner.config.issuer)
            .finish_non_exhaustive()
    }
}

fn invalid_config(path: &str, why: &'static str) -> AppError {
    AppError::from_code(
        &steelwake_core::codes::INVALID_CONFIG,
        "The OpenID Connect configuration is invalid.",
    )
    .with_issue(FieldIssue::new(path, "invalid", why))
}

impl Oidc {
    /// Validates `config` and builds the HTTP client. **No network call is made** (discovery happens on first use).
    ///
    /// # Errors
    /// `SWK-E004` for invalid settings or an unreadable `root_ca_file`.
    pub fn connect(config: &OidcConfig) -> Result<Self> {
        config.validate()?;
        ensure_crypto_provider();
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_millis(config.http_timeout_ms))
            .connect_timeout(Duration::from_millis(config.http_timeout_ms))
            .user_agent("steelwake-oidc");
        if let Some(path) = &config.root_ca_file {
            let pem = std::fs::read(path)
                .map_err(|_| invalid_config("oidc.root_ca_file", "cannot be read"))?;
            let certificates = reqwest::Certificate::from_pem_bundle(&pem).map_err(|_| {
                invalid_config("oidc.root_ca_file", "is not a valid PEM certificate")
            })?;
            if certificates.is_empty() {
                return Err(invalid_config(
                    "oidc.root_ca_file",
                    "contains no certificate",
                ));
            }
            for certificate in certificates {
                builder = builder.add_root_certificate(certificate);
            }
        }
        let http = builder
            .build()
            .map_err(|_| invalid_config("oidc", "the HTTP client could not be built"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                config: config.clone(),
                http,
                pending: Mutex::new(HashMap::new()),
                discovery: tokio::sync::Mutex::new(None),
                jwks: tokio::sync::Mutex::new(JwksCache::default()),
            }),
        })
    }

    /// The configuration in use.
    pub fn config(&self) -> &OidcConfig {
        &self.inner.config
    }

    /// Number of sign-ins started and not yet completed or expired (diagnostics and tests).
    pub fn pending(&self) -> usize {
        self.inner.pending.lock().map_or(0, |p| p.len())
    }

    /// Test hook: makes every pending sign-in `by` older (to exercise expiry without waiting). Needs the `testing` feature.
    #[cfg(feature = "testing")]
    pub fn age_pending(&self, by: Duration) {
        if let Ok(mut pending) = self.inner.pending.lock() {
            for p in pending.values_mut() {
                p.created = p.created.checked_sub(by).unwrap_or(p.created);
            }
        }
    }

    /// Test hook: makes the cached discovery document and JWKS `by` older. Needs the `testing` feature.
    #[cfg(feature = "testing")]
    pub fn age_caches(&self, by: Duration) {
        if let Ok(mut slot) = self.inner.discovery.try_lock() {
            if let Some((_, fetched)) = slot.as_mut() {
                *fetched = fetched.checked_sub(by).unwrap_or(*fetched);
            }
        }
        if let Ok(mut cache) = self.inner.jwks.try_lock() {
            if let Some(fetched) = cache.fetched.as_mut() {
                *fetched = fetched.checked_sub(by).unwrap_or(*fetched);
            }
        }
    }

    // ---------------------------------------------------------------------------------------------------------------
    // Provider traffic
    // ---------------------------------------------------------------------------------------------------------------

    async fn read_limited(&self, mut response: reqwest::Response) -> Result<Vec<u8>> {
        let limit = self.inner.config.max_response_bytes;
        if response
            .content_length()
            .is_some_and(|n| n > u64::try_from(limit).unwrap_or(u64::MAX))
        {
            tracing::warn!(reason = "response too large", "oidc provider response");
            return Err(error::provider_failure());
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > limit {
                        tracing::warn!(reason = "response too large", "oidc provider response");
                        return Err(error::provider_failure());
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => return Ok(body),
                Err(e) => return Err(map_http_error(&e)),
            }
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>> {
        let response = self
            .inner
            .http
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| map_http_error(&e))?;
        if !response.status().is_success() {
            tracing::warn!(
                status = response.status().as_u16(),
                "oidc provider returned an error status"
            );
            return Err(error::provider_failure());
        }
        self.read_limited(response).await
    }

    fn endpoint_allowed(&self, text: &str, issuer_host: &str) -> Option<url::Url> {
        let url = url::Url::parse(text).ok()?;
        if !origin_ok(&url)
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        let allowed = host == issuer_host
            || self
                .inner
                .config
                .extra_endpoint_hosts
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&host));
        allowed.then_some(url)
    }

    async fn discovery(&self) -> Result<Arc<Discovery>> {
        let mut slot = self.inner.discovery.lock().await;
        if let Some((document, fetched)) = slot.as_ref() {
            if fetched.elapsed() < DISCOVERY_TTL {
                return Ok(Arc::clone(document));
            }
        }
        let config = &self.inner.config;
        let url = format!(
            "{}/.well-known/openid-configuration",
            config.issuer.trim_end_matches('/')
        );
        let body = self.get(&url).await?;
        let document: Discovery = serde_json::from_slice(&body).map_err(|_| {
            tracing::warn!(reason = "discovery document is not valid", "oidc discovery");
            error::provider_failure()
        })?;
        let fail = |reason: &'static str| {
            tracing::warn!(reason, "oidc discovery rejected");
            error::provider_failure()
        };
        // Exact string equality (OIDC Discovery §4.3): a different or merely "equivalent" issuer is a mix-up attempt.
        if document.issuer != config.issuer {
            return Err(fail(
                "issuer in the discovery document differs from the configured issuer",
            ));
        }
        let issuer_host = url::Url::parse(&config.issuer)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .ok_or_else(|| fail("issuer has no host"))?;
        for (name, value) in [
            ("authorization_endpoint", &document.authorization_endpoint),
            ("token_endpoint", &document.token_endpoint),
            ("jwks_uri", &document.jwks_uri),
        ] {
            if self.endpoint_allowed(value, &issuer_host).is_none() {
                tracing::warn!(
                    endpoint = name,
                    "oidc endpoint is not https on an allowed host"
                );
                return Err(error::provider_failure());
            }
        }
        if let Some(methods) = &document.code_challenge_methods_supported {
            if !methods.iter().any(|m| m == "S256") {
                return Err(fail("the provider does not support PKCE S256"));
            }
        }
        if let Some(algs) = &document.id_token_signing_alg_values_supported {
            let ours = &config.allowed_algorithms;
            if !algs.iter().any(|a| ours.iter().any(|o| alg_name(*o) == a)) {
                return Err(fail(
                    "the provider signs ID tokens with no algorithm this client accepts",
                ));
            }
        }
        let document = Arc::new(document);
        *slot = Some((Arc::clone(&document), Instant::now()));
        Ok(document)
    }

    async fn refresh_jwks(&self, cache: &mut JwksCache, uri: &str) -> Result<()> {
        let body = self.get(uri).await?;
        let set: JwkSet = serde_json::from_slice(&body).map_err(|_| {
            tracing::warn!(reason = "jwks is not valid", "oidc jwks");
            error::provider_failure()
        })?;
        cache.keys = set.keys.into_iter().take(64).collect();
        cache.fetched = Some(Instant::now());
        cache.uri = Some(uri.to_owned());
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------------------------
    // The flow
    // ---------------------------------------------------------------------------------------------------------------

    /// Starts a sign-in.
    ///
    /// # Errors
    /// `SWKOI-005` (503) when `max_pending` sign-ins are in flight; `SWKOI-003`/`-006` when discovery fails.
    pub async fn begin(&self) -> Result<AuthorizationRequest> {
        let document = self.discovery().await?;
        let config = &self.inner.config;
        let (state, nonce, verifier, binding) = (
            random_token()?,
            random_token()?,
            random_token()?,
            random_token()?,
        );
        {
            let mut pending = self
                .inner
                .pending
                .lock()
                .map_err(|_| error::provider_failure())?;
            if pending.len() >= config.max_pending {
                let ttl = Duration::from_secs(config.pending_ttl_secs);
                pending.retain(|_, p| p.created.elapsed() < ttl);
            }
            if pending.len() >= config.max_pending {
                return Err(error::too_many());
            }
            pending.insert(
                state.clone(),
                Pending {
                    nonce: nonce.clone(),
                    verifier: verifier.clone(),
                    binding_hash: sha256(&binding),
                    created: Instant::now(),
                },
            );
        }
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let mut url = url::Url::parse(&document.authorization_endpoint)
            .map_err(|_| error::provider_failure())?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", &config.client_id)
                .append_pair("redirect_uri", &config.redirect_uri)
                .append_pair("scope", &config.scopes.join(" "))
                .append_pair("state", &state)
                .append_pair("nonce", &nonce)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256");
            if let Some(age) = config.max_auth_age_secs {
                query.append_pair("max_age", &age.to_string());
            }
        }
        Ok(AuthorizationRequest {
            url: url.into(),
            binding,
        })
    }

    /// Finishes a sign-in from the callback's raw query string and the binding cookie's value.
    ///
    /// The state is consumed first: whatever happens next, it cannot be used again.
    ///
    /// # Errors
    /// `SWKOI-001` (400) for a missing/unknown/expired/reused state or a wrong binding; `SWKOI-002` (403) when the provider
    /// reports an error (denied consent, …); `SWKOI-004` (401) when the provider rejects the code or the ID token fails any
    /// check; `SWKOI-003`/`-006` for provider failures and timeouts.
    pub async fn complete(&self, query: &str, binding: &str) -> Result<Identity> {
        if query.len() > MAX_QUERY_BYTES || binding.len() > 256 {
            return Err(error::state_invalid());
        }
        let params = parse_callback_params(query)?;
        let state = params.get("state").ok_or_else(error::state_invalid)?;
        let pending = self.take_pending(state)?;
        let config = &self.inner.config;
        if pending.created.elapsed() >= Duration::from_secs(config.pending_ttl_secs) {
            return Err(error::state_invalid());
        }
        check_binding(&pending, binding)?;
        check_provider_response(&params, &config.issuer)?;
        let code = params
            .get("code")
            .filter(|c| !c.is_empty() && c.len() <= 2048)
            .ok_or_else(error::state_invalid)?;

        let document = self.discovery().await?;
        let id_token = self.exchange(&document, code, &pending.verifier).await?;
        self.validate(&document, &id_token, &pending.nonce).await
    }

    /// Removes and returns the pending sign-in for `state`; the state can never be used a second time.
    fn take_pending(&self, state: &str) -> Result<Pending> {
        self.inner
            .pending
            .lock()
            .map_err(|_| error::provider_failure())?
            .remove(state)
            .ok_or_else(error::state_invalid)
    }

    async fn exchange(&self, document: &Discovery, code: &str, verifier: &str) -> Result<String> {
        let config = &self.inner.config;
        // The serializer holds a non-`Sync` encoding hook, so it must not live across an `.await`.
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("redirect_uri", &config.redirect_uri)
                .append_pair("code_verifier", verifier);
            if config.client_secret.is_none() {
                form.append_pair("client_id", &config.client_id);
            }
            form.finish()
        };
        let mut request = self
            .inner
            .http
            .post(&document.token_endpoint)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json");
        if let Some(secret) = &config.client_secret {
            // RFC 6749 §2.3.1: both parts are form-urlencoded before Basic encoding.
            let enc =
                |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
            request = request.basic_auth(enc(&config.client_id), Some(enc(secret.expose())));
        }
        let response = request
            .body(body)
            .send()
            .await
            .map_err(|e| map_http_error(&e))?;
        let status = response.status();
        if status.is_client_error() {
            tracing::warn!(
                status = status.as_u16(),
                "oidc token endpoint refused the code"
            );
            return Err(error::rejected());
        }
        if !status.is_success() {
            tracing::warn!(status = status.as_u16(), "oidc token endpoint failed");
            return Err(error::provider_failure());
        }
        let body = self.read_limited(response).await?;
        let parsed: TokenResponse = serde_json::from_slice(&body).map_err(|_| {
            tracing::warn!(
                reason = "token response is not valid JSON",
                "oidc token endpoint"
            );
            error::provider_failure()
        })?;
        // The access and refresh tokens, if any, are deliberately not read: they would otherwise live in a struct.
        parsed.id_token.filter(|t| !t.is_empty()).ok_or_else(|| {
            tracing::warn!(
                reason = "no id_token in the token response",
                "oidc token endpoint"
            );
            error::rejected()
        })
    }

    async fn decoding_key(
        &self,
        document: &Discovery,
        kid: Option<&str>,
        alg: IdTokenAlg,
    ) -> Result<DecodingKey> {
        let mut cache = self.inner.jwks.lock().await;
        let min_refresh = Duration::from_secs(self.inner.config.jwks_min_refresh_secs);
        let max_age = Duration::from_secs(self.inner.config.jwks_max_age_secs);
        // Keys from another `jwks_uri` or older than `jwks_max_age_secs` are not trusted any longer; dropping them also
        // lifts the minimum-refresh limit, which only protects a cache that is still valid.
        if cache.uri.as_deref() != Some(document.jwks_uri.as_str())
            || cache.fetched.is_some_and(|t| t.elapsed() >= max_age)
        {
            *cache = JwksCache::default();
        }
        for round in 0..2 {
            if let Some(jwk) = find_key(&cache.keys, kid, alg) {
                return key_from_jwk(&jwk, alg);
            }
            if round == 0 {
                let due = cache.fetched.is_none_or(|t| t.elapsed() >= min_refresh);
                if !due {
                    break;
                }
                self.refresh_jwks(&mut cache, &document.jwks_uri).await?;
            }
        }
        tracing::warn!(reason = "no matching signing key", "oidc id token rejected");
        Err(error::rejected())
    }

    async fn validate(&self, document: &Discovery, token: &str, nonce: &str) -> Result<Identity> {
        let config = &self.inner.config;
        let reject = |reason: &'static str| {
            tracing::warn!(reason, "oidc id token rejected");
            error::rejected()
        };
        if token.len() > MAX_ID_TOKEN_BYTES {
            return Err(reject("token too large"));
        }
        let header = jsonwebtoken::decode_header(token).map_err(|_| reject("malformed header"))?;
        let alg = config
            .allowed_algorithms
            .iter()
            .copied()
            .find(|a| a.to_jwt() == header.alg)
            .ok_or_else(|| reject("algorithm not allowed"))?;
        let key = self
            .decoding_key(document, header.kid.as_deref(), alg)
            .await?;
        let mut validation = Validation::new(alg.to_jwt());
        validation.set_issuer(&[config.issuer.as_str()]);
        validation.set_audience(&[config.client_id.as_str()]);
        validation.leeway = config.clock_skew_secs;
        validation.validate_nbf = true;
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let data =
            jsonwebtoken::decode::<Map<String, Value>>(token, &key, &validation).map_err(|e| {
                use jsonwebtoken::errors::ErrorKind as K;
                reject(match e.kind() {
                    K::ExpiredSignature => "expired",
                    K::ImmatureSignature => "not yet valid",
                    K::InvalidIssuer => "wrong issuer",
                    K::InvalidAudience => "wrong audience",
                    K::InvalidSignature => "bad signature",
                    K::MissingRequiredClaim(_) => "missing claim",
                    _ => "invalid token",
                })
            })?;
        let claims = data.claims;
        let skew = i64::try_from(config.clock_skew_secs).unwrap_or(0);
        let now = now_unix();

        let subject = claims
            .get("sub")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && s.len() <= 255)
            .ok_or_else(|| reject("bad subject"))?
            .to_owned();
        match claims.get("nonce").and_then(Value::as_str) {
            Some(found) if ct_eq(found, nonce) => {}
            _ => return Err(reject("nonce mismatch")),
        }
        if let Some(azp) = claims.get("azp") {
            if azp.as_str() != Some(config.client_id.as_str()) {
                return Err(reject("authorized party mismatch"));
            }
        } else if claims
            .get("aud")
            .and_then(Value::as_array)
            .is_some_and(|a| a.len() > 1)
        {
            return Err(reject("several audiences without azp"));
        }
        if let Some(iat) = claims.get("iat") {
            match iat.as_i64() {
                Some(iat) if iat <= now + skew => {}
                _ => return Err(reject("issued in the future")),
            }
        }
        let auth_time = claims.get("auth_time").and_then(Value::as_i64);
        if let Some(max_age) = config.max_auth_age_secs {
            let max_age = i64::try_from(max_age).unwrap_or(i64::MAX);
            match auth_time {
                Some(t) if t <= now + skew && now - t <= max_age.saturating_add(skew) => {}
                _ => return Err(reject("authentication too old or missing")),
            }
        }
        let text = |name: &str, max: usize| {
            claims
                .get(name)
                .and_then(Value::as_str)
                .filter(|s| s.len() <= max)
                .map(str::to_owned)
        };
        let email_verified = match claims.get("email_verified") {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        };
        Ok(Identity {
            subject,
            issuer: config.issuer.clone(),
            email: text("email", 320),
            email_verified,
            name: text("name", 256),
            auth_time,
            claims,
        })
    }
}

fn alg_name(alg: IdTokenAlg) -> &'static str {
    match alg {
        IdTokenAlg::RS256 => "RS256",
        IdTokenAlg::RS384 => "RS384",
        IdTokenAlg::RS512 => "RS512",
        IdTokenAlg::PS256 => "PS256",
        IdTokenAlg::ES256 => "ES256",
        IdTokenAlg::ES384 => "ES384",
    }
}

/// A key can verify `alg` only if its type (and curve) fit: this is what prevents algorithm confusion.
fn jwk_fits(jwk: &Jwk, alg: IdTokenAlg) -> bool {
    if jwk.use_.as_deref().is_some_and(|u| u != "sig") {
        return false;
    }
    if jwk.alg.as_deref().is_some_and(|a| a != alg_name(alg)) {
        return false;
    }
    match alg {
        IdTokenAlg::RS256 | IdTokenAlg::RS384 | IdTokenAlg::RS512 | IdTokenAlg::PS256 => {
            jwk.kty == "RSA" && jwk.n.is_some() && jwk.e.is_some()
        }
        IdTokenAlg::ES256 => {
            jwk.kty == "EC"
                && jwk.crv.as_deref() == Some("P-256")
                && jwk.x.is_some()
                && jwk.y.is_some()
        }
        IdTokenAlg::ES384 => {
            jwk.kty == "EC"
                && jwk.crv.as_deref() == Some("P-384")
                && jwk.x.is_some()
                && jwk.y.is_some()
        }
    }
}

fn find_key(keys: &[Jwk], kid: Option<&str>, alg: IdTokenAlg) -> Option<Jwk> {
    match kid {
        Some(kid) => keys
            .iter()
            .find(|k| k.kid.as_deref() == Some(kid) && jwk_fits(k, alg))
            .cloned(),
        None => {
            // Without a `kid` the choice must be unambiguous.
            let mut fitting = keys.iter().filter(|k| jwk_fits(k, alg));
            match (fitting.next(), fitting.next()) {
                (Some(only), None) => Some(only.clone()),
                _ => None,
            }
        }
    }
}

fn key_from_jwk(jwk: &Jwk, alg: IdTokenAlg) -> Result<DecodingKey> {
    let reject = |reason: &'static str| {
        tracing::warn!(reason, "oidc signing key rejected");
        error::rejected()
    };
    match alg {
        IdTokenAlg::ES256 | IdTokenAlg::ES384 => {
            let (x, y) = (
                jwk.x.as_deref().unwrap_or(""),
                jwk.y.as_deref().unwrap_or(""),
            );
            DecodingKey::from_ec_components(x, y).map_err(|_| reject("bad EC key"))
        }
        _ => {
            let (n, e) = (
                jwk.n.as_deref().unwrap_or(""),
                jwk.e.as_deref().unwrap_or(""),
            );
            // 2048 bits is the floor: a provider key shorter than that is not trusted.
            let modulus = URL_SAFE_NO_PAD
                .decode(n)
                .map_err(|_| reject("bad RSA key"))?;
            let significant = modulus.iter().skip_while(|b| **b == 0).count();
            if significant < 256 {
                return Err(reject("RSA key shorter than 2048 bits"));
            }
            DecodingKey::from_rsa_components(n, e).map_err(|_| reject("bad RSA key"))
        }
    }
}

fn map_http_error(error: &reqwest::Error) -> AppError {
    if error.is_timeout() {
        tracing::warn!("oidc provider timed out");
        error::timeout()
    } else {
        tracing::warn!(connect = error.is_connect(), "oidc provider request failed");
        error::provider_failure()
    }
}

/// Registers [`OidcConfig`] and an [`Oidc`] provider on `app` (no network call at build).
///
/// # Errors
/// Invalid configuration or an already registered provider.
pub fn install(app: &mut App, config: OidcConfig) -> Result<&mut App> {
    config.validate()?;
    app.provide(config)?;
    app.provide_with(|config: Arc<OidcConfig>| async move { Oidc::connect(&config) })?;
    Ok(app)
}
