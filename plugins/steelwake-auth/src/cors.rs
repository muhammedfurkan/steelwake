//! CORS as an outer layer, so it also answers preflights for routes that only register `GET` and for unknown paths.
//!
//! Default deny: with no `allowed_origins` no origin is allowed. Origins are compared exactly (`https://app.example.com`,
//! no wildcard subdomains). `*` is only valid without credentials and never combined with other entries. A request
//! from a disallowed origin is passed to the application **without** CORS headers (the browser then blocks the
//! response); a disallowed *preflight* is answered `403`.

use std::convert::Infallible;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use futures_util::future::BoxFuture;
use http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ACCESS_CONTROL_MAX_AGE,
    ACCESS_CONTROL_REQUEST_HEADERS, ACCESS_CONTROL_REQUEST_METHOD, ORIGIN, VARY,
};
use http::{HeaderValue, Method, StatusCode};
use serde::Deserialize;
use steelwake_core::{AppError, FieldIssue, HttpBody, Result, codes};

fn default_methods() -> Vec<String> {
    vec!["GET".into(), "HEAD".into(), "POST".into()]
}
fn default_max_age() -> u64 {
    600
}

/// CORS settings. Unknown keys are rejected when loaded from configuration.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorsConfig {
    /// Exact origins (`https://app.example.com`, `http://localhost:3000`) or the single entry `"*"`. Empty = deny all.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// Send `Access-Control-Allow-Credentials: true`. Incompatible with `"*"`.
    #[serde(default)]
    pub allow_credentials: bool,
    /// Methods allowed in a preflight. Default `GET`, `HEAD`, `POST`.
    #[serde(default = "default_methods")]
    pub allowed_methods: Vec<String>,
    /// Request headers allowed in a preflight (exact names, case-insensitive; no `*`).
    #[serde(default)]
    pub allowed_headers: Vec<String>,
    /// Response headers scripts may read.
    #[serde(default)]
    pub expose_headers: Vec<String>,
    /// How long a preflight may be cached, 0–86400 seconds. Default 600.
    #[serde(default = "default_max_age")]
    pub max_age_secs: u64,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            allowed_origins: Vec::new(),
            allow_credentials: false,
            allowed_methods: default_methods(),
            allowed_headers: Vec::new(),
            expose_headers: Vec::new(),
            max_age_secs: default_max_age(),
        }
    }
}

fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// `scheme://host[:port]` with nothing else.
fn valid_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    if rest.is_empty()
        || rest
            .bytes()
            .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@' | b' '))
    {
        return false;
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if !rest.ends_with(']') && !port.is_empty() => (host, Some(port)),
        _ => (rest, None),
    };
    !host.is_empty() && port.is_none_or(|p| p.parse::<u16>().is_ok())
}

