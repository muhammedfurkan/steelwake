//! OTLP/HTTP (JSON) metrics push, feature `otlp`.
//!
//! A deliberately small exporter: it periodically serialises a snapshot of the registry (cumulative temporality, so a
//! lost export loses nothing) and POSTs it to `<endpoint>/v1/metrics`. Properties that matter:
//!
//! * it can never slow or fail a request: it runs on its own task and every attempt is bounded by `timeout_ms`;
//! * failure backs off (interval × 2ⁿ, capped at 5 minutes, ±10 % jitter) and is *counted*
//!   (`steelwake_otlp_exports_total{outcome}`, [`Telemetry::otlp_stats`]) and logged without the endpoint or credentials;
//! * there is no queue: only the latest snapshot is ever sent, so a dead collector costs no memory;
//! * `https://` verifies the collector certificate and host name (rustls with `ring`; the configured CA file, else the
//!   operating system's trust store); there is no switch to disable verification;
//! * shutdown makes one final bounded attempt.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http_body_util::Full;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::pki_types::pem::PemObject;
use serde::Deserialize;
use serde_json::{Value, json};
use steelwake_core::{App, Result, Secret};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::Telemetry;
use crate::metrics::Snapshot;

fn default_interval_ms() -> u64 {
    15_000
}
fn default_timeout_ms() -> u64 {
    3_000
}

const MAX_BACKOFF: Duration = Duration::from_secs(300);

/// OTLP export settings.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OtlpConfig {
    /// `http://host:4318` or `https://host:4318` (the path `/v1/metrics` is appended). Redacted in `Debug`.
    pub endpoint: Secret<String>,
    /// Time between exports (100 ms – 1 h).
    #[serde(default = "default_interval_ms")]
    pub interval_ms: u64,
    /// Bound for one export attempt, connection included (10 ms – 60 s).
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// Sent as `Authorization: Bearer …`. Redacted in `Debug`. Only allowed with an `https://` endpoint, or `http://` to
    /// a loopback host: a token over plain HTTP to another machine is rejected by validation.
    #[serde(default)]
    pub bearer_token: Option<Secret<String>>,
    /// PEM CA bundle that signs the collector's certificate (`https://` only); default: the system trust store.
    #[serde(default)]
    pub ca_file: Option<String>,
}

impl OtlpConfig {
    /// An endpoint with default timing.
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: Secret::new(endpoint.into()),
            interval_ms: default_interval_ms(),
            timeout_ms: default_timeout_ms(),
            bearer_token: None,
            ca_file: None,
        }
    }

    /// Whether credentials may travel to the endpoint: `https://`, or `http://` to a loopback host (`localhost`,
    /// `127.0.0.0/8`, `::1`) where nothing crosses a network. An endpoint that does not parse says no (validation
    /// reports it separately).
    fn endpoint_is_private_channel(&self) -> bool {
        let Ok(uri) = self.endpoint.expose().parse::<http::Uri>() else {
            return false;
        };
        match uri.scheme_str() {
            Some("https") => true,
            Some("http") => uri.host().is_some_and(is_loopback_host),
            _ => false,
        }
    }

    pub(crate) fn validate(&self, bad: &mut impl FnMut(&str, &'static str)) {
        match self.endpoint.expose().parse::<http::Uri>() {
            Ok(uri)
                if matches!(uri.scheme_str(), Some("http" | "https"))
                    && uri.host().is_some()
                    && uri.query().is_none()
                    && !uri.authority().is_some_and(|a| a.as_str().contains('@')) => {}
            _ => bad(
                "otlp.endpoint",
                "must be an http:// or https:// URL with a host, without credentials or a query",
            ),
        }
        if !(100..=3_600_000).contains(&self.interval_ms) {
            bad("otlp.interval_ms", "must be between 100 ms and 1 hour");
        }
        if !(10..=60_000).contains(&self.timeout_ms) {
            bad("otlp.timeout_ms", "must be between 10 ms and 60 s");
        }
        if self.bearer_token.as_ref().is_some_and(|t| {
            t.expose().is_empty() || t.expose().bytes().any(|b| !b.is_ascii_graphic())
        }) {
            bad("otlp.bearer_token", "must be a non-empty printable token");
        }
        if self.bearer_token.is_some() && !self.endpoint_is_private_channel() {
            bad(
                "otlp.bearer_token",
                "would be sent in cleartext: use an https:// endpoint (plain http:// is only allowed to a loopback host)",
            );
        }
        if self.ca_file.as_deref().is_some_and(str::is_empty) {
            bad("otlp.ca_file", "must not be empty");
        }
        if self.ca_file.is_some() && !self.endpoint.expose().starts_with("https://") {
            bad("otlp.ca_file", "is only used with an https:// endpoint");
        }
    }
}

