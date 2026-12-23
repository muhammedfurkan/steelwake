//! JWT verification and issuance. They are separate types: a service that only *verifies* never holds a signing key.
//!
//! Verification rules (all enforced, none optional):
//! * the algorithm must be in the configured allow-list **and** equal the algorithm the selected key was registered with
//!   (so `alg: none`, HS-with-a-public-key confusion and algorithm swaps fail);
//! * a verifier mixes either symmetric (`HS*`) or asymmetric algorithms, never both;
//! * signature, `exp`, `nbf`, `iss` (exact), `aud` (must contain one configured audience), `sub` are required and checked,
//!   with a bounded clock skew (at most 120 s);
//! * the token's lifetime (`exp - iat`, or `exp - now` when `iat` is absent) may not exceed `max_token_lifetime_secs`;
//! * `crit` headers are refused; tokens are at most 8 KiB;
//! * key selection by `kid`; keys can be retired (`retire_at`) and the whole key set replaced at run time (rotation).
//!
//! Failure reasons are logged at `debug` (never the token) and never sent to the client.

use std::collections::BTreeSet;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use steelwake_core::{AppError, FieldIssue, Result, codes};

use crate::pem::{self, KeyKind};
use crate::principal::{Principal, valid_label};

/// Longest accepted compact token.
pub const MAX_TOKEN_BYTES: usize = 8 * 1024;
pub(crate) const MAX_LEEWAY_SECS: u64 = 120;
pub(crate) const MAX_LIFETIME_SECS: u64 = 30 * 86_400;
const MAX_ROLES: usize = 64;

/// The signature algorithms this crate will verify or issue. `none` does not exist here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[non_exhaustive]
pub enum JwtAlgorithm {
    /// HMAC-SHA-256 (shared secret ≥ 32 bytes).
    #[serde(rename = "HS256")]
    Hs256,
    /// HMAC-SHA-384.
    #[serde(rename = "HS384")]
    Hs384,
    /// HMAC-SHA-512.
    #[serde(rename = "HS512")]
    Hs512,
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    #[serde(rename = "RS256")]
    Rs256,
    /// ECDSA P-256 with SHA-256.
    #[serde(rename = "ES256")]
    Es256,
    /// ECDSA P-384 with SHA-384.
    #[serde(rename = "ES384")]
    Es384,
    /// Ed25519.
    #[serde(rename = "EdDSA")]
    EdDsa,
}

impl JwtAlgorithm {
    fn lib(self) -> Algorithm {
        match self {
            Self::Hs256 => Algorithm::HS256,
            Self::Hs384 => Algorithm::HS384,
            Self::Hs512 => Algorithm::HS512,
            Self::Rs256 => Algorithm::RS256,
            Self::Es256 => Algorithm::ES256,
            Self::Es384 => Algorithm::ES384,
            Self::EdDsa => Algorithm::EdDSA,
        }
    }

    fn key_kind(self) -> KeyKind {
        match self {
            Self::Rs256 => KeyKind::Rsa,
            Self::Es256 => KeyKind::EcP256,
            Self::Es384 => KeyKind::EcP384,
            _ => KeyKind::Ed25519,
        }
    }

    fn from_lib(alg: Algorithm) -> Option<Self> {
        Some(match alg {
            Algorithm::HS256 => Self::Hs256,
            Algorithm::HS384 => Self::Hs384,
            Algorithm::HS512 => Self::Hs512,
            Algorithm::RS256 => Self::Rs256,
            Algorithm::ES256 => Self::Es256,
            Algorithm::ES384 => Self::Es384,
            Algorithm::EdDSA => Self::EdDsa,
            _ => return None,
        })
    }

    /// Whether this is a shared-secret (HMAC) algorithm.
    pub fn is_symmetric(self) -> bool {
        matches!(self, Self::Hs256 | Self::Hs384 | Self::Hs512)
    }
}

fn invalid_key(message: &'static str) -> AppError {
    AppError::from_code(&codes::INVALID_CONFIG, message)
}

/// A key the verifier accepts.
#[derive(Clone)]
pub struct VerificationKey {
    kid: String,
    algorithm: JwtAlgorithm,
    key: DecodingKey,
    retire_at: Option<u64>,
}

impl std::fmt::Debug for VerificationKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerificationKey")
            .field("kid", &self.kid)
            .field("algorithm", &self.algorithm)
            .field("retire_at", &self.retire_at)
            .field("key", &"[redacted]")
            .finish()
    }
}

