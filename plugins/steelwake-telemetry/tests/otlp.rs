//! OTLP/HTTP export against fake collectors on loopback: payload shape, credentials, failure modes (error status,
//! hang, refused connection, untrusted TLS certificate), backoff, recovery and a bounded shutdown.

#![allow(missing_docs)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::field_reassign_with_default,
    clippy::type_complexity
)]

use std::io::Write;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use steelwake_core::{App, Context, Secret};
use steelwake_telemetry::{OtlpConfig, Telemetry, TelemetryConfig};
use steelwake_testing::TestClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tracing_subscriber::fmt::MakeWriter;

const CANARY: &str = "CANARY-77c0ffee12";
const TOKEN: &str = "collector-token-0123456789";
const OK: u8 = 0;
const ERROR_500: u8 = 1;
const HANG: u8 = 2;

/// One request as the collector saw it.
#[derive(Debug, Clone)]
struct Received {
    head: String,
    body: serde_json::Value,
}

struct Collector {
    addr: SocketAddr,
    mode: Arc<AtomicU8>,
    seen: Arc<Mutex<Vec<Received>>>,
    attempts: Arc<AtomicUsize>,
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../../test-fixtures/tls/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

async fn read_request<S: AsyncReadExt + Unpin>(stream: &mut S) -> Option<Received> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let (head_end, length) = loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length: ")?
                        .trim()
                        .parse::<usize>()
                        .ok()
                })
                .unwrap_or(0);
            break (pos + 4, length);
        }
    };
    while buf.len() < head_end + length {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let body = serde_json::from_slice(&buf[head_end..head_end + length])
        .unwrap_or(serde_json::Value::Null);
    Some(Received { head, body })
}

async fn serve<S: AsyncReadExt + AsyncWriteExt + Unpin>(
    mut stream: S,
    mode: &AtomicU8,
    seen: &Mutex<Vec<Received>>,
    attempts: &AtomicUsize,
) {
    let Some(request) = read_request(&mut stream).await else {
        return;
    };
    attempts.fetch_add(1, Ordering::SeqCst);
    match mode.load(Ordering::SeqCst) {
        HANG => {
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        ERROR_500 => {
            let _ = stream.write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
        }
        _ => {
            seen.lock().unwrap().push(request);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}").await;
        }
    }
    let _ = stream.shutdown().await;
}

impl Collector {
    async fn http() -> Self {
        Self::start(None).await
    }

    /// A TLS collector presenting `cert`/`key` from the test fixtures.
    async fn https(cert: &str, key: &str) -> Self {
        let certs = CertificateDer::pem_slice_iter(&fixture(cert))
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let key = PrivateKeyDer::from_pem_slice(&fixture(key)).unwrap();
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        Self::start(Some(tokio_rustls::TlsAcceptor::from(Arc::new(config)))).await
    }

    async fn start(tls: Option<tokio_rustls::TlsAcceptor>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (mode, seen, attempts) = (
            Arc::new(AtomicU8::new(OK)),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicUsize::new(0)),
        );
        let (m, s, a) = (Arc::clone(&mode), Arc::clone(&seen), Arc::clone(&attempts));
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (m, s, a, tls) = (Arc::clone(&m), Arc::clone(&s), Arc::clone(&a), tls.clone());
                tokio::spawn(async move {
                    match tls {
                        None => serve(stream, &m, &s, &a).await,
                        Some(acceptor) => {
                            if let Ok(stream) = acceptor.accept(stream).await {
                                serve(stream, &m, &s, &a).await;
                            }
                        }
                    }
                });
            }
        });
        Self {
            addr,
            mode,
            seen,
            attempts,
        }
    }

    fn set(&self, mode: u8) {
        self.mode.store(mode, Ordering::SeqCst);
    }
    fn received(&self) -> Vec<Received> {
        self.seen.lock().unwrap().clone()
    }
    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::SeqCst)
    }
}

