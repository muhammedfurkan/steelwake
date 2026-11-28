//! Observability through the real request pipeline: exact metric counts by route template, bounded cardinality,
//! request-span correlation, a secret canary, liveness vs readiness against a real Redis, and the metrics endpoint.

#![allow(missing_docs)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::field_reassign_with_default,
    clippy::type_complexity
)]

use std::collections::BTreeSet;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http::Method;
use steelwake_auth::{
    JwtAlgorithm, JwtConfig, JwtVerifier, KeySet, TokenSource, VerificationKey, public,
};
use steelwake_core::{App, AppError, Context, Response};
use steelwake_redis::testing::TestRedis;
use steelwake_redis::{FailurePolicy, Redis, RedisConfig};
use steelwake_telemetry::{CheckStatus, Telemetry, TelemetryConfig};
use steelwake_testing::{TestClient, TestServer};
use tracing_subscriber::fmt::MakeWriter;

const CANARY: &str = "CANARY-5e1f9c0a77";

fn telemetry(tweak: impl FnOnce(&mut TelemetryConfig)) -> Telemetry {
    let _ = capture();
    let mut config = TelemetryConfig::default();
    config.readiness_check_timeout_ms = 300;
    config.readiness_cache_ms = 0; // most tests flip a dependency and expect the very next probe to notice
    tweak(&mut config);
    Telemetry::new(config).unwrap()
}

fn app(telemetry: &Telemetry) -> App {
    let mut app = App::new();
    telemetry.install(&mut app).unwrap();
    app.get("/users/{id}", |ctx: Context| async move {
        let id: String = ctx.param("id")?;
        tracing::info!("handling user lookup");
        Ok::<_, AppError>(format!("user {}", id.len()))
    })
    .unwrap();
    app.post("/login", |_ctx: Context| async { "welcome" })
        .unwrap();
    app.get("/boom", || async {
        Err::<&str, _>(AppError::internal("the database is unavailable"))
    })
    .unwrap();
    app.get("/slow", || async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        "slow done"
    })
    .unwrap();
    app
}

async fn client(app: App) -> TestClient {
    TestClient::new(&app.build().await.unwrap())
}

/// Captures everything `tracing` emits (all levels, all targets) in a shared buffer.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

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