fn valid_kid(kid: &str) -> bool {
    valid_label(kid) && kid.len() <= 64
}

impl VerificationKey {
    /// A shared HMAC secret of at least 32 bytes.
    ///
    /// # Errors
    /// `SWK-E004` for a short secret, a bad `kid` or a non-HMAC algorithm.
    pub fn hmac(kid: &str, algorithm: JwtAlgorithm, secret: &[u8]) -> Result<Self> {
        if !algorithm.is_symmetric() {
            return Err(invalid_key(
                "an HMAC secret needs an HS256/384/512 algorithm",
            ));
        }
        check_secret(kid, secret)?;
        Ok(Self {
            kid: kid.to_owned(),
            algorithm,
            key: DecodingKey::from_secret(secret),
            retire_at: None,
        })
    }

    /// A public key in PEM form (`RS256`, `ES256`, `ES384` or `EdDSA`).
    ///
    /// # Errors
    /// `SWK-E004` for a bad `kid`, a symmetric algorithm or an unparsable PEM (the PEM is never echoed).
    pub fn public_pem(kid: &str, algorithm: JwtAlgorithm, pem: &[u8]) -> Result<Self> {
        if algorithm.is_symmetric() || !valid_kid(kid) {
            return Err(invalid_key(
                "a public key needs an asymmetric algorithm and a valid kid",
            ));
        }
        let bytes = pem::public_key(pem, algorithm.key_kind()).ok_or_else(|| {
            invalid_key("the public key is not a valid PEM public key for this algorithm")
        })?;
        let key = match algorithm {
            JwtAlgorithm::Rs256 => DecodingKey::from_rsa_der(&bytes),
            JwtAlgorithm::Es256 | JwtAlgorithm::Es384 => DecodingKey::from_ec_der(&bytes),
            _ => DecodingKey::from_ed_der(&bytes),
        };
        Ok(Self {
            kid: kid.to_owned(),
            algorithm,
            key,
            retire_at: None,
        })
    }

    /// After this Unix time the key no longer verifies (the end of a rotation grace period).
    #[must_use]
    pub fn retire_at(mut self, unix_seconds: u64) -> Self {
        self.retire_at = Some(unix_seconds);
        self
    }

    /// The key id.
    pub fn kid(&self) -> &str {
        &self.kid
    }
}

fn check_secret(kid: &str, secret: &[u8]) -> Result<()> {
    if !valid_kid(kid) {
        return Err(invalid_key("kid must be 1-64 visible ASCII characters"));
    }
    if secret.len() < 32 {
        return Err(invalid_key("an HMAC secret must be at least 32 bytes"));
    }
    Ok(())
}

/// The keys a verifier currently accepts; replaced as a whole on rotation.
#[derive(Debug, Clone, Default)]
pub struct KeySet {
    keys: Vec<VerificationKey>,
}

impl KeySet {
    /// An empty set (rejects everything until keys are added).
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a key.
    ///
    /// # Errors
    /// `SWK-E004` if the `kid` is already present.
    pub fn with(mut self, key: VerificationKey) -> Result<Self> {
        if self.keys.iter().any(|k| k.kid == key.kid) {
            return Err(invalid_key("duplicate kid in the key set"));
        }
        self.keys.push(key);
        Ok(self)
    }
}

/// Verifier settings. Unknown keys are rejected when loaded from configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JwtConfig {
    /// The exact `iss` value tokens must carry.
    pub issuer: String,
    /// Accepted audiences: a token's `aud` must contain at least one.
    pub audiences: Vec<String>,
    /// The allow-list of algorithms. Required: there is no default.
    pub algorithms: Vec<JwtAlgorithm>,
    /// Clock skew tolerated for `exp`/`nbf`/`iat`, 0–120 seconds.
    #[serde(default = "default_leeway")]
    pub leeway_secs: u64,
    /// Longest lifetime a token may claim (`exp - iat`), 1 s – 30 days.
    #[serde(default = "default_lifetime")]
    pub max_token_lifetime_secs: u64,
}

fn default_leeway() -> u64 {
    30
}
fn default_lifetime() -> u64 {
    3600
}

impl JwtConfig {
    /// A config with the default skew (30 s) and maximum lifetime (1 h).
    pub fn new(issuer: impl Into<String>, audiences: &[&str], algorithms: &[JwtAlgorithm]) -> Self {
        Self {
            issuer: issuer.into(),
            audiences: audiences.iter().map(|a| (*a).to_owned()).collect(),
            algorithms: algorithms.to_vec(),
            leeway_secs: default_leeway(),
            max_token_lifetime_secs: default_lifetime(),
        }
    }

