//! Authentication and authorization hooks. Access is **denied by default**: a route that declares neither
//! [`require`] nor [`public`] in its scope answers `403`.

use futures_util::future::{Ready, ready};
use steelwake_core::{AppError, Flow, HookRequest, Result};

use crate::jwt::JwtVerifier;
use crate::principal::Principal;
use crate::{CHALLENGE, CHALLENGE_INVALID_REQUEST, CHALLENGE_INVALID_TOKEN};

/// What a route demands of the caller. Every listed condition must hold (they are `AND`ed); an `Access`
/// with no conditions at all means "any authenticated caller".
///
/// Fails closed:
/// * `any_role(&[])` / `any_scope(&[])` (an empty "at least one of" list, typically a configuration that
///   loaded nothing) can never be satisfied, so every caller is denied. It is **not** "any authenticated caller";
///   use [`Access::authenticated`] for that.
/// * Calling a builder method again adds to the earlier list instead of replacing it: `any_role(&["a"]).any_role(&["b"])`
///   means "`a` or `b`", `all_scopes(&["x"]).all_scopes(&["y"])` means "`x` and `y`". An empty call adds nothing.
/// * `all_roles(&[])` / `all_scopes(&[])` add no requirement.
///
/// ```
/// use steelwake_auth::Access;
/// let admin_writer = Access::authenticated().any_role(&["admin", "editor"]).all_scopes(&["posts:write"]);
/// # let _ = admin_writer;
/// ```
#[derive(Debug, Clone, Default)]
pub struct Access {
    // `None`: no "any of" condition. `Some(empty)`: asked for, never satisfiable.
    any_roles: Option<Vec<String>>,
    all_roles: Vec<String>,
    any_scopes: Option<Vec<String>>,
    all_scopes: Vec<String>,
}

fn extend(list: &mut Vec<String>, items: &[&str]) {
    list.extend(items.iter().map(|i| (*i).to_owned()));
}

fn any_of(list: Option<&Vec<String>>, has: impl Fn(&str) -> bool) -> bool {
    list.is_none_or(|items| items.iter().any(|i| has(i)))
}

impl Access {
    /// Any authenticated caller.
    pub fn authenticated() -> Self {
        Self::default()
    }

    /// The caller has at least one of `roles` (added to any earlier `any_role` list). Never satisfied while the
    /// list is empty.
    #[must_use]
    pub fn any_role(mut self, roles: &[&str]) -> Self {
        extend(self.any_roles.get_or_insert_default(), roles);
        self
    }

    /// The caller has every one of `roles` (added to any earlier `all_roles` list).
    #[must_use]
    pub fn all_roles(mut self, roles: &[&str]) -> Self {
        extend(&mut self.all_roles, roles);
        self
    }

    /// The caller has at least one of `scopes` (added to any earlier `any_scope` list). Never satisfied while
    /// the list is empty.
    #[must_use]
    pub fn any_scope(mut self, scopes: &[&str]) -> Self {
        extend(self.any_scopes.get_or_insert_default(), scopes);
        self
    }

    /// The caller has every one of `scopes` (added to any earlier `all_scopes` list).
    #[must_use]
    pub fn all_scopes(mut self, scopes: &[&str]) -> Self {
        extend(&mut self.all_scopes, scopes);
        self
    }

    /// Whether `principal` satisfies this requirement.
    pub fn allows(&self, principal: &Principal) -> bool {
        any_of(self.any_roles.as_ref(), |r| principal.has_role(r))
            && self.all_roles.iter().all(|r| principal.has_role(r))
            && any_of(self.any_scopes.as_ref(), |s| principal.has_scope(s))
            && self.all_scopes.iter().all(|s| principal.has_scope(s))
    }
}

/// Marks a request as having an explicit access decision (so the default-deny hook lets it through).
#[derive(Debug, Clone, Copy)]
struct Decided;

/// A scope hook (`Module::on_request`) that demands `access`: `401` with a `Bearer` challenge without a
/// verified principal, `403` when the principal lacks the roles/scopes.
pub fn require(
    access: Access,
) -> impl Fn(HookRequest) -> Ready<Result<Flow>> + Send + Sync + 'static {
    move |mut request: HookRequest| {
        let decision = match request.extensions().get::<Principal>() {
            None => Err(AppError::unauthorized(CHALLENGE)),
            Some(principal) if access.allows(principal) => Ok(()),
            Some(principal) => {
                tracing::debug!(target: "steelwake_auth", subject_len = principal.subject.len(), "access denied");
                Err(AppError::forbidden(
                    "You do not have permission to perform this action.",
                ))
            }
        };
        ready(decision.and_then(|()| {
            request.extensions_mut().insert(Decided);
            request.proceed()
        }))
    }
}

/// A scope hook that declares the routes below it public (no authentication needed).
pub fn public() -> impl Fn(HookRequest) -> Ready<Result<Flow>> + Send + Sync + 'static {
    |mut request: HookRequest| {
        request.extensions_mut().insert(Decided);
        ready(request.proceed())
    }
}