/// `localhost` or a loopback IP literal (`uri.host()` keeps the brackets of an IPv6 literal).
fn is_loopback_host(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Export counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OtlpStats {
    /// Exports the collector accepted (2xx).
    pub succeeded: u64,
    /// Exports that failed (connection, TLS, timeout or a non-2xx answer).
    pub failed: u64,
    /// Failures in a row right now (0 after a success).
    pub consecutive_failures: u64,
}

#[derive(Debug, Default)]
pub(crate) struct ExportState {
    succeeded: AtomicU64,
    failed: AtomicU64,
    consecutive: AtomicU64,
}

impl Telemetry {
    /// Export counters; `None` when OTLP is not configured.
    pub fn otlp_stats(&self) -> Option<OtlpStats> {
        self.inner.config.otlp.as_ref()?;
        let s = &self.inner.export;
        Some(OtlpStats {
            succeeded: s.succeeded.load(Ordering::Relaxed),
            failed: s.failed.load(Ordering::Relaxed),
            consecutive_failures: s.consecutive.load(Ordering::Relaxed),
        })
    }
}

struct Target {
    tls: bool,
    host: String,
    port: u16,
    path: String,
    authority: String,
}

fn target(config: &OtlpConfig) -> Option<Target> {
    let uri: http::Uri = config.endpoint.expose().parse().ok()?;
    let tls = uri.scheme_str()? == "https";
    let host = uri
        .host()?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let base = uri.path().trim_end_matches('/');
    Some(Target {
        tls,
        host,
        port,
        path: format!("{base}/v1/metrics"),
        authority: uri.authority()?.to_string(),
    })
}

fn nanos(time: SystemTime) -> u64 {
    u64::try_from(time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())).unwrap_or(u64::MAX)
}

fn attributes(labels: &[(String, String)]) -> Value {
    Value::Array(
        labels
            .iter()
            .map(|(k, v)| json!({"key": k, "value": {"stringValue": v}}))
            .collect(),
    )
}