    /// Checks every field; one [`FieldIssue`] per problem, no values echoed.
    ///
    /// # Errors
    /// `SWK-E004`.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, code: &'static str, message: &'static str| {
            issues.push(FieldIssue::new(format!("auth.jwt.{path}"), code, message));
        };
        if self.issuer.is_empty()
            || self.issuer.len() > 256
            || self.issuer.chars().any(char::is_control)
        {
            bad(
                "issuer",
                "format",
                "must be 1-256 characters without control characters",
            );
        }
        if self.audiences.is_empty() || self.audiences.iter().any(|a| a.is_empty() || a.len() > 256)
        {
            bad(
                "audiences",
                "format",
                "needs at least one audience of 1-256 characters",
            );
        }
        if self.algorithms.is_empty() {
            bad(
                "algorithms",
                "required",
                "an explicit algorithm allow-list is required",
            );
        }
        let symmetric = self.algorithms.iter().filter(|a| a.is_symmetric()).count();
        if symmetric != 0 && symmetric != self.algorithms.len() {
            bad(
                "algorithms",
                "mixed",
                "symmetric (HS*) and asymmetric algorithms must not be allowed together",
            );
        }
        if self.leeway_secs > MAX_LEEWAY_SECS {
            bad("leeway_secs", "range", "must be at most 120");
        }
        if !(1..=MAX_LIFETIME_SECS).contains(&self.max_token_lifetime_secs) {
            bad(
                "max_token_lifetime_secs",
                "range",
                "must be between 1 second and 30 days",
            );
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error =
            AppError::from_code(&codes::INVALID_CONFIG, "The JWT configuration is invalid.");
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

/// Why a token was refused. Logged, never sent to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rejection {
    /// Not three base64url segments, too large, or an unreadable header/claims.
    Malformed,
    /// A `crit` header.
    CriticalHeader,
    /// The algorithm is not allowed, or differs from the key's.
    Algorithm,
    /// Unknown or retired key, or no `kid` with several keys.
    Key,
    /// Bad signature.
    Signature,
    /// `exp` in the past.
    Expired,
    /// `nbf`/`iat` in the future.
    NotYetValid,
    /// Wrong `iss`.
    Issuer,
    /// Wrong `aud`.
    Audience,
    /// A required claim is missing or has the wrong type.
    Claims,
    /// Longer-lived than `max_token_lifetime_secs`.
    Lifetime,
}

impl Rejection {
    /// A stable label for logs and tests.
    pub fn label(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::CriticalHeader => "critical_header",
            Self::Algorithm => "algorithm",
            Self::Key => "key",
            Self::Signature => "signature",
            Self::Expired => "expired",
            Self::NotYetValid => "not_yet_valid",
            Self::Issuer => "issuer",
            Self::Audience => "audience",
            Self::Claims => "claims",
            Self::Lifetime => "lifetime",
        }
    }
}

#[derive(Debug, Deserialize)]
struct Claims {
    sub: String,
    exp: u64,
    #[serde(default)]
    iat: Option<u64>,
    #[serde(default)]
    jti: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scope: Option<String>,
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Verifies tokens. Cheap to share (`Arc`); keys can be replaced while it serves requests.
#[derive(Debug)]
pub struct JwtVerifier {
    config: JwtConfig,
    keys: RwLock<Arc<KeySet>>,
}

impl JwtVerifier {
    /// Validates `config` and the key set against it.
    ///
    /// # Errors
    /// `SWK-E004` if the config is invalid or a key's algorithm is not in the allow-list.
    pub fn new(config: JwtConfig, keys: KeySet) -> Result<Self> {
        config.validate()?;
        check_keys(&config, &keys)?;
        Ok(Self {
            config,
            keys: RwLock::new(Arc::new(keys)),
        })
    }

    /// Atomically replaces the accepted keys (key rotation without a restart). In-flight verifications finish with the old set.
    ///
    /// # Errors
    /// `SWK-E004` if a key's algorithm is not allowed; the old set stays in place. `500` if the key lock is
    /// poisoned (a thread panicked while holding it): nothing was replaced, so the caller must not assume the
    /// rotation happened.
    pub fn replace_keys(&self, keys: KeySet) -> Result<()> {
        check_keys(&self.config, &keys)?;
        let mut slot = self.keys.write().map_err(|_| {
            AppError::internal("the JWT key set lock is poisoned; keys not replaced")
        })?;
        *slot = Arc::new(keys);
        Ok(())
    }

