//! Authentication and authorization for Steelwake.
//!
//! * [`JwtVerifier`] / [`JwtIssuer`]: separate verification and issuance with an explicit algorithm allow-list,
//!   exact issuer, audience, expiry/`nbf`, bounded clock skew, bounded lifetime, `kid`-based key sets and run-time rotation.
//! * [`Principal`]: the typed caller (extractor). Ownership checks stay in the application.
//! * [`install`] + [`require`] / [`public`]: root hooks that authenticate and **deny by default** any route whose
//!   scope declares no access rule; [`Access`] states roles and scopes.
//! * [`install_with_revocations`] + [`RevocationList`]: refuse a token before it expires, by token or by subject.
//! * [`RateLimiter`]: a bounded in-process rate limit per client address, per caller or per any key.
//! * [`Passwords`]: Argon2id with bounded cost, concurrency and input size.
//! * [`CorsLayer`], [`ProxyLayer`], [`CsrfLayer`]: HTTP policy as [`App::outer_layer`](steelwake_core::App::outer_layer)s, and
//!   [`SetCookie`] with safe defaults.
//!
//! There is no custom cryptography here: signatures come from `jsonwebtoken` (ring), password hashing from `argon2`.
//! Not provided: an OAuth server, refresh-token storage, rate limits or revocations shared between instances
//! (`steelwake-oidc` signs users in with an `OpenID` Connect provider).
//!
//! Known limitations (see `docs/threat-model.md`):
//! * **No route is rate limited until you say so.** Password hashing runs behind one process-wide gate ([`PasswordConfig::max_concurrent`],
//!   [`PasswordConfig::queue_timeout_ms`]); sustained login attempts can make [`Passwords::hash`] and [`Passwords::verify`]
//!   answer `503` for every caller, registration included. Put a [`RateLimiter`] on login and registration routes; with several instances also limit at the proxy.
//! * **No token-type separation.** [`JwtIssuer`] sets no `typ`; a token is valid wherever its issuer and audience
//!   are accepted. Use a separate key or audience per token purpose.
//! * **No revocation with plain [`install`]:** a token stays valid until `exp`. Open WebSocket and SSE sessions are not closed
//!   when their token is revoked; the check runs once per request.
//! * [`CsrfLayer`] checks only unsafe requests that carry cookies (by default).
//!
//! **Keep a regression test that sends a request through the HTTP/1 fast path.** Deny-by-default relies on [`install`]
//! registering the `on_request` and `pre_parsing` hooks, which keep requests off the core's fast paths. A test that sends an
//! unauthenticated and an authenticated request over a real socket (`TestServer`, not `TestClient`) to a route with no access
//! rule, a `require` route and a `public` route fails if a core change ever lets a request bypass those hooks; see
//! `tests/http.rs` in this crate for one.

mod cookie;
mod cors;
mod csrf;
mod edge;
mod jwt;
mod password;
mod pem;
mod principal;
mod proxy;
mod rate_limit;
mod rbac;
mod revocation;

pub use cookie::{SameSite, SetCookie};
pub use cors::{CorsConfig, CorsLayer, CorsService};
pub use csrf::{CsrfConfig, CsrfLayer, CsrfService};
pub use jwt::{
    IssueRequest, IssuedToken, JwtAlgorithm, JwtConfig, JwtIssuer, JwtVerifier, KeySet,
    MAX_TOKEN_BYTES, Rejection, SigningKey, VerificationKey,
};
pub use password::{PasswordConfig, Passwords};
pub use principal::Principal;
pub use proxy::{ClientInfo, ProxyLayer, ProxyService, TrustedProxies};
pub use rate_limit::{RateLimitConfig, RateLimiter};
pub use rbac::{Access, TokenSource, authenticate, deny_undeclared, public, require};
pub use revocation::{
    RevocationList, Revocations, authenticate_with_revocations, install_with_revocations,
};

use std::sync::Arc;

use steelwake_core::{App, Result};

pub(crate) const CHALLENGE: &str = "Bearer";
pub(crate) const CHALLENGE_INVALID_TOKEN: &str = "Bearer error=\"invalid_token\"";
pub(crate) const CHALLENGE_INVALID_REQUEST: &str = "Bearer error=\"invalid_request\"";

/// Registers the verifier as a provider and installs the two root hooks: [`authenticate`] (`on_request`) and the
/// default-deny [`deny_undeclared`] (`pre_parsing`). Routes then declare their rule in their scope:
/// `module.on_request(steelwake_auth::require(Access::authenticated().any_role(&["admin"])))` or `…(steelwake_auth::public())`.
///
/// # Errors
/// If a [`JwtVerifier`] provider is already registered.
pub fn install(
    app: &mut App,
    verifier: JwtVerifier,
    source: TokenSource,
) -> Result<Arc<JwtVerifier>> {
    let verifier = Arc::new(verifier);
    app.provide_arc(Arc::clone(&verifier))?;
    app.on_request(authenticate(Arc::clone(&verifier), source));
    app.pre_parsing(deny_undeclared());
    Ok(verifier)
}