/// The OTLP/HTTP JSON body for `snapshot` (proto3 JSON mapping: 64-bit integers are strings).
pub(crate) fn payload(
    service: &str,
    snapshot: &Snapshot,
    started: SystemTime,
    now: SystemTime,
) -> Value {
    use std::collections::BTreeMap;
    let (start, time) = (nanos(started).to_string(), nanos(now).to_string());
    let mut sums: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (name, labels, value) in &snapshot.counters {
        sums.entry(name).or_default().push(json!({
            "attributes": attributes(labels), "startTimeUnixNano": start, "timeUnixNano": time,
            "asInt": value.to_string(),
        }));
    }
    let mut gauges: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (name, labels, value) in &snapshot.gauges {
        gauges.entry(name).or_default().push(json!({
            "attributes": attributes(labels), "timeUnixNano": time, "asDouble": value,
        }));
    }
    let mut histograms: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
    for (name, labels, h) in &snapshot.histograms {
        // Stored counts are cumulative (Prometheus style); OTLP wants per-bucket counts plus the overflow bucket.
        let mut per_bucket = Vec::with_capacity(h.buckets.len() + 1);
        let mut previous = 0;
        for cumulative in &h.buckets {
            per_bucket.push((cumulative - previous).to_string());
            previous = *cumulative;
        }
        per_bucket.push((h.count - previous).to_string());
        histograms.entry(name).or_default().push(json!({
            "attributes": attributes(labels), "startTimeUnixNano": start, "timeUnixNano": time,
            "count": h.count.to_string(), "sum": h.sum,
            "bucketCounts": per_bucket, "explicitBounds": snapshot.bounds,
        }));
    }
    let mut metrics = Vec::new();
    for (name, points) in sums {
        metrics.push(json!({"name": name, "sum": {"aggregationTemporality": 2, "isMonotonic": true, "dataPoints": points}}));
    }
    for (name, points) in gauges {
        metrics.push(json!({"name": name, "gauge": {"dataPoints": points}}));
    }
    for (name, points) in histograms {
        metrics.push(
            json!({"name": name, "histogram": {"aggregationTemporality": 2, "dataPoints": points}}),
        );
    }
    json!({"resourceMetrics": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": service}}]},
        "scopeMetrics": [{"scope": {"name": "steelwake-telemetry"}, "metrics": metrics}],
    }]})
}

#[derive(Debug)]
enum Failure {
    Connect,
    Tls,
    Timeout,
    Protocol,
    Status(u16),
}

impl Failure {
    fn label(&self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::Timeout => "timeout",
            Self::Protocol => "protocol",
            Self::Status(_) => "status",
        }
    }
}

fn tls_connector(ca_file: Option<&str>) -> std::result::Result<tokio_rustls::TlsConnector, ()> {
    let mut roots = rustls::RootCertStore::empty();
    if let Some(path) = ca_file {
        let pem = std::fs::read(path).map_err(|_| ())?;
        for cert in rustls::pki_types::CertificateDer::pem_slice_iter(&pem) {
            roots.add(cert.map_err(|_| ())?).map_err(|_| ())?;
        }
    } else {
        for cert in rustls_native_certs::load_native_certs().certs {
            let _ = roots.add(cert);
        }
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| ())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

async fn post(
    config: &OtlpConfig,
    target: &Target,
    body: Vec<u8>,
) -> std::result::Result<(), Failure> {
    let tcp = TcpStream::connect((target.host.as_str(), target.port))
        .await
        .map_err(|_| Failure::Connect)?;
    let _ = tcp.set_nodelay(true);
    let request = {
        let mut builder = http::Request::post(target.path.as_str())
            .header("host", target.authority.as_str())
            .header("content-type", "application/json")
            .header("connection", "close")
            .header("user-agent", "steelwake-telemetry");
        if let Some(token) = &config.bearer_token {
            builder = builder.header("authorization", format!("Bearer {}", token.expose()));
        }
        builder
            .body(Full::new(Bytes::from(body)))
            .map_err(|_| Failure::Protocol)?
    };
    let status = if target.tls {
        let connector = tls_connector(config.ca_file.as_deref()).map_err(|()| Failure::Tls)?;
        let name = ServerName::try_from(target.host.clone()).map_err(|_| Failure::Tls)?;
        let stream = connector
            .connect(name, tcp)
            .await
            .map_err(|_| Failure::Tls)?;
        send(TokioIo::new(stream), request).await?
    } else {
        send(TokioIo::new(tcp), request).await?
    };
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(Failure::Status(status))
    }
}

async fn send<IO>(io: IO, request: http::Request<Full<Bytes>>) -> std::result::Result<u16, Failure>
where
    IO: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(io)
        .await
        .map_err(|_| Failure::Protocol)?;
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    let outcome = sender
        .send_request(request)
        .await
        .map(|r| r.status().as_u16());
    driver.abort();
    outcome.map_err(|_| Failure::Protocol)
}

