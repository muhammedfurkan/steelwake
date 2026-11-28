//! Observability for Steelwake.
//!
//! * **Request spans.** `steelwake-core` opens one `http.request` span per request (fields `request_id`, `method`, `route`
//!   template, `status`); everything a handler logs inside it carries the same ID that the client receives in
//!   `x-request-id`. This crate does not log URLs, query strings, headers or bodies.
//! * **Metrics with bounded cardinality.** [`Telemetry::install`] records `steelwake_http_requests_total{method,route,status}`,
//!   `steelwake_http_request_duration_seconds{method,route}` and `steelwake_http_response_bytes_total{route}` from the
//!   once-per-request response observation. `route` is the **route template** (`/users/{id}`), `unmatched` for 404/405,
//!   `method` a closed set. The [`Metrics`] registry additionally enforces a hard cap on the number of series.
//! * **Liveness vs readiness.** `GET /livez` is `200` while the process serves requests (it checks nothing else).
//!   `GET /readyz` is `200` only if the application is marked ready, the server is not shutting down and every registered
//!   check passes; otherwise `503`. Check results are cached for `readiness_cache_ms` (default 1 s) and concurrent
//!   requests share one evaluation, so the endpoint cannot be used to hammer the dependencies. The body names checks and says `ok`/`failed`/`timeout`, never why.
//! * **`GET /metrics`** in Prometheus text format, optionally behind a bearer token. Without `metrics_token` it is open
//!   to whoever can reach the port, and it discloses the route templates, status codes, readiness check names and
//!   build info: set `metrics_token` or serve the endpoints on a private listener / behind the proxy. The series cap
//!   (`max_series`) is shared with the application's own metrics registered through [`Telemetry::metrics`].
//! * **Optional OTLP** (feature `otlp`): the same metrics pushed as OTLP/HTTP JSON; export failures never affect requests.

mod metrics;
#[cfg(feature = "otlp")]
mod otlp;
mod ready;

pub use metrics::{DEFAULT_BUCKETS, MAX_LABEL_VALUE_BYTES, Metrics};
#[cfg(feature = "otlp")]
pub use otlp::{OtlpConfig, OtlpStats};
pub use ready::CheckStatus;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use http::StatusCode;
use http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use serde::Deserialize;
use steelwake_core::{
    App, AppError, Context, FieldIssue, Module, Outcome, Response, Result, Secret, Shutdown, codes,
};

fn default_service_name() -> String {
    "steelwake-app".to_owned()
}
fn default_max_series() -> usize {
    2_000
}
fn default_buckets() -> Vec<f64> {
    DEFAULT_BUCKETS.to_vec()
}
fn default_check_timeout_ms() -> u64 {
    1_000
}
fn default_readiness_cache_ms() -> u64 {
    1_000
}
fn yes() -> bool {
    true
}

/// Telemetry settings.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TelemetryConfig {
    /// Reported as `service.name` (OTLP resource) and in `steelwake_build_info`. 1–64 of `[A-Za-z0-9_.-]`.
    #[serde(default = "default_service_name")]
    pub service_name: String,
    /// Hard cap on stored metric series (16 – 100 000). Beyond it new series are refused and counted.
    #[serde(default = "default_max_series")]
    pub max_series: usize,
    /// Request-duration histogram bounds in seconds: 1–32 strictly increasing positive finite values.
    #[serde(default = "default_buckets")]
    pub duration_buckets: Vec<f64>,
    /// Path prefix of the operational endpoints (empty, or `/ops`-style without a trailing slash).
    #[serde(default)]
    pub base_path: String,
    /// When set, `GET /metrics` requires the token in `X-Metrics-Token: <token>` or `Authorization: Bearer <token>` (at least
    /// 16 characters; use the first form when `steelwake-auth` is installed, which owns `Authorization`). Redacted in `Debug`.
    #[serde(default)]
    pub metrics_token: Option<Secret<String>>,
    /// Longest a single readiness check may take (10 ms – 60 s).
    #[serde(default = "default_check_timeout_ms")]
    pub readiness_check_timeout_ms: u64,
    /// How long `GET /readyz` reuses the last result of the readiness checks (0 – 60 s). Default 1 s. Concurrent requests
    /// always share one evaluation; this adds that a probe flood (or an anonymous scanner) cannot make the server run
    /// every check, each of which may query a database, more than once per interval. `0` = no reuse between evaluations.
    #[serde(default = "default_readiness_cache_ms")]
    pub readiness_cache_ms: u64,
    /// Whether the application starts out ready. Set `false` and call [`Telemetry::set_ready`] after warm-up.
    #[serde(default = "yes")]
    pub start_ready: bool,
    /// OTLP export; absent means no export.
    #[cfg(feature = "otlp")]
    #[serde(default)]
    pub otlp: Option<OtlpConfig>,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            service_name: default_service_name(),
            max_series: default_max_series(),
            duration_buckets: default_buckets(),
            base_path: String::new(),
            metrics_token: None,
            readiness_check_timeout_ms: default_check_timeout_ms(),
            readiness_cache_ms: default_readiness_cache_ms(),
            start_ready: true,
            #[cfg(feature = "otlp")]
            otlp: None,
        }
    }
}

