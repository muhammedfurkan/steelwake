//! Authentication and authorization for Steelwake.
//!
//! * [`JwtVerifier`] / [`JwtIssuer`]: separate verification and issuance with an explicit algorithm allow-list,
//!   exact issuer, audience, expiry/`nbf`, bounded clock skew, bounded lifetime, `kid`-based key sets and run-time rotation.
//! * [`Principal`]: the typed caller (extractor). Ownership checks stay in the application.
//! * [`install`] + [`require`] / [`public`]: root hooks that authenticate and **deny by default** any route whose
//!   scope declares no access rule; [`Access`] states roles and scopes.
//! * [`Passwords`]: Argon2id with bounded cost, concurrency and input size.
//! * [`CorsLayer`], [`ProxyLayer`], [`CsrfLayer`]: HTTP policy as [`App::outer_layer`](steelwake_core::App::outer_layer)s, and
//!   [`SetCookie`] with safe defaults.
//!
//! There is no custom cryptography here: signatures come from `jsonwebtoken` (ring), password hashing from `argon2`.
//! Not provided (yet): OAuth/OIDC, token revocation lists, refresh-token storage, rate limiting.

mod cookie;
mod cors;
mod csrf;
mod edge;
mod jwt;
mod password;
mod pem;
mod principal;
mod proxy;
mod rbac;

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
pub use rbac::{Access, TokenSource, authenticate, deny_undeclared, public, require};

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