    /// The `kid`s currently accepted (retired ones excluded).
    pub fn active_kids(&self) -> Vec<String> {
        let now = now_secs();
        self.current()
            .keys
            .iter()
            .filter(|k| k.retire_at.is_none_or(|t| now < t))
            .map(|k| k.kid.clone())
            .collect()
    }

    fn current(&self) -> Arc<KeySet> {
        self.keys.read().map(|k| Arc::clone(&k)).unwrap_or_default()
    }

    /// Verifies a compact JWT and returns the principal it identifies.
    ///
    /// # Errors
    /// A [`Rejection`] naming the (internal) reason.
    pub fn verify(&self, token: &str) -> std::result::Result<Principal, Rejection> {
        if token.len() > MAX_TOKEN_BYTES || token.split('.').count() != 3 {
            return Err(Rejection::Malformed);
        }
        let header_segment = token.split('.').next().unwrap_or_default();
        let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(header_segment)
            .map_err(|_| Rejection::Malformed)?;
        let raw: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|_| Rejection::Malformed)?;
        if raw.get("crit").is_some() {
            return Err(Rejection::CriticalHeader);
        }
        let header = jsonwebtoken::decode_header(token).map_err(|_| Rejection::Algorithm)?;
        let algorithm = JwtAlgorithm::from_lib(header.alg).ok_or(Rejection::Algorithm)?;
        if !self.config.algorithms.contains(&algorithm) {
            return Err(Rejection::Algorithm);
        }

        let keys = self.current();
        let now = now_secs();
        let active = |k: &&VerificationKey| k.retire_at.is_none_or(|t| now < t);
        let key = match header.kid.as_deref() {
            Some(kid) => keys.keys.iter().find(|k| k.kid == kid).filter(active),
            None => {
                let mut only = keys.keys.iter().filter(active);
                match (only.next(), only.next()) {
                    (Some(one), None) => Some(one),
                    _ => None,
                }
            }
        }
        .ok_or(Rejection::Key)?;
        if key.algorithm != algorithm {
            return Err(Rejection::Algorithm);
        }

        let mut validation = Validation::new(algorithm.lib());
        validation.algorithms = vec![algorithm.lib()];
        validation.leeway = self.config.leeway_secs;
        validation.validate_exp = true;
        validation.validate_nbf = true;
        validation.validate_aud = true;
        validation.set_issuer(&[self.config.issuer.as_str()]);
        validation.set_audience(&self.config.audiences);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let data =
            jsonwebtoken::decode::<Claims>(token, &key.key, &validation).map_err(|e| {
                match e.kind() {
                    ErrorKind::ExpiredSignature => Rejection::Expired,
                    ErrorKind::ImmatureSignature => Rejection::NotYetValid,
                    ErrorKind::InvalidIssuer => Rejection::Issuer,
                    ErrorKind::InvalidAudience => Rejection::Audience,
                    ErrorKind::InvalidSignature => Rejection::Signature,
                    ErrorKind::InvalidAlgorithm | ErrorKind::InvalidAlgorithmName => {
                        Rejection::Algorithm
                    }
                    ErrorKind::MissingRequiredClaim(_) | ErrorKind::Json(_) => Rejection::Claims,
                    _ => Rejection::Malformed,
                }
            })?;
        let claims = data.claims;

        // Lifetime and issue-time sanity, on top of exp/nbf.
        let issued = claims.iat.unwrap_or(now);
        if issued > now + self.config.leeway_secs {
            return Err(Rejection::NotYetValid);
        }
        if claims.exp.saturating_sub(issued)
            > self.config.max_token_lifetime_secs + self.config.leeway_secs
        {
            return Err(Rejection::Lifetime);
        }

        build_principal(claims, &self.config.issuer)
    }
}