impl TelemetryConfig {
    /// Checks every field.
    ///
    /// # Errors
    /// `SWK-E004`, one issue per bad field; values (the token, the OTLP endpoint) are never echoed.
    pub fn validate(&self) -> Result<()> {
        let mut issues = Vec::new();
        let mut bad = |path: &str, message: &'static str| {
            issues.push(FieldIssue::new(
                format!("telemetry.{path}"),
                "invalid",
                message,
            ));
        };
        let name = &self.service_name;
        if name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            bad(
                "service_name",
                "must be 1-64 characters of letters, digits, '_', '.' and '-'",
            );
        }
        if !(16..=100_000).contains(&self.max_series) {
            bad("max_series", "must be between 16 and 100000");
        }
        let buckets = &self.duration_buckets;
        if buckets.is_empty()
            || buckets.len() > 32
            || buckets.iter().any(|b| !b.is_finite() || *b <= 0.0)
            || buckets.windows(2).any(|w| w[0] >= w[1])
        {
            bad(
                "duration_buckets",
                "must be 1-32 strictly increasing positive finite numbers",
            );
        }
        let base = &self.base_path;
        if !base.is_empty()
            && (!base.starts_with('/')
                || base.ends_with('/')
                || base.contains("//")
                || base.bytes().any(|b| {
                    !(b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
                }))
        {
            bad(
                "base_path",
                "must be empty or start with '/', have no trailing '/' and use only letters, digits, '/', '_', '-', '.'",
            );
        }
        if self
            .metrics_token
            .as_ref()
            .is_some_and(|t| t.expose().len() < 16)
        {
            bad("metrics_token", "must be at least 16 characters");
        }
        if !(10..=60_000).contains(&self.readiness_check_timeout_ms) {
            bad(
                "readiness_check_timeout_ms",
                "must be between 10 and 60000 milliseconds",
            );
        }
        if self.readiness_cache_ms > 60_000 {
            bad(
                "readiness_cache_ms",
                "must be between 0 and 60000 milliseconds",
            );
        }
        #[cfg(feature = "otlp")]
        if let Some(otlp) = &self.otlp {
            otlp.validate(&mut bad);
        }
        if issues.is_empty() {
            return Ok(());
        }
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            "The telemetry configuration is invalid.",
        );
        for issue in issues {
            error = error.with_issue(issue);
        }
        Err(error)
    }
}

pub(crate) struct Inner {
    pub(crate) config: TelemetryConfig,
    pub(crate) metrics: Metrics,
    ready: AtomicBool,
    readiness: ready::Readiness,
    #[cfg(feature = "otlp")]
    pub(crate) export: otlp::ExportState,
}

/// The telemetry handle: metrics registry, readiness state and checks. Cheap to clone; register it as a provider with
/// [`Telemetry::install`] and fetch it in handlers with `ctx.service::<Telemetry>()`.
#[derive(Clone)]
pub struct Telemetry {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Telemetry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Telemetry")
            .field("service_name", &self.inner.config.service_name)
            .field("series", &self.inner.metrics.series_count())
            .finish_non_exhaustive()
    }
}

fn known_method(method: &http::Method) -> &'static str {
    match *method {
        http::Method::GET => "GET",
        http::Method::POST => "POST",
        http::Method::PUT => "PUT",
        http::Method::PATCH => "PATCH",
        http::Method::DELETE => "DELETE",
        http::Method::HEAD => "HEAD",
        http::Method::OPTIONS => "OPTIONS",
        _ => "OTHER",
    }
}