/// The root `pre_parsing` hook behind default-deny: a route whose scope never declared [`require`] or
/// [`public`] is refused with `403` (and a `warn` naming the path template is logged).
pub fn deny_undeclared() -> impl Fn(HookRequest) -> Ready<Result<Flow>> + Send + Sync + 'static {
    |request: HookRequest| {
        if request.extensions().get::<Decided>().is_some() {
            return ready(request.proceed());
        }
        tracing::warn!(
            target: "steelwake_auth",
            path = request.path(),
            "route has no access rule (use auth::require or auth::public in its scope); denied by default"
        );
        ready(Err(AppError::forbidden(
            "Access to this resource is not permitted.",
        )))
    }
}

/// Where the bearer token may come from.
#[derive(Debug, Clone, Default)]
pub struct TokenSource {
    cookie: Option<String>,
}

impl TokenSource {
    /// `Authorization: Bearer <token>` only.
    pub fn bearer() -> Self {
        Self::default()
    }

    /// `Authorization: Bearer` **or** the cookie `name`. Cookie credentials are ambient, so pair them with
    /// [`crate::CsrfLayer`].
    ///
    /// # Errors
    /// `SWK-E004` if `name` is not a valid cookie name.
    pub fn bearer_or_cookie(name: &str) -> Result<Self> {
        if !crate::cookie::valid_cookie_name(name) {
            return Err(AppError::from_code(
                &steelwake_core::codes::INVALID_CONFIG,
                "The token cookie name is invalid.",
            ));
        }
        Ok(Self {
            cookie: Some(name.to_owned()),
        })
    }
}

fn is_token68(token: &str) -> bool {
    !token.is_empty()
        && token.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
        })
}

fn invalid_request() -> AppError {
    AppError::unauthorized(CHALLENGE_INVALID_REQUEST)
}

/// Finds the credential, if any. `Ok(None)` = no credentials presented (anonymous); `Err` = presented but malformed.
fn credential(headers: &http::HeaderMap, source: &TokenSource) -> Result<Option<String>> {
    let mut authorization = headers.get_all(http::header::AUTHORIZATION).iter();
    if let Some(first) = authorization.next() {
        if authorization.next().is_some() {
            return Err(invalid_request()); // two Authorization headers: ambiguous
        }
        let value = first.to_str().map_err(|_| invalid_request())?;
        let (scheme, rest) = value.split_once(' ').unwrap_or((value, ""));
        // "Bearer" followed by anything but one space (a tab, say) is a malformed Bearer credential, not another scheme.
        let looks_bearer = value
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("bearer"))
            && value.len() > 6;
        if looks_bearer && !scheme.eq_ignore_ascii_case("bearer") {
            return Err(invalid_request());
        }
        if scheme.eq_ignore_ascii_case("bearer") {
            if !is_token68(rest) || rest.len() > crate::jwt::MAX_TOKEN_BYTES {
                return Err(invalid_request());
            }
            return Ok(Some(rest.to_owned()));
        }
        // Another scheme (Basic, ...): not ours; the route's `require` answers 401 with a Bearer challenge.
    }
    if let Some(name) = &source.cookie {
        let mut found = None;
        for header in headers.get_all(http::header::COOKIE) {
            let header = header.to_str().map_err(|_| invalid_request())?;
            for pair in header.split(';') {
                let Some((key, value)) = pair.trim().split_once('=') else {
                    continue;
                };
                if key == name {
                    if found.is_some() {
                        return Err(invalid_request()); // the same cookie twice: ambiguous
                    }
                    found = Some(value.trim_matches('"').to_owned());
                }
            }
        }
        if let Some(token) = found {
            if !is_token68(&token) || token.len() > crate::jwt::MAX_TOKEN_BYTES {
                return Err(invalid_request());
            }
            return Ok(Some(token));
        }
    }
    Ok(None)
}

/// The root `on_request` hook: verifies a presented token and stores the [`Principal`] in the request.
/// No credentials → anonymous (the route's [`require`] decides); presented-but-bad credentials → `401`
/// with `WWW-Authenticate: Bearer error="invalid_token"` and **no** reason in the body.
pub fn authenticate(
    verifier: std::sync::Arc<JwtVerifier>,
    source: TokenSource,
) -> impl Fn(HookRequest) -> Ready<Result<Flow>> + Send + Sync + 'static {
    move |mut request: HookRequest| {
        ready(
            verified_principal(&verifier, &source, &request).and_then(|principal| {
                if let Some(principal) = principal {
                    request.extensions_mut().insert(principal);
                }
                request.proceed()
            }),
        )
    }
}

/// The principal of the presented token; `Ok(None)` without credentials, `401` for bad ones.
pub(crate) fn verified_principal(
    verifier: &JwtVerifier,
    source: &TokenSource,
    request: &HookRequest,
) -> Result<Option<Principal>> {
    let Some(token) = credential(request.headers(), source)? else {
        return Ok(None);
    };
    verifier.verify(&token).map(Some).map_err(|reason| {
        tracing::debug!(target: "steelwake_auth", reason = reason.label(), "token rejected");
        AppError::unauthorized(CHALLENGE_INVALID_TOKEN)
    })
}