impl CorsConfig {
    /// Checks every field; no values echoed.
    ///
    /// # Errors
    /// `SWK-E004`, one issue per problem.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, code: &'static str, message: &'static str| {
            issues.push(FieldIssue::new(format!("cors.{path}"), code, message));
        };
        let any = self.allowed_origins.iter().any(|o| o == "*");
        if any && self.allowed_origins.len() > 1 {
            bad(
                "allowed_origins",
                "mixed",
                "\"*\" cannot be combined with other origins",
            );
        }
        if any && self.allow_credentials {
            bad(
                "allow_credentials",
                "wildcard",
                "credentials cannot be allowed with the \"*\" origin",
            );
        }
        if self
            .allowed_origins
            .iter()
            .any(|o| o != "*" && !valid_origin(o))
        {
            bad(
                "allowed_origins",
                "format",
                "each origin must be scheme://host[:port] (http or https, no path)",
            );
        }
        if self.allowed_methods.is_empty()
            || self.allowed_methods.iter().any(|m| {
                !is_token(m) || matches!(m.to_ascii_uppercase().as_str(), "CONNECT" | "TRACE")
            })
        {
            bad(
                "allowed_methods",
                "format",
                "must be HTTP method names (not CONNECT or TRACE)",
            );
        }
        if self
            .allowed_headers
            .iter()
            .any(|h| !is_token(h) || h == "*")
        {
            bad(
                "allowed_headers",
                "format",
                "must be explicit header names (no wildcard)",
            );
        }
        if self.expose_headers.iter().any(|h| !is_token(h) || h == "*") {
            bad(
                "expose_headers",
                "format",
                "must be explicit header names (no wildcard)",
            );
        }
        if self.max_age_secs > 86_400 {
            bad("max_age_secs", "range", "must be at most 86400");
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error =
            AppError::from_code(&codes::INVALID_CONFIG, "The CORS configuration is invalid.");
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

#[derive(Debug)]
struct Policy {
    any: bool,
    origins: Vec<String>,
    credentials: bool,
    methods: Vec<Method>,
    methods_header: HeaderValue,
    headers: Vec<String>,
    expose: Option<HeaderValue>,
    max_age: HeaderValue,
}

/// An [`App::outer_layer`](steelwake_core::App::outer_layer) implementing the policy.
#[derive(Debug, Clone)]
pub struct CorsLayer {
    policy: Arc<Policy>,
}

impl CorsLayer {
    /// Validates `config` and builds the layer.
    ///
    /// # Errors
    /// `SWK-E004` when the configuration fails [`CorsConfig::validate`], or when the allowed methods or the
    /// exposed headers cannot be rendered as header values.
    pub fn new(config: CorsConfig) -> Result<Self> {
        config.validate()?;
        let methods: Vec<Method> = config
            .allowed_methods
            .iter()
            .filter_map(|m| Method::from_bytes(m.to_ascii_uppercase().as_bytes()).ok())
            .collect();
        let methods_header = HeaderValue::from_str(
            &methods
                .iter()
                .map(Method::as_str)
                .collect::<Vec<_>>()
                .join(", "),
        )
        .map_err(|_| {
            AppError::from_code(&codes::INVALID_CONFIG, "The CORS methods are invalid.")
        })?;
        let expose = if config.expose_headers.is_empty() {
            None
        } else {
            Some(
                HeaderValue::from_str(&config.expose_headers.join(", ")).map_err(|_| {
                    AppError::from_code(
                        &codes::INVALID_CONFIG,
                        "The CORS expose headers are invalid.",
                    )
                })?,
            )
        };
        Ok(Self {
            policy: Arc::new(Policy {
                any: config.allowed_origins.iter().any(|o| o == "*"),
                origins: config
                    .allowed_origins
                    .into_iter()
                    .map(|o| o.to_ascii_lowercase())
                    .collect(),
                credentials: config.allow_credentials,
                methods,
                methods_header,
                headers: config
                    .allowed_headers
                    .into_iter()
                    .map(|h| h.to_ascii_lowercase())
                    .collect(),
                expose,
                max_age: HeaderValue::from(config.max_age_secs),
            }),
        })
    }
}

impl Policy {
    fn origin_allowed(&self, origin: &str) -> bool {
        self.any || self.origins.iter().any(|o| o == origin)
    }

    /// Adds the CORS headers of an allowed request to a response.
    fn decorate(&self, origin: &HeaderValue, headers: &mut http::HeaderMap) {
        if self.any {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        } else {
            headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
            headers.append(VARY, HeaderValue::from_static("Origin"));
        }
        if self.credentials {
            headers.insert(
                ACCESS_CONTROL_ALLOW_CREDENTIALS,
                HeaderValue::from_static("true"),
            );
        }
        if let Some(expose) = &self.expose {
            headers.insert(ACCESS_CONTROL_EXPOSE_HEADERS, expose.clone());
        }
    }
}

impl<S> tower_layer::Layer<S> for CorsLayer {
    type Service = CorsService<S>;

    fn layer(&self, inner: S) -> CorsService<S> {
        CorsService {
            inner,
            policy: Arc::clone(&self.policy),
        }
    }
}

/// The service produced by [`CorsLayer`].
#[derive(Debug, Clone)]
pub struct CorsService<S> {
    inner: S,
    policy: Arc<Policy>,
}

impl<S> tower_service::Service<http::Request<HttpBody>> for CorsService<S>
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
        let policy = Arc::clone(&self.policy);
        let Some(origin) = request.headers().get(ORIGIN).cloned() else {
            // Not a CORS request. Responses may still differ by Origin elsewhere, so cache keys must include it.
            let future = self.inner.call(request);
            return Box::pin(async move {
                let mut response = future.await?;
                if !policy.any {
                    response
                        .headers_mut()
                        .append(VARY, HeaderValue::from_static("Origin"));
                }
                Ok(response)
            });
        };
        let allowed = origin
            .to_str()
            .ok()
            .is_some_and(|o| policy.origin_allowed(&o.to_ascii_lowercase()));
        let preflight = request.method() == Method::OPTIONS
            && request
                .headers()
                .contains_key(ACCESS_CONTROL_REQUEST_METHOD);

        if preflight {
            let response = answer_preflight(&policy, &origin, allowed, request.headers());
            return Box::pin(async move { Ok(response) });
        }
        let future = self.inner.call(request);
        Box::pin(async move {
            let mut response = future.await?;
            if allowed {
                policy.decorate(&origin, response.headers_mut());
            } else if !policy.any {
                response
                    .headers_mut()
                    .append(VARY, HeaderValue::from_static("Origin"));
            }
            Ok(response)
        })
    }
}

fn answer_preflight(
    policy: &Policy,
    origin: &HeaderValue,
    allowed: bool,
    headers: &http::HeaderMap,
) -> http::Response<HttpBody> {
    let denied = || {
        let mut response = crate::edge::reject(
            AppError::forbidden("This cross-origin request is not allowed."),
            headers,
        );
        response
            .headers_mut()
            .append(VARY, HeaderValue::from_static("Origin"));
        response
    };
    if !allowed {
        return denied();
    }
    let method_ok = headers
        .get(ACCESS_CONTROL_REQUEST_METHOD)
        .and_then(|v| v.to_str().ok())
        .and_then(|m| Method::from_bytes(m.trim().as_bytes()).ok())
        .is_some_and(|m| policy.methods.contains(&m));
    let requested: Option<Vec<String>> = headers
        .get_all(ACCESS_CONTROL_REQUEST_HEADERS)
        .iter()
        .map(|v| v.to_str().ok())
        .collect::<Option<Vec<_>>>()
        .map(|all| {
            all.iter()
                .flat_map(|v| v.split(','))
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect()
        });
    let headers_ok = requested
        .as_ref()
        .is_some_and(|r| r.iter().all(|h| policy.headers.contains(h)));
    if !method_ok || !headers_ok {
        return denied();
    }
    let mut response = http::Response::new(HttpBody::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    let out = response.headers_mut();
    policy.decorate(origin, out);
    out.insert(ACCESS_CONTROL_ALLOW_METHODS, policy.methods_header.clone());
    if let Some(requested) = requested.filter(|r| !r.is_empty()) {
        if let Ok(value) = HeaderValue::from_str(&requested.join(", ")) {
            out.insert(ACCESS_CONTROL_ALLOW_HEADERS, value);
        }
    }
    out.insert(ACCESS_CONTROL_MAX_AGE, policy.max_age.clone());
    out.append(
        VARY,
        HeaderValue::from_static("Access-Control-Request-Method"),
    );
    out.append(
        VARY,
        HeaderValue::from_static("Access-Control-Request-Headers"),
    );
    response
}