fn build_principal(claims: Claims, issuer: &str) -> std::result::Result<Principal, Rejection> {
    if claims.sub.is_empty() || claims.sub.len() > 256 || claims.sub.chars().any(char::is_control) {
        return Err(Rejection::Claims);
    }
    if claims.roles.len() > MAX_ROLES || !claims.roles.iter().all(|r| valid_label(r)) {
        return Err(Rejection::Claims);
    }
    let scopes: BTreeSet<String> = claims
        .scope
        .as_deref()
        .unwrap_or("")
        .split(' ')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if scopes.len() > MAX_ROLES || !scopes.iter().all(|s| valid_label(s)) {
        return Err(Rejection::Claims);
    }
    if claims.jti.as_deref().is_some_and(|j| !valid_label(j)) {
        return Err(Rejection::Claims);
    }
    let mut principal = Principal::new(claims.sub);
    principal.roles = claims.roles.into_iter().collect();
    principal.scopes = scopes;
    principal.token_id = claims.jti;
    principal.issuer = issuer.to_owned();
    principal.issued_at = claims.iat;
    principal.expires_at = claims.exp;
    Ok(principal)
}

fn check_keys(config: &JwtConfig, keys: &KeySet) -> Result<()> {
    if keys
        .keys
        .iter()
        .any(|k| !config.algorithms.contains(&k.algorithm))
    {
        return Err(invalid_key(
            "a key uses an algorithm that is not in the allow-list",
        ));
    }
    Ok(())
}

/// A key used to sign tokens. Only an issuing service holds one.
#[derive(Clone)]
pub struct SigningKey {
    kid: String,
    algorithm: JwtAlgorithm,
    key: EncodingKey,
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SigningKey")
            .field("kid", &self.kid)
            .field("algorithm", &self.algorithm)
            .field("key", &"[redacted]")
            .finish()
    }
}

impl SigningKey {
    /// A shared HMAC secret of at least 32 bytes.
    ///
    /// # Errors
    /// `SWK-E004` for a short secret, a bad `kid` or a non-HMAC algorithm.
    pub fn hmac(kid: &str, algorithm: JwtAlgorithm, secret: &[u8]) -> Result<Self> {
        if !algorithm.is_symmetric() {
            return Err(invalid_key(
                "an HMAC secret needs an HS256/384/512 algorithm",
            ));
        }
        check_secret(kid, secret)?;
        Ok(Self {
            kid: kid.to_owned(),
            algorithm,
            key: EncodingKey::from_secret(secret),
        })
    }

    /// A private key in PEM form (`RS256`, `ES256`, `ES384` or `EdDSA`).
    ///
    /// # Errors
    /// `SWK-E004` for a bad `kid`, a symmetric algorithm or an unparsable PEM (never echoed).
    pub fn private_pem(kid: &str, algorithm: JwtAlgorithm, pem: &[u8]) -> Result<Self> {
        if algorithm.is_symmetric() || !valid_kid(kid) {
            return Err(invalid_key(
                "a private key needs an asymmetric algorithm and a valid kid",
            ));
        }
        let der = pem::private_key(pem, algorithm.key_kind()).ok_or_else(|| {
            invalid_key("the private key is not a valid PEM PKCS#8 key for this algorithm")
        })?;
        let key = match algorithm {
            JwtAlgorithm::Rs256 => EncodingKey::from_rsa_der(&der),
            JwtAlgorithm::Es256 | JwtAlgorithm::Es384 => EncodingKey::from_ec_der(&der),
            _ => EncodingKey::from_ed_der(&der),
        };
        Ok(Self {
            kid: kid.to_owned(),
            algorithm,
            key,
        })
    }
}

/// What an issuer needs to say about a token.
#[derive(Debug, Clone)]
pub struct IssueRequest<'a> {
    /// The `sub` claim.
    pub subject: &'a str,
    /// The `roles` claim.
    pub roles: &'a [&'a str],
    /// The `scope` claim (joined with spaces).
    pub scopes: &'a [&'a str],
    /// How long the token lives; `None` uses the issuer's default.
    pub ttl: Option<Duration>,
}

/// A freshly signed token. `Debug` hides the token.
#[derive(Clone)]
pub struct IssuedToken {
    /// The compact JWT (send it to the client, do not log it).
    pub token: String,
    /// The `jti` that was generated.
    pub token_id: String,
    /// Expiry as seconds since the Unix epoch.
    pub expires_at: u64,
}

impl std::fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedToken")
            .field("token", &"[redacted]")
            .field("token_id", &self.token_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Serialize)]
struct OutClaims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'a [String],
    iat: u64,
    nbf: u64,
    exp: u64,
    jti: &'a str,
    roles: &'a [&'a str],
    #[serde(skip_serializing_if = "String::is_empty")]
    scope: String,
}