async fn eventually(what: &str, deadline: Duration, mut check: impl FnMut() -> bool) {
    let started = Instant::now();
    while !check() {
        assert!(
            started.elapsed() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn otlp(endpoint: String, tweak: impl FnOnce(&mut OtlpConfig)) -> Telemetry {
    let mut otlp = OtlpConfig::new(endpoint);
    otlp.interval_ms = 100;
    otlp.timeout_ms = 300;
    otlp.bearer_token = Some(Secret::new(TOKEN.into()));
    tweak(&mut otlp);
    let mut config = TelemetryConfig::default();
    config.service_name = "orders-api".into();
    config.otlp = Some(otlp);
    Telemetry::new(config).unwrap()
}

async fn running(telemetry: &Telemetry) -> steelwake_core::RunningApp {
    let mut app = App::new();
    telemetry.install(&mut app).unwrap();
    app.get("/users/{id}", |ctx: Context| async move {
        let id: String = ctx.param("id")?;
        Ok::<_, steelwake_core::AppError>(format!("user {}", id.len()))
    })
    .unwrap();
    app.build().await.unwrap()
}

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}

/// One process-wide capture: a thread-local subscriber races with `tracing`'s callsite-interest cache when other tests
/// run concurrently, so the log assertions use a global one shared by every test in this binary.
fn global_capture() -> Capture {
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let capture = Capture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(capture.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("no other global subscriber in this test binary");
            capture
        })
        .clone()
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "a single scenario that shares one expensive fixture across its steps; splitting it would repeat the setup"
)]
async fn metrics_are_pushed_as_otlp_json_with_the_configured_credentials() {
    let collector = Collector::http().await;
    let telemetry = otlp(format!("http://{}", collector.addr), |_| {});
    let running = running(&telemetry).await;
    let client = TestClient::new(&running);
    for id in ["a", "bb", "ccc"] {
        client
            .get(&format!("/users/{id}?secret={CANARY}"))
            .header("authorization", &format!("Bearer {CANARY}"))
            .send()
            .await
            .unwrap();
    }
    eventually(
        "an export that includes the three requests",
        Duration::from_secs(5),
        || {
            collector
                .received()
                .iter()
                .any(|r| r.body.to_string().contains("\"asInt\":\"3\""))
        },
    )
    .await;

    let last = collector
        .received()
        .into_iter()
        .rev()
        .find(|r| r.body.to_string().contains("\"asInt\":\"3\""))
        .unwrap();
    let head = last.head.to_ascii_lowercase();
    assert!(head.starts_with("post /v1/metrics http/1.1"), "{head}");
    assert!(head.contains("content-type: application/json"), "{head}");
    assert!(
        head.contains(&format!("authorization: bearer {TOKEN}")),
        "{head}"
    );

    let resource = &last.body["resourceMetrics"][0];
    assert_eq!(
        resource["resource"]["attributes"][0],
        serde_json::json!({"key": "service.name", "value": {"stringValue": "orders-api"}})
    );
    let metrics = resource["scopeMetrics"][0]["metrics"].as_array().unwrap();
    let find = |name: &str| {
        metrics
            .iter()
            .find(|m| m["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing: {metrics:?}"))
    };

    let requests = &find("steelwake_http_requests_total")["sum"];
    assert_eq!(requests["isMonotonic"], true);
    assert_eq!(requests["aggregationTemporality"], 2);
    let point = &requests["dataPoints"][0];
    assert_eq!(point["asInt"], "3");
    let attrs: std::collections::BTreeMap<String, String> = point["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["key"].as_str().unwrap().to_owned(),
                a["value"]["stringValue"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        attrs,
        [
            ("method", "GET"),
            ("route", "/users/{id}"),
            ("status", "200")
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    );

    let histogram = &find("steelwake_http_request_duration_seconds")["histogram"]["dataPoints"][0];
    assert_eq!(histogram["count"], "3");
    let bounds = histogram["explicitBounds"].as_array().unwrap().len();
    let buckets: Vec<u64> = histogram["bucketCounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().parse().unwrap())
        .collect();
    assert_eq!(
        buckets.len(),
        bounds + 1,
        "per-bucket counts plus the overflow bucket"
    );
    assert_eq!(
        buckets.iter().sum::<u64>(),
        3,
        "per-bucket counts add up to the observation count"
    );
    assert!(
        find("steelwake_build_info")["gauge"]["dataPoints"]
            .as_array()
            .is_some()
    );

    let everything: String = collector
        .received()
        .iter()
        .map(|r| format!("{} {}", r.head.replace(TOKEN, "<token>"), r.body))
        .collect();
    assert!(
        !everything.contains(CANARY),
        "request secrets never reach the collector"
    );
    assert!(
        !everything.contains("/users/a") && !everything.contains("/users/bb"),
        "raw paths never reach the collector"
    );
    assert!(telemetry.otlp_stats().unwrap().succeeded >= 1);
    running.close().await;
}

#[tokio::test]
async fn a_failing_collector_is_counted_backed_off_and_never_touches_requests() {
    let capture = global_capture();
    let collector = Collector::http().await;
    collector.set(ERROR_500);
    let telemetry = otlp(format!("http://{}", collector.addr), |o| {
        o.interval_ms = 100;
    });
    let running = running(&telemetry).await;
    let client = TestClient::new(&running);

    eventually("three failed exports", Duration::from_secs(10), || {
        telemetry.otlp_stats().unwrap().failed >= 3
    })
    .await;
    let stats = telemetry.otlp_stats().unwrap();
    assert_eq!(stats.succeeded, 0);
    assert!(stats.consecutive_failures >= 3);
    assert!(
        telemetry
            .metrics()
            .counter("steelwake_otlp_exports_total", &[("outcome", "status")])
            .unwrap_or(0)
            >= 3
    );

    // Requests are served at full speed while the exporter fails.
    let started = Instant::now();
    for _ in 0..50 {
        assert_eq!(
            client
                .get("/users/1")
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            200
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );

    // Backoff: with a 100 ms interval a non-backing-off exporter would have made ~100 attempts in 10 s; here the
    // delays double (200, 400, 800 ms …), so the attempts over a fixed window are far fewer.
    let before = collector.attempts();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let during = collector.attempts() - before;
    assert!(during <= 4, "attempts in 1.5 s while failing: {during}");

    // The collector recovers: exports succeed again and the failure streak resets.
    collector.set(OK);
    eventually("recovery", Duration::from_secs(15), || {
        telemetry.otlp_stats().unwrap().succeeded >= 1
    })
    .await;
    assert_eq!(telemetry.otlp_stats().unwrap().consecutive_failures, 0);

    let logs = String::from_utf8_lossy(&capture.0.lock().unwrap()).into_owned();
    assert!(logs.contains("OTLP export failed"), "{logs}");
    assert!(
        !logs.contains(&collector.addr.port().to_string()) && !logs.contains(TOKEN),
        "the endpoint and token must not be logged: {logs}"
    );
    running.close().await;
}

#[tokio::test]
async fn a_hanging_collector_times_out_and_shutdown_stays_bounded() {
    let collector = Collector::http().await;
    collector.set(HANG);
    let telemetry = otlp(format!("http://{}", collector.addr), |o| {
        o.interval_ms = 100;
        o.timeout_ms = 200;
    });
    let running = running(&telemetry).await;
    eventually("a timed-out export", Duration::from_secs(10), || {
        telemetry
            .metrics()
            .counter("steelwake_otlp_exports_total", &[("outcome", "timeout")])
            .unwrap_or(0)
            >= 1
    })
    .await;
    let started = Instant::now();
    running.close().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the final flush is bounded by the timeout: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_refused_connection_is_a_counted_failure() {
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };
    let telemetry = otlp(format!("http://{closed}"), |_| {});
    let running = running(&telemetry).await;
    eventually("a connect failure", Duration::from_secs(10), || {
        telemetry
            .metrics()
            .counter("steelwake_otlp_exports_total", &[("outcome", "connect")])
            .unwrap_or(0)
            >= 1
    })
    .await;
    assert_eq!(telemetry.otlp_stats().unwrap().succeeded, 0);
    running.close().await;
}

#[tokio::test]
async fn https_verifies_the_collector_certificate() {
    // Trusted CA, valid certificate for 127.0.0.1: delivered.
    let good = Collector::https("server.pem", "server.key").await;
    let ca = format!(
        "{}/../../test-fixtures/tls/ca.pem",
        env!("CARGO_MANIFEST_DIR")
    );
    let telemetry = otlp(format!("https://{}", good.addr), |o| {
        o.ca_file = Some(ca.clone());
    });
    let running_ok = running(&telemetry).await;
    eventually("an https export", Duration::from_secs(10), || {
        !good.received().is_empty()
    })
    .await;
    assert!(
        good.received()[0]
            .head
            .to_ascii_lowercase()
            .contains(&format!("authorization: bearer {TOKEN}"))
    );
    running_ok.close().await;

    // Each bad certificate is refused at the handshake and nothing is delivered.
    for (name, cert, key, root) in [
        (
            "untrusted CA",
            "untrusted-server.pem",
            "untrusted-server.key",
            ca.clone(),
        ),
        (
            "expired certificate",
            "expired-server.pem",
            "expired-server.key",
            ca.clone(),
        ),
        (
            "another host name",
            "wrong-host.pem",
            "wrong-host.key",
            ca.clone(),
        ),
        (
            "a CA that did not sign it",
            "server.pem",
            "server.key",
            format!(
                "{}/../../test-fixtures/tls/other-ca.pem",
                env!("CARGO_MANIFEST_DIR")
            ),
        ),
    ] {
        let bad = Collector::https(cert, key).await;
        let telemetry = otlp(format!("https://{}", bad.addr), |o| {
            o.ca_file = Some(root.clone());
        });
        let running_bad = running(&telemetry).await;
        eventually(
            &format!("a tls failure for {name}"),
            Duration::from_secs(10),
            || {
                telemetry
                    .metrics()
                    .counter("steelwake_otlp_exports_total", &[("outcome", "tls")])
                    .unwrap_or(0)
                    >= 1
            },
        )
        .await;
        assert!(
            bad.received().is_empty(),
            "{name}: nothing may be delivered over an unverified connection"
        );
        assert_eq!(telemetry.otlp_stats().unwrap().succeeded, 0, "{name}");
        running_bad.close().await;
    }
}

#[test]
fn otlp_settings_are_validated_without_echoing_them() {
    let ok = |endpoint: &str| {
        let mut config = TelemetryConfig::default();
        config.otlp = Some(OtlpConfig::new(endpoint));
        Telemetry::new(config)
    };
    assert!(ok("http://collector.internal:4318").is_ok());
    assert!(ok("https://collector.example.com").is_ok());
    for bad in [
        "ftp://collector",
        "collector:4318",
        "http://user:SECRETPW@collector:4318",
        "http://collector:4318/?token=SECRETPW",
        "http://",
    ] {
        let error = ok(bad).unwrap_err();
        assert!(
            error
                .issues()
                .iter()
                .any(|i| i.path == "telemetry.otlp.endpoint"),
            "{bad}: {:?}",
            error.issues()
        );
        assert!(!format!("{error:?}").contains("SECRETPW"), "{bad}");
    }
    let mut config = TelemetryConfig::default();
    let mut otlp = OtlpConfig::new("http://collector:4318");
    otlp.interval_ms = 5;
    otlp.timeout_ms = 1;
    otlp.ca_file = Some("ca.pem".into());
    config.otlp = Some(otlp);
    let paths: Vec<String> = Telemetry::new(config)
        .unwrap_err()
        .issues()
        .iter()
        .map(|i| i.path.clone())
        .collect();
    for expected in [
        "telemetry.otlp.interval_ms",
        "telemetry.otlp.timeout_ms",
        "telemetry.otlp.ca_file",
    ] {
        assert!(
            paths.iter().any(|p| p == expected),
            "{expected} in {paths:?}"
        );
    }
    let debug = format!(
        "{:?}",
        OtlpConfig {
            bearer_token: Some(Secret::new("SECRETPW-token".into())),
            ..OtlpConfig::new("http://h:1/SECRETPATH")
        }
    );
    assert!(
        !debug.contains("SECRETPW") && !debug.contains("SECRETPATH"),
        "{debug}"
    );
}

#[test]
fn a_bearer_token_is_never_sent_over_plain_http_to_another_host() {
    let with_token = |endpoint: &str| {
        let mut otlp = OtlpConfig::new(endpoint);
        otlp.bearer_token = Some(Secret::new("SECRETPW-token".into()));
        let config = TelemetryConfig {
            otlp: Some(otlp),
            ..TelemetryConfig::default()
        };
        Telemetry::new(config)
    };
    for refused in [
        "http://collector.internal:4318",
        "http://10.0.0.5:4318",
        "http://localhost.example.com:4318",
        "http://[2001:db8::1]:4318",
    ] {
        let error = with_token(refused).unwrap_err();
        assert!(
            error
                .issues()
                .iter()
                .any(|i| i.path == "telemetry.otlp.bearer_token"),
            "{refused}: {:?}",
            error.issues()
        );
        let text = format!("{error:?}");
        assert!(
            !text.contains("SECRETPW") && !text.contains("collector.internal"),
            "{refused}"
        );
    }
    for allowed in [
        "https://collector.example.com",
        "http://localhost:4318",
        "http://127.0.0.1:4318",
        "http://127.0.0.2:4318",
        "http://[::1]:4318",
    ] {
        assert!(with_token(allowed).is_ok(), "{allowed}");
    }
}