/// Constant-time byte comparison (the length is not secret here: it is validated to be public knowledge-free ≥ 16).
fn tokens_equal(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

impl Telemetry {
    /// Validates `config` and creates the handle.
    ///
    /// # Errors
    /// `SWK-E004`.
    pub fn new(config: TelemetryConfig) -> Result<Self> {
        config.validate()?;
        let metrics = Metrics::new(config.max_series, &config.duration_buckets);
        metrics.set(
            "steelwake_build_info",
            &[("service", &config.service_name)],
            1.0,
        );
        let ready = AtomicBool::new(config.start_ready);
        Ok(Self {
            inner: Arc::new(Inner {
                metrics,
                ready,
                readiness: ready::Readiness::default(),
                #[cfg(feature = "otlp")]
                export: otlp::ExportState::default(),
                config,
            }),
        })
    }

    /// The metrics registry, for application-level metrics (keep label values low-cardinality: never user input).
    pub fn metrics(&self) -> &Metrics {
        &self.inner.metrics
    }

    /// Marks the application ready or not ready (for example `false` while warming up or when a critical dependency is lost).
    pub fn set_ready(&self, ready: bool) {
        self.inner.ready.store(ready, Ordering::Relaxed);
    }

    /// Whether the application is marked ready (checks and shutdown are evaluated by `/readyz`).
    pub fn is_marked_ready(&self) -> bool {
        self.inner.ready.load(Ordering::Relaxed)
    }

    /// Registers a readiness check named `name` (`a-z`, `0-9`, `_`; at most 32 checks). The check runs on every
    /// evaluation, concurrently with the others, bounded by `readiness_check_timeout_ms`. `/readyz` reuses a result for
    /// `readiness_cache_ms` and shares one evaluation between concurrent requests, so a check is not run per request.
    ///
    /// ```
    /// # use steelwake_telemetry::{Telemetry, TelemetryConfig};
    /// # fn demo() -> steelwake_core::Result<()> {
    /// let telemetry = Telemetry::new(TelemetryConfig::default())?;
    /// telemetry.readiness_check("queue", || async { Ok::<(), std::convert::Infallible>(()) })?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    /// `SWK-E004` for a bad or duplicate name, or more than 32 checks.
    pub fn readiness_check<F, Fut, E>(&self, name: &str, check: F) -> Result<()>
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<(), E>> + Send + 'static,
        E: std::fmt::Display,
    {
        self.inner.readiness.add(name, check)
    }

    /// Runs the checks now, bypassing the `/readyz` result cache.
    pub async fn run_checks(&self) -> std::collections::BTreeMap<String, CheckStatus> {
        let timeout = Duration::from_millis(self.inner.config.readiness_check_timeout_ms);
        self.inner.readiness.run(timeout).await
    }

    /// Registers the handle as a provider, the HTTP metrics observer and the `/livez`, `/readyz`, `/metrics` routes.
    ///
    /// # Errors
    /// If a [`Telemetry`] is already registered or a route collides.
    pub fn install(&self, app: &mut App) -> Result<()> {
        self.install_with(app, |module| module)
    }

    /// Like [`Telemetry::install`], letting you adjust the module that holds the endpoints, for example to declare
    /// them public when `steelwake-auth`'s default-deny is active: `|m| m.on_request(steelwake_auth::public())`.
    ///
    /// # Errors
    /// As [`Telemetry::install`].
    pub fn install_with(
        &self,
        app: &mut App,
        customise: impl FnOnce(Module) -> Module,
    ) -> Result<()> {
        app.provide(self.clone())?;

        let metrics = Arc::clone(&self.inner);
        app.on_response(move |observation| {
            let inner = &metrics;
            let route = observation.route.as_deref().unwrap_or("unmatched");
            let method = known_method(&observation.method);
            let status = observation
                .status
                .map_or_else(|| "none".to_owned(), |s| s.as_u16().to_string());
            inner.metrics.incr(
                "steelwake_http_requests_total",
                &[("method", method), ("route", route), ("status", &status)],
                1,
            );
            inner.metrics.observe(
                "steelwake_http_request_duration_seconds",
                &[("method", method), ("route", route)],
                observation.duration.as_secs_f64(),
            );
            inner.metrics.incr(
                "steelwake_http_response_bytes_total",
                &[("route", route)],
                observation.bytes,
            );
            if observation.outcome == Outcome::Aborted {
                inner.metrics.incr(
                    "steelwake_http_responses_aborted_total",
                    &[("route", route)],
                    1,
                );
            }
        });

        let mut module = Module::new("telemetry");
        if !self.inner.config.base_path.is_empty() {
            module = module.prefix(&self.inner.config.base_path);
        }
        let this = self.clone();
        module = module.get("/livez", || async {
            no_store(Response::json(&serde_json::json!({ "status": "alive" }))?)
        });
        let ready_handle = self.clone();
        module = module.get("/readyz", move |ctx: Context| {
            let telemetry = ready_handle.clone();
            async move {
                let draining = Telemetry::is_draining(&ctx);
                drop(ctx);
                telemetry.readyz(draining).await
            }
        });
        module = module.get("/metrics", move |ctx: Context| {
            let telemetry = this.clone();
            async move { telemetry.scrape(&ctx) }
        });
        app.register(customise(module))?;

        #[cfg(feature = "otlp")]
        otlp::install(self, app)?;
        Ok(())
    }

    /// Whether the server is draining (graceful shutdown has begun). `false` for requests that do not come through the
    /// network server, such as in-process test clients.
    pub fn is_draining(ctx: &Context) -> bool {
        ctx.extensions()
            .get::<Shutdown>()
            .is_some_and(Shutdown::is_requested)
    }

    /// What `/readyz` reports: not ready while unmarked or `draining`, otherwise the result of every check.
    pub async fn evaluate(&self, draining: bool) -> ReadinessReport {
        let marked = self.is_marked_ready();
        let checks = if marked && !draining {
            let timeout = Duration::from_millis(self.inner.config.readiness_check_timeout_ms);
            let ttl = Duration::from_millis(self.inner.config.readiness_cache_ms);
            self.inner.readiness.run_cached(timeout, ttl).await
        } else {
            std::collections::BTreeMap::new()
        };
        for (name, status) in &checks {
            if *status != CheckStatus::Ok {
                self.inner.metrics.incr(
                    "steelwake_readiness_check_failures_total",
                    &[("check", name)],
                    1,
                );
            }
        }
        let failed = checks.values().any(|s| *s != CheckStatus::Ok);
        let reason = if draining {
            Some("draining")
        } else if !marked {
            Some("not_ready")
        } else if failed {
            Some("check_failed")
        } else {
            None
        };
        let ready = reason.is_none();
        self.inner
            .metrics
            .set("steelwake_ready", &[], if ready { 1.0 } else { 0.0 });
        ReadinessReport {
            ready,
            reason,
            checks,
        }
    }

    async fn readyz(&self, draining: bool) -> Result<Response> {
        let report = self.evaluate(draining).await;
        let response = no_store(Response::json(&report.to_json())?)?;
        Ok(if report.ready {
            response
        } else {
            response.with_status(StatusCode::SERVICE_UNAVAILABLE)
        })
    }

    fn scrape(&self, ctx: &Context) -> Result<Response> {
        if let Some(token) = &self.inner.config.metrics_token {
            // `X-Metrics-Token` exists because an authentication plugin (steelwake-auth) validates every `Authorization:
            // Bearer` value as a JWT before this handler runs and answers `401` to anything else, even on public routes.
            let headers = ctx.headers();
            let presented = headers
                .get("x-metrics-token")
                .and_then(|v| v.to_str().ok())
                .or_else(|| {
                    headers
                        .get(AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "))
                });
            if !presented.is_some_and(|p| tokens_equal(p.as_bytes(), token.expose().as_bytes())) {
                return Err(AppError::unauthorized("Bearer realm=\"metrics\""));
            }
        }
        let mut response = Response::text(self.inner.metrics.render_prometheus());
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        );
        no_store(response)
    }
}

/// The outcome of a readiness evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadinessReport {
    /// `true` means `200`, `false` means `503`.
    pub ready: bool,
    /// Why not: `draining`, `not_ready` (withheld by the application) or `check_failed`.
    pub reason: Option<&'static str>,
    /// One entry per registered check (empty when the checks were not consulted).
    pub checks: std::collections::BTreeMap<String, CheckStatus>,
}

impl ReadinessReport {
    /// The JSON body of `/readyz`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "status": if self.ready { "ready" } else { "not_ready" },
            "reason": self.reason,
            "checks": self.checks.iter().map(|(n, s)| (n.clone(), s.as_str())).collect::<std::collections::BTreeMap<_, _>>(),
        })
    }
}

fn no_store(response: Response) -> Result<Response> {
    Ok(response.with_header(CACHE_CONTROL, HeaderValue::from_static("no-store")))
}