/// Signs tokens: a fixed issuer and audience, a default and a maximum lifetime, a random `jti` for each token.
#[derive(Debug, Clone)]
pub struct JwtIssuer {
    key: SigningKey,
    issuer: String,
    audiences: Vec<String>,
    default_ttl: Duration,
    max_ttl: Duration,
}

impl JwtIssuer {
    /// Creates an issuer. `default_ttl` must not exceed `max_ttl`, which is at most 30 days.
    ///
    /// # Errors
    /// `SWK-E004` for an empty issuer/audience or bad lifetimes.
    pub fn new(
        key: SigningKey,
        issuer: impl Into<String>,
        audiences: &[&str],
        default_ttl: Duration,
        max_ttl: Duration,
    ) -> Result<Self> {
        let issuer = issuer.into();
        let bad = issuer.is_empty()
            || audiences.is_empty()
            || audiences.iter().any(|a| a.is_empty())
            || default_ttl.is_zero()
            || default_ttl > max_ttl
            || max_ttl > Duration::from_secs(MAX_LIFETIME_SECS);
        if bad {
            return Err(invalid_key(
                "an issuer needs a non-empty issuer and audience, and 0 < default_ttl <= max_ttl <= 30 days",
            ));
        }
        Ok(Self {
            key,
            issuer,
            audiences: audiences.iter().map(|a| (*a).to_owned()).collect(),
            default_ttl,
            max_ttl,
        })
    }

    /// Signs a token for `request`, valid from now.
    ///
    /// # Errors
    /// `400` for an invalid subject/role/scope or a TTL above the maximum; `500` if signing fails.
    pub fn issue(&self, request: &IssueRequest<'_>) -> Result<IssuedToken> {
        self.issue_at(request, SystemTime::now())
    }

    /// Like [`JwtIssuer::issue`] with an explicit issue time (tests, back-dated or scheduled tokens).
    ///
    /// # Errors
    /// As [`JwtIssuer::issue`].
    pub fn issue_at(&self, request: &IssueRequest<'_>, now: SystemTime) -> Result<IssuedToken> {
        let ttl = request.ttl.unwrap_or(self.default_ttl);
        if ttl.is_zero() || ttl > self.max_ttl {
            return Err(AppError::bad_request(
                "The token lifetime is outside the allowed range.",
            ));
        }
        let subject_ok = !request.subject.is_empty()
            && request.subject.len() <= 256
            && !request.subject.chars().any(char::is_control);
        let labels_ok = request.roles.len() <= MAX_ROLES
            && request.scopes.len() <= MAX_ROLES
            && request
                .roles
                .iter()
                .chain(request.scopes)
                .all(|l| valid_label(l));
        if !subject_ok || !labels_ok {
            return Err(AppError::bad_request(
                "The token subject, roles or scopes are invalid.",
            ));
        }
        let iat = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).map_err(AppError::internal)?;
        let jti: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let claims = OutClaims {
            iss: &self.issuer,
            sub: request.subject,
            aud: &self.audiences,
            iat,
            nbf: iat,
            exp: iat + ttl.as_secs().max(1),
            jti: &jti,
            roles: request.roles,
            scope: request.scopes.join(" "),
        };
        let mut header = Header::new(self.key.algorithm.lib());
        header.kid = Some(self.key.kid.clone());
        let token = jsonwebtoken::encode(&header, &claims, &self.key.key)
            .map_err(|e| AppError::internal("could not sign the token").with_source(e))?;
        let expires_at = claims.exp;
        Ok(IssuedToken {
            token,
            token_id: jti.clone(),
            expires_at,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // test code: failing loudly is the point

    use std::sync::Arc;

    use super::*;

    const SECRET: &[u8] = b"test-only-secret-0123456789abcdef-0123456789";

    fn verifier() -> JwtVerifier {
        let key = VerificationKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap();
        JwtVerifier::new(
            JwtConfig::new(
                "https://auth.example.test",
                &["api"],
                &[JwtAlgorithm::Hs256],
            ),
            KeySet::new().with(key).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn replace_keys_reports_a_poisoned_lock_instead_of_pretending_to_rotate() {
        let verifier = Arc::new(verifier());
        let poisoner = Arc::clone(&verifier);
        let joined = std::thread::spawn(move || {
            let _guard = poisoner.keys.write().unwrap();
            panic!("poison the key lock");
        })
        .join();
        assert!(joined.is_err());
        let error = verifier.replace_keys(KeySet::new()).unwrap_err();
        assert_eq!(error.status().as_u16(), 500);
    }
}