/// One process-wide capture. A thread-local subscriber races with `tracing`'s callsite-interest cache when other tests
/// in the binary run concurrently without one, so every test goes through the same global subscriber (installed by the
/// first helper that runs) and the log assertions look only for what they themselves caused.
fn capture() -> (Capture, ()) {
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    let sink = CAPTURE
        .get_or_init(|| {
            let sink = Capture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(sink.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("no other global subscriber in this test binary");
            sink
        })
        .clone();
    (sink, ())
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "a single scenario that shares one expensive fixture across its steps; splitting it would repeat the setup"
)]
async fn requests_are_counted_by_route_template_with_exact_numbers() {
    let telemetry = telemetry(|_| {});
    let client = client(app(&telemetry)).await;

    for id in ["1", "2", "3"] {
        assert_eq!(
            client
                .get(&format!("/users/{id}"))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            200
        );
    }
    assert_eq!(
        client
            .post("/users/9")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        405
    );
    assert_eq!(
        client
            .get("/nowhere/at/all")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        client.get("/boom").send().await.unwrap().status().as_u16(),
        500
    );
    assert_eq!(
        client
            .post("/login")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    let m = telemetry.metrics();
    assert_eq!(
        m.counter(
            "steelwake_http_requests_total",
            &[
                ("method", "GET"),
                ("route", "/users/{id}"),
                ("status", "200")
            ]
        ),
        Some(3)
    );
    assert_eq!(
        m.counter(
            "steelwake_http_requests_total",
            &[("method", "POST"), ("route", "/login"), ("status", "200")]
        ),
        Some(1)
    );
    assert_eq!(
        m.counter(
            "steelwake_http_requests_total",
            &[("method", "GET"), ("route", "/boom"), ("status", "500")]
        ),
        Some(1)
    );
    assert_eq!(
        m.counter(
            "steelwake_http_requests_total",
            &[("method", "GET"), ("route", "unmatched"), ("status", "404")]
        ),
        Some(1)
    );
    // 405 for a known path: the template matched no route for POST, so it is unmatched too.
    assert_eq!(
        m.counter(
            "steelwake_http_requests_total",
            &[
                ("method", "POST"),
                ("route", "unmatched"),
                ("status", "405")
            ]
        ),
        Some(1)
    );

    // The same numbers over HTTP, in Prometheus text, with a histogram whose count equals the requests.
    let scrape = client.get("/metrics").send().await.unwrap();
    assert_eq!(scrape.status().as_u16(), 200);
    assert!(
        scrape
            .header("content-type")
            .unwrap()
            .starts_with("text/plain; version=0.0.4")
    );
    let text = scrape.text();
    assert!(
        text.contains(
            "steelwake_http_requests_total{method=\"GET\",route=\"/users/{id}\",status=\"200\"} 3"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "steelwake_http_request_duration_seconds_count{method=\"GET\",route=\"/users/{id}\"} 3"
        ),
        "{text}"
    );
    assert!(text.contains("steelwake_http_request_duration_seconds_bucket{method=\"GET\",route=\"/users/{id}\",le=\"+Inf\"} 3"), "{text}");
    assert!(
        text.contains("steelwake_build_info{service=\"steelwake-app\"} 1"),
        "{text}"
    );
    assert!(
        !text.contains("/users/1") && !text.contains("/nowhere"),
        "raw paths must never be labels: {text}"
    );
}

#[tokio::test]
async fn cardinality_stays_bounded_under_hostile_traffic() {
    let telemetry = telemetry(|c| c.max_series = 64);
    let client = client(app(&telemetry)).await;

    // 1500 distinct paths and queries, 40 distinct (mostly invalid) methods, ids of every shape.
    for n in 0..1500 {
        let path = match n % 3 {
            0 => format!("/users/id-{n}?session={n}"),
            1 => format!("/random/{n}/deep/{}", n * 7),
            _ => format!("/users/{n}/extra/{n}"),
        };
        client.get(&path).send().await.unwrap();
    }
    for n in 0..40 {
        let method = Method::from_bytes(format!("METHOD{n}").as_bytes()).unwrap();
        client.request(method, "/users/1").send().await.unwrap();
    }

    let m = telemetry.metrics();
    assert!(m.series_count() <= 64, "series: {}", m.series_count());
    assert_eq!(
        m.dropped_series(),
        0,
        "the HTTP metrics are bounded by design, not by dropping"
    );
    let text = m.render_prometheus();
    let routes: BTreeSet<&str> = text
        .lines()
        .filter(|l| l.starts_with("steelwake_http_requests_total{"))
        .filter_map(|l| l.split("route=\"").nth(1)?.split('"').next())
        .collect();
    assert_eq!(routes, BTreeSet::from(["/users/{id}", "unmatched"]));
    let methods: BTreeSet<&str> = text
        .lines()
        .filter(|l| l.starts_with("steelwake_http_requests_total{"))
        .filter_map(|l| l.split("method=\"").nth(1)?.split('"').next())
        .collect();
    assert_eq!(methods, BTreeSet::from(["GET", "OTHER"]));

    // Application metrics fed from unbounded input are held by the series cap, and the refusals are counted.
    for n in 0..1000 {
        m.incr("app_events_total", &[("user", &format!("user-{n}"))], 1);
    }
    assert!(m.series_count() <= 64);
    assert!(m.dropped_series() >= 900, "dropped: {}", m.dropped_series());
    assert!(
        m.render_prometheus()
            .contains("steelwake_telemetry_series_dropped_total")
    );
}

#[tokio::test]
async fn spans_correlate_logs_with_the_request_id() {
    let (sink, _guard) = capture();
    let telemetry = telemetry(|_| {});
    let client = client(app(&telemetry)).await;

    let (a, b) = tokio::join!(
        client.get("/users/alpha").send(),
        client.get("/users/beta").send()
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    let (id_a, id_b) = (
        a.header("x-request-id").unwrap().to_owned(),
        b.header("x-request-id").unwrap().to_owned(),
    );
    assert_ne!(id_a, id_b);

    // A client-supplied valid ID is adopted and correlates as well.
    let supplied = client
        .get("/users/gamma")
        .header("x-request-id", "client-supplied-7")
        .send()
        .await
        .unwrap();
    assert_eq!(supplied.header("x-request-id"), Some("client-supplied-7"));

    let logs = sink.text();
    let ids = [id_a.as_str(), id_b.as_str(), "client-supplied-7"];
    let lookups: Vec<&str> = logs
        .lines()
        .filter(|l| {
            l.contains("handling user lookup")
                && ids.iter().any(|id| l.contains(&format!("request_id={id}")))
        })
        .collect();
    assert_eq!(lookups.len(), 3, "{logs}");
    for id in [id_a.as_str(), id_b.as_str(), "client-supplied-7"] {
        let line = lookups
            .iter()
            .find(|l| l.contains(&format!("request_id={id}")))
            .unwrap_or_else(|| panic!("no lookup event inside the span of {id}: {logs}"));
        assert!(line.contains("http.request{"), "{line}");
        assert!(line.contains("method=GET"), "{line}");
        assert!(
            line.contains("route=\"/users/{id}\""),
            "the span carries the route template: {line}"
        );
    }
    // Each request's event sits in its own span: no line mentions two IDs.
    for line in &lookups {
        assert_eq!(
            [id_a.as_str(), id_b.as_str(), "client-supplied-7"]
                .iter()
                .filter(|id| line.contains(&format!("request_id={id}")))
                .count(),
            1,
            "{line}"
        );
    }
    // The raw path values are not in any span or event.
    assert!(
        !logs.contains("users/alpha")
            && !logs.contains("users/beta")
            && !logs.contains("users/gamma"),
        "{logs}"
    );
}

#[tokio::test]
async fn a_secret_canary_never_reaches_logs_metrics_or_probe_bodies() {
    let (sink, _guard) = capture();
    let telemetry = telemetry(|c| {
        c.metrics_token = Some(steelwake_core::Secret::new(
            "scrape-token-0123456789".into(),
        ));
    });
    telemetry
        .readiness_check("vault", || async {
            Err::<(), _>(format!(
                "connection to vault.internal with password {CANARY} refused"
            ))
        })
        .unwrap();
    let client = client(app(&telemetry)).await;

    let probes = [
        client
            .get(&format!("/users/{CANARY}?token={CANARY}&api_key={CANARY}"))
            .header("authorization", &format!("Bearer {CANARY}"))
            .header("cookie", &format!("session={CANARY}"))
            .send()
            .await
            .unwrap(),
        client
            .post("/login")
            .header("authorization", &format!("Basic {CANARY}"))
            .header("content-type", "application/json")
            .body(format!("{{\"password\":\"{CANARY}\"}}"))
            .send()
            .await
            .unwrap(),
        client
            .get("/boom")
            .header("x-api-key", CANARY)
            .send()
            .await
            .unwrap(),
        client
            .get(&format!("/missing/{CANARY}"))
            .send()
            .await
            .unwrap(),
        client.get("/readyz").send().await.unwrap(),
        client
            .get("/metrics")
            .header("authorization", &format!("Bearer wrong-{CANARY}"))
            .send()
            .await
            .unwrap(),
    ];
    let mut public_text = String::new();
    for response in &probes {
        public_text.push_str(&response.text());
    }
    let scrape = client
        .get("/metrics")
        .header("authorization", "Bearer scrape-token-0123456789")
        .send()
        .await
        .unwrap();
    assert_eq!(scrape.status().as_u16(), 200);

    for (what, haystack) in [
        ("logs", sink.text()),
        ("metrics", scrape.text()),
        ("response bodies", public_text),
    ] {
        assert!(
            !haystack.contains(CANARY),
            "the canary leaked into the {what}: {haystack}"
        );
    }
    assert!(
        !sink.text().contains("scrape-token-0123456789"),
        "the metrics token must not be logged"
    );
    assert!(
        !format!("{telemetry:?}").contains("scrape-token"),
        "Debug must redact"
    );
}

fn fail_closed(redis: &TestRedis) -> RedisConfig {
    let mut config = RedisConfig::new(redis.url(), "ready", FailurePolicy::FailClosed);
    config.operation_timeout_ms = 300;
    config.reconnect_min_delay_ms = 20;
    config.reconnect_max_delay_ms = 100;
    config
}

#[tokio::test]
async fn liveness_stays_up_while_readiness_follows_a_real_dependency() {
    let mut server = TestRedis::start().expect("redis-server is required");
    let redis = Arc::new(Redis::connect(&fail_closed(&server)).await.unwrap());
    let telemetry = telemetry(|_| {});
    let probe = Arc::clone(&redis);
    telemetry
        .readiness_check("redis", move || {
            let redis = Arc::clone(&probe);
            async move { redis.ping().await }
        })
        .unwrap();
    let client = client(app(&telemetry)).await;

    let body = |r: &steelwake_testing::TestResponse| {
        serde_json::from_str::<serde_json::Value>(&r.text()).unwrap()
    };
    let ready = client.get("/readyz").send().await.unwrap();
    assert_eq!(ready.status().as_u16(), 200);
    assert_eq!(
        body(&ready),
        serde_json::json!({"status": "ready", "reason": null, "checks": {"redis": "ok"}})
    );
    assert_eq!(ready.header("cache-control"), Some("no-store"));

    // The dependency dies: not ready (and fast), but the process is alive.
    server.stop();
    let started = Instant::now();
    let down = client.get("/readyz").send().await.unwrap();
    assert_eq!(down.status().as_u16(), 503);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    let down_body = body(&down);
    assert_eq!(down_body["status"], "not_ready");
    assert_eq!(down_body["reason"], "check_failed");
    assert!(
        matches!(
            down_body["checks"]["redis"].as_str(),
            Some("failed" | "timeout")
        ),
        "{down_body}"
    );
    assert!(
        !down.text().contains("127.0.0.1"),
        "no connection details in a probe body"
    );
    let live = client.get("/livez").send().await.unwrap();
    assert_eq!(live.status().as_u16(), 200);
    assert_eq!(body(&live)["status"], "alive");
    assert!(
        telemetry
            .metrics()
            .counter(
                "steelwake_readiness_check_failures_total",
                &[("check", "redis")]
            )
            .unwrap_or(0)
            >= 1
    );

    // It comes back: ready again without any intervention in the application.
    server.restart().unwrap();
    let mut recovered = false;
    for _ in 0..50 {
        if client
            .get("/readyz")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
            == 200
        {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(recovered, "readiness returns after the dependency does");
}

#[tokio::test]
async fn readiness_can_be_withheld_and_a_hung_check_times_out() {
    let telemetry = telemetry(|c| {
        c.start_ready = false;
        c.readiness_check_timeout_ms = 100;
    });
    telemetry
        .readiness_check("hung", || async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok::<(), std::convert::Infallible>(())
        })
        .unwrap();
    let client = client(app(&telemetry)).await;

    // Warming up: not ready, and the (hung) checks are not even consulted.
    let started = Instant::now();
    let warming = client.get("/readyz").send().await.unwrap();
    assert_eq!(warming.status().as_u16(), 503);
    assert!(
        warming.text().contains("\"reason\":\"not_ready\""),
        "{}",
        warming.text()
    );
    assert!(started.elapsed() < Duration::from_millis(80));
    assert_eq!(
        client.get("/livez").send().await.unwrap().status().as_u16(),
        200
    );

    telemetry.set_ready(true);
    let started = Instant::now();
    let hung = client.get("/readyz").send().await.unwrap();
    assert_eq!(hung.status().as_u16(), 503);
    assert!(
        hung.text().contains("\"hung\":\"timeout\""),
        "{}",
        hung.text()
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "bounded by the check timeout: {:?}",
        started.elapsed()
    );
    assert_eq!(
        telemetry.run_checks().await.get("hung"),
        Some(&CheckStatus::Timeout)
    );
}

#[tokio::test]
async fn readiness_turns_not_ready_while_the_server_drains() {
    let telemetry = telemetry(|_| {});
    let mut app = app(&telemetry);
    // A request that is still running when shutdown begins asks for the readiness verdict at that moment. It is the
    // only way to observe a drain over a real server: no new connection is accepted once shutdown has started and
    // hyper does not serve a pipelined request behind a response during a graceful close.
    app.get("/during-drain", |ctx: Context| async move {
        let telemetry = ctx.service::<Telemetry>()?;
        let before = telemetry.evaluate(Telemetry::is_draining(&ctx)).await;
        let signal = ctx
            .extensions()
            .get::<steelwake_core::Shutdown>()
            .cloned()
            .ok_or_else(|| AppError::internal("no shutdown handle"))?;
        signal.requested().await;
        let during = telemetry.evaluate(Telemetry::is_draining(&ctx)).await;
        Response::json(&serde_json::json!({"before": before.to_json(), "during": during.to_json()}))
    })
    .unwrap();
    let server = TestServer::start(app).await.unwrap();

    let addr = server.addr();
    let request = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(b"GET /during-drain HTTP/1.1\r\nHost: l\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut out)).await;
        String::from_utf8_lossy(&out).into_owned()
    });
    tokio::time::sleep(Duration::from_millis(150)).await; // the handler is waiting for the signal
    let started = Instant::now();
    server.shutdown().await.unwrap();
    let wire = request.await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    let json: serde_json::Value = serde_json::from_str(wire.split("\r\n\r\n").nth(1).unwrap_or(""))
        .unwrap_or_else(|e| panic!("{e}: {wire}"));
    assert_eq!(json["before"]["status"], "ready");
    assert_eq!(json["during"]["status"], "not_ready");
    assert_eq!(json["during"]["reason"], "draining");
    assert_eq!(
        json["during"]["checks"],
        serde_json::json!({}),
        "checks are not consulted while draining"
    );
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "a single scenario that shares one expensive fixture across its steps; splitting it would repeat the setup"
)]
async fn the_metrics_endpoint_can_require_a_token_and_endpoints_can_be_public_under_default_deny() {
    let token = "scrape-token-0123456789";
    let telemetry = telemetry(|c| {
        c.metrics_token = Some(steelwake_core::Secret::new(token.into()));
        c.base_path = "/ops".into();
    });
    let mut app = App::new();
    // The auth plugin is default-deny: the endpoints must be declared public explicitly.
    steelwake_auth::install(
        &mut app,
        JwtVerifier::new(
            JwtConfig::new("https://auth.test", &["api"], &[JwtAlgorithm::Hs256]),
            KeySet::new()
                .with(
                    VerificationKey::hmac(
                        "k",
                        JwtAlgorithm::Hs256,
                        b"0123456789abcdef0123456789abcdef",
                    )
                    .unwrap(),
                )
                .unwrap(),
        )
        .unwrap(),
        TokenSource::bearer(),
    )
    .unwrap();
    telemetry
        .install_with(&mut app, |module| module.on_request(public()))
        .unwrap();
    let client = client(app).await;

    assert_eq!(
        client
            .get("/ops/livez")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        client
            .get("/ops/readyz")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        client.get("/livez").send().await.unwrap().status().as_u16(),
        404,
        "only /ops is mounted"
    );
    let none = client.get("/ops/metrics").send().await.unwrap();
    assert_eq!(none.status().as_u16(), 401);
    assert!(
        none.header("www-authenticate")
            .unwrap()
            .starts_with("Bearer")
    );
    for wrong in [
        "Bearer nope",
        "Bearer scrape-token-0123456780",
        "Bearer",
        "Basic scrape-token-0123456789",
        "scrape-token-0123456789",
    ] {
        assert_eq!(
            client
                .get("/ops/metrics")
                .header("authorization", wrong)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            401,
            "{wrong}"
        );
    }
    // steelwake-auth owns `Authorization`: a non-JWT bearer is a 401 from the auth plugin even on a public route.
    let bearer = client
        .get("/ops/metrics")
        .header("authorization", &format!("Bearer {token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bearer.status().as_u16(), 401);
    assert_eq!(
        client
            .get("/ops/metrics")
            .header("x-metrics-token", "wrong-token-0123456789")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    let ok = client
        .get("/ops/metrics")
        .header("x-metrics-token", token)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    assert!(ok.text().contains("steelwake_http_requests_total"));
}

#[test]
fn configuration_is_validated_without_echoing_secrets() {
    assert!(Telemetry::new(TelemetryConfig::default()).is_ok());
    let cases: Vec<(&str, Box<dyn Fn(&mut TelemetryConfig)>)> = vec![
        (
            "telemetry.service_name",
            Box::new(|c| c.service_name = "bad name".into()),
        ),
        ("telemetry.max_series", Box::new(|c| c.max_series = 3)),
        (
            "telemetry.duration_buckets",
            Box::new(|c| c.duration_buckets = vec![1.0, 0.5]),
        ),
        (
            "telemetry.duration_buckets",
            Box::new(|c| c.duration_buckets = vec![]),
        ),
        (
            "telemetry.duration_buckets",
            Box::new(|c| c.duration_buckets = vec![f64::NAN]),
        ),
        (
            "telemetry.base_path",
            Box::new(|c| c.base_path = "ops".into()),
        ),
        (
            "telemetry.base_path",
            Box::new(|c| c.base_path = "/ops/".into()),
        ),
        (
            "telemetry.base_path",
            Box::new(|c| c.base_path = "/o ps".into()),
        ),
        (
            "telemetry.metrics_token",
            Box::new(|c| {
                c.metrics_token = Some(steelwake_core::Secret::new("short-SECRET".into()));
            }),
        ),
        (
            "telemetry.readiness_check_timeout_ms",
            Box::new(|c| c.readiness_check_timeout_ms = 1),
        ),
        (
            "telemetry.readiness_cache_ms",
            Box::new(|c| c.readiness_cache_ms = 60_001),
        ),
    ];
    for (path, tweak) in cases {
        let mut config = TelemetryConfig::default();
        tweak(&mut config);
        let error = Telemetry::new(config).unwrap_err();
        assert!(
            error.issues().iter().any(|i| i.path == path),
            "{path}: {:?}",
            error.issues()
        );
        assert!(!format!("{error:?}").contains("SECRET"), "{path}");
    }
    let telemetry = Telemetry::new(TelemetryConfig::default()).unwrap();
    for bad in ["Upper", "1abc", "", "has-dash", &"x".repeat(33)] {
        assert!(
            telemetry
                .readiness_check(bad, || async { Ok::<(), std::convert::Infallible>(()) })
                .is_err(),
            "{bad}"
        );
    }
    telemetry
        .readiness_check("db", || async { Ok::<(), std::convert::Infallible>(()) })
        .unwrap();
    assert!(
        telemetry
            .readiness_check("db", || async { Ok::<(), std::convert::Infallible>(()) })
            .is_err(),
        "duplicate"
    );
}

#[tokio::test]
async fn an_installed_handle_is_available_to_handlers_for_custom_metrics() {
    let telemetry = telemetry(|_| {});
    let mut app = app(&telemetry);
    app.get("/count", |ctx: Context| async move {
        let telemetry = ctx.service::<Telemetry>()?;
        telemetry
            .metrics()
            .incr("app_jobs_total", &[("kind", "email")], 2);
        Ok::<_, AppError>(Response::text("counted"))
    })
    .unwrap();
    let client = client(app).await;
    client.get("/count").send().await.unwrap();
    assert_eq!(
        telemetry
            .metrics()
            .counter("app_jobs_total", &[("kind", "email")]),
        Some(2)
    );
}

/// A check that counts its runs and takes a moment, so concurrent probes overlap with it.
fn counting_check(telemetry: &Telemetry, runs: &Arc<std::sync::atomic::AtomicUsize>) {
    let runs = Arc::clone(runs);
    telemetry
        .readiness_check("db", move || {
            let runs = Arc::clone(&runs);
            async move {
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(100)).await;
                Ok::<(), std::convert::Infallible>(())
            }
        })
        .unwrap();
}

#[tokio::test]
async fn a_readyz_flood_runs_each_check_once_not_once_per_request() {
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let telemetry = telemetry(|c| c.readiness_cache_ms = 400);
    counting_check(&telemetry, &runs);
    let client = client(app(&telemetry)).await;

    // 20 probes at once share one evaluation.
    let probes: Vec<_> = (0..20).map(|_| client.get("/readyz").send()).collect();
    for response in futures_util::future::join_all(probes).await {
        assert_eq!(response.unwrap().status().as_u16(), 200);
    }
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Within the TTL the result is reused...
    assert_eq!(
        client
            .get("/readyz")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);

    // ...and after it the checks run again.
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(
        client
            .get("/readyz")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_zero_cache_still_shares_concurrent_evaluations_but_nothing_else() {
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let telemetry = telemetry(|c| c.readiness_cache_ms = 0);
    counting_check(&telemetry, &runs);
    let client = client(app(&telemetry)).await;

    let probes: Vec<_> = (0..10).map(|_| client.get("/readyz").send()).collect();
    futures_util::future::join_all(probes).await;
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1);
    client.get("/readyz").send().await.unwrap();
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_check_registered_later_is_in_the_next_report_even_within_the_ttl() {
    let telemetry = telemetry(|c| c.readiness_cache_ms = 60_000);
    telemetry
        .readiness_check("first", || async { Ok::<(), std::convert::Infallible>(()) })
        .unwrap();
    assert_eq!(telemetry.evaluate(false).await.checks.len(), 1);
    telemetry
        .readiness_check("second", || async { Err::<(), _>("down") })
        .unwrap();
    let report = telemetry.evaluate(false).await;
    assert_eq!(report.checks.len(), 2);
    assert!(!report.ready);
}