/// One export attempt, bounded by `timeout_ms`; updates counters and the `steelwake_otlp_exports_total` metric.
async fn export_once(telemetry: &Telemetry, target: &Target, started: SystemTime) -> bool {
    let inner = &telemetry.inner;
    let Some(config) = inner.config.otlp.as_ref() else {
        return false;
    };
    let snapshot = inner.metrics.snapshot();
    let body = payload(
        &inner.config.service_name,
        &snapshot,
        started,
        SystemTime::now(),
    );
    let Ok(body) = serde_json::to_vec(&body) else {
        return false;
    };
    let attempt = tokio::time::timeout(
        Duration::from_millis(config.timeout_ms),
        post(config, target, body),
    );
    let outcome = attempt.await.unwrap_or(Err(Failure::Timeout));
    let stats = &inner.export;
    match outcome {
        Ok(()) => {
            stats.succeeded.fetch_add(1, Ordering::Relaxed);
            stats.consecutive.store(0, Ordering::Relaxed);
            inner
                .metrics
                .incr("steelwake_otlp_exports_total", &[("outcome", "ok")], 1);
            true
        }
        Err(failure) => {
            stats.failed.fetch_add(1, Ordering::Relaxed);
            let n = stats.consecutive.fetch_add(1, Ordering::Relaxed) + 1;
            inner.metrics.incr(
                "steelwake_otlp_exports_total",
                &[("outcome", failure.label())],
                1,
            );
            if n == 1 || n % 10 == 0 {
                // Never the endpoint, headers or response body: only the kind of failure.
                let status = match failure {
                    Failure::Status(s) => Some(s),
                    _ => None,
                };
                tracing::warn!(kind = failure.label(), consecutive = n, status = ?status, "OTLP export failed");
            }
            false
        }
    }
}

fn backoff(interval: Duration, consecutive: u64) -> Duration {
    let factor = 1u32 << consecutive.min(10);
    let delay = interval
        .saturating_mul(factor)
        .min(MAX_BACKOFF.max(interval));
    // ±10 % jitter from the clock's sub-second noise: enough to de-synchronise a fleet, no RNG dependency needed.
    let noise = u64::from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos()),
    ) % 200;
    delay.mul_f64(0.9 + noise as f64 / 1000.0)
}

pub(crate) struct OtlpTask {
    stop: CancellationToken,
    handle: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl OtlpTask {
    async fn finish(&self) {
        self.stop.cancel();
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }
}

pub(crate) fn install(telemetry: &Telemetry, app: &mut App) -> Result<()> {
    let Some(config) = telemetry.inner.config.otlp.as_ref() else {
        return Ok(());
    };
    if target(config).is_none() {
        return Ok(()); // validated earlier; unreachable in practice
    }
    app.provide_with(|telemetry: Arc<Telemetry>| async move {
        let stop = CancellationToken::new();
        let handle = tokio::spawn(run(telemetry, stop.clone()));
        Ok(OtlpTask {
            stop,
            handle: std::sync::Mutex::new(Some(handle)),
        })
    })?;
    app.on_shutdown::<OtlpTask, _, _>(|task: Arc<OtlpTask>| async move { task.finish().await });
    Ok(())
}

async fn run(telemetry: Arc<Telemetry>, stop: CancellationToken) {
    let Some(config) = telemetry.inner.config.otlp.as_ref() else {
        return;
    };
    let Some(target) = target(config) else { return };
    let interval = Duration::from_millis(config.interval_ms);
    let started = SystemTime::now();
    let mut delay = interval;
    loop {
        tokio::select! {
            () = stop.cancelled() => break,
            () = tokio::time::sleep(delay) => {}
        }
        let ok = export_once(&telemetry, &target, started).await;
        let failures = telemetry.inner.export.consecutive.load(Ordering::Relaxed);
        delay = if ok {
            interval
        } else {
            backoff(interval, failures)
        };
    }
    // One last bounded attempt so the final counts are not lost on a clean shutdown.
    export_once(&telemetry, &target, started).await;
}
