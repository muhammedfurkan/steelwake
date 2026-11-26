//! CSRF protection for cookie-authenticated requests, without any secret to manage: **Origin / Referer / Fetch-Metadata
//! verification** (the OWASP-recommended defence for modern browsers), applied to unsafe methods.
//!
//! * Safe methods (`GET`, `HEAD`, `OPTIONS`, `TRACE`) pass.
//! * With `only_with_cookies` (default) a request that carries no `Cookie` header passes: bearer-token clients are
//!   not exposed to CSRF because the browser never attaches that credential by itself.
//! * `Sec-Fetch-Site: cross-site` is refused unless the `Origin` is explicitly allowed; `same-site` is refused unless
//!   `allow_same_site`; `same-origin`/`none` pass.
//! * Otherwise the `Origin` (or, if absent, the `Referer`'s origin) must be in `allowed_origins` or have the same
//!   host (and port) as the `Host` header. `Origin: null`, no `Origin`/`Referer` at all, or a mismatch → `403`.
//!
//! Pair it with `SameSite=Lax/Strict` cookies ([`crate::SetCookie`]); it is defence in depth, not a replacement.

use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use futures_util::future::BoxFuture;
use http::Method;
use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, HttpBody, Result, codes};

fn yes() -> bool {
    true
}

/// CSRF settings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsrfConfig {
    /// Extra exact origins (`https://app.example.com`) allowed to make unsafe requests, besides the request's own host.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Treat `Sec-Fetch-Site: same-site` as acceptable (sibling subdomains). Default `false`.
    #[serde(default)]
    pub allow_same_site: bool,
    /// Skip the check for requests without a `Cookie` header. Default `true`.
    #[serde(default = "yes")]
    pub only_with_cookies: bool,
}

impl Default for CsrfConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            allow_same_site: false,
            only_with_cookies: true,
        }
    }
}

/// An [`App::outer_layer`](steelwake_core::App::outer_layer) enforcing the policy.
#[derive(Debug, Clone)]
pub struct CsrfLayer {
    config: Arc<CsrfConfig>,
}

impl CsrfLayer {
    /// Validates `config` and builds the layer.
    ///
    /// # Errors
    /// `SWK-E004` if an allowed origin is not `scheme://host[:port]`.
    pub fn new(mut config: CsrfConfig) -> Result<Self> {
        let valid = |o: &str| {
            o.strip_prefix("https://")
                .or_else(|| o.strip_prefix("http://"))
                .is_some_and(|rest| {
                    !rest.is_empty()
                        && !rest
                            .bytes()
                            .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@' | b' '))
                })
        };
        if config.allowed_origins.iter().any(|o| !valid(o)) {
            return Err(AppError::from_code(
                &codes::INVALID_CONFIG,
                "A CSRF allowed origin is invalid.",
            )
            .with_issue(FieldIssue::new(
                "csrf.allowed_origins",
                "format",
                "each origin must be scheme://host[:port] (http or https, no path)",
            )));
        }
        for origin in &mut config.allowed_origins {
            origin.make_ascii_lowercase();
        }
        Ok(Self {
            config: Arc::new(config),
        })
    }
}

impl<S> tower_layer::Layer<S> for CsrfLayer {
    type Service = CsrfService<S>;

    fn layer(&self, inner: S) -> CsrfService<S> {
        CsrfService {
            inner,
            config: Arc::clone(&self.config),
        }
    }
}

/// The service produced by [`CsrfLayer`].
#[derive(Debug, Clone)]
pub struct CsrfService<S> {
    inner: S,
    config: Arc<CsrfConfig>,
}

/// The origin (`scheme://authority`) of a `Referer` URL.
fn referer_origin(referer: &str) -> Option<&str> {
    let after_scheme = referer.find("://")? + 3;
    let end = referer[after_scheme..]
        .find(['/', '?', '#'])
        .map_or(referer.len(), |i| after_scheme + i);
    Some(&referer[..end])
}

impl CsrfConfig {
    /// `true` if the request must be refused.
    fn refuses(&self, request: &http::Request<HttpBody>) -> bool {
        if matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
        ) {
            return false;
        }
        let headers = request.headers();
        if self.only_with_cookies && !headers.contains_key(http::header::COOKIE) {
            return false;
        }
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let origin = text("origin")
            .or_else(|| text("referer").and_then(referer_origin))
            .map(str::to_ascii_lowercase);
        let listed = origin
            .as_deref()
            .is_some_and(|o| self.allowed_origins.iter().any(|a| a == o));
        match text("sec-fetch-site")
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("same-origin" | "none") => return false,
            Some("same-site") if self.allow_same_site => return false,
            Some("same-site" | "cross-site") => return !listed,
            _ => {}
        }
        let Some(origin) = origin else {
            return true; // no Origin and no Referer on an unsafe cookie request
        };
        if origin == "null" {
            return true;
        }
        if listed {
            return false;
        }
        let host = text("host").map(str::to_ascii_lowercase);
        let authority = origin.split_once("://").map(|(_, a)| a);
        match (host.as_deref(), authority) {
            (Some(host), Some(authority)) => host != authority,
            _ => true,
        }
    }
}

impl<S> tower_service::Service<http::Request<HttpBody>> for CsrfService<S>
where
    S: tower_service::Service<
            http::Request<HttpBody>,
            Response = http::Response<HttpBody>,
            Error = Infallible,
        > + Send
        + 'static,
    S::Future: Send + 'static,
{
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = BoxFuture<'static, std::result::Result<Self::Response, Infallible>>;

    fn poll_ready(
        &mut self,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::result::Result<(), Infallible>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<HttpBody>) -> Self::Future {
        if self.config.refuses(&request) {
            tracing::debug!(target: "steelwake_auth", method = %request.method(), "cross-site request refused (CSRF policy)");
            let response = crate::edge::reject(
                AppError::forbidden("The request origin is not allowed."),
                request.headers(),
            );
            return Box::pin(async move { Ok(response) });
        }
        Box::pin(self.inner.call(request))
    }
}
