//! Server-Sent Events over real loopback sockets: framing, `Last-Event-ID`, keep-alives, disconnect detection,
//! the connection cap, slow readers, lifetime, shutdown and authentication.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use steelwake_auth::{
    Access, JwtAlgorithm, JwtConfig, JwtIssuer, JwtVerifier, KeySet, SigningKey, TokenSource,
    VerificationKey, install as install_auth, require,
};
use steelwake_core::{App, AppError, Context, Module, ServerConfig};
use steelwake_realtime::{Event, Realtime, RealtimeConfig, SseError, install, last_event_id};
use steelwake_testing::TestServer;
use support::*;
use tokio::io::AsyncReadExt;

const SECRET: &[u8] = b"test-only-secret-0123456789abcdef-0123456789";
const T: Duration = Duration::from_secs(5);

fn config() -> RealtimeConfig {
    let mut config = RealtimeConfig::default();
    config.sse.heartbeat_interval_ms = 60_000;
    config
}

/// Routes: `/feed` sends what the test asks for, `/watch` waits for the disconnect, `/id` echoes `Last-Event-ID`.
fn app(config: RealtimeConfig, server: ServerConfig, probe: &Arc<Probe>) -> App {
    let mut app = App::with_config(server);
    install(&mut app, config).unwrap();

    let p = Arc::clone(probe);
    app.get("/feed", move |ctx: Context| {
        let p = Arc::clone(&p);
        async move {
            let realtime = ctx.service::<Realtime>()?;
            let (sender, response) = realtime.sse(&ctx)?;
            tokio::spawn(async move {
                let _guard = CancelGuard::new(&p);
                sender
                    .send(Event::data("multi\nline").id("1").event("note"))
                    .await
                    .unwrap();
                sender
                    .send(Event::data("windows\r\nline").id("2"))
                    .await
                    .unwrap();
                sender.send(Event::comment("just a comment")).await.unwrap();
                sender
                    .send(Event::data("custom retry").retry(Duration::from_millis(1234)))
                    .await
                    .unwrap();
                for bad in [
                    Event::data("x").id("a\nb"),
                    Event::data("x").event("a\rb"),
                    Event::data("x").id("a\0b"),
                ] {
                    p.note(format!("{:?}", sender.send(bad).await));
                }
                p.note(format!(
                    "{:?}",
                    sender.send(Event::data("y".repeat(100_000))).await
                ));
                // Dropping the sender ends the stream cleanly.
            });
            Ok::<_, AppError>(response)
        }
    })
    .unwrap();

    let p = Arc::clone(probe);
    app.get("/watch", move |ctx: Context| {
        let p = Arc::clone(&p);
        async move {
            let realtime = ctx.service::<Realtime>()?;
            let (sender, response) = realtime.sse(&ctx)?;
            tokio::spawn(async move {
                let mut guard = CancelGuard::new(&p);
                sender.closed().await;
                guard.finish();
                p.note("client gone");
            });
            Ok::<_, AppError>(response)
        }
    })
    .unwrap();

    app.get("/id", |ctx: Context| async move {
        let realtime = ctx.service::<Realtime>()?;
        let (sender, response) = realtime.sse(&ctx)?;
        let id = last_event_id(&ctx).unwrap_or_else(|| "none".into());
        tokio::spawn(async move {
            let _ = sender.send(Event::data(id)).await;
        });
        Ok::<_, AppError>(response)
    })
    .unwrap();

    let p = Arc::clone(probe);
    app.get("/flood", move |ctx: Context| {
        let p = Arc::clone(&p);
        async move {
            let realtime = ctx.service::<Realtime>()?;
            let (sender, response) = realtime.sse(&ctx)?;
            tokio::spawn(async move {
                let _guard = CancelGuard::new(&p);
                let chunk = "z".repeat(32 * 1024);
                for n in 0..100_000 {
                    if let Err(error) = sender.send(Event::data(chunk.clone())).await {
                        p.note(format!("send #{n}: {error:?}"));
                        return;
                    }
                }
                p.note("flood completed: the client was never cut off");
            });
            Ok::<_, AppError>(response)
        }
    })
    .unwrap();
    app.get("/health", || async { "ok" }).unwrap();
    app
}

async fn start(config: RealtimeConfig, probe: &Arc<Probe>) -> TestServer {
    TestServer::start(app(config, ServerConfig::default(), probe))
        .await
        .unwrap()
}

#[tokio::test]
async fn events_are_framed_per_the_sse_grammar() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;
    let mut stream = http_get(server.addr(), "/feed", &[]).await;
    let (ended, text) = read_until(&mut stream, "0\r\n\r\n", T).await;

    let head = text.split("\r\n\r\n").next().unwrap().to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-type: text/event-stream"), "{head}");
    assert!(head.contains("cache-control: no-store"), "{head}");
    assert!(head.contains("x-accel-buffering: no"), "{head}");
    assert!(!head.contains("content-length"), "{head}");

    // The advised reconnect delay and a flushing comment come first.
    let (retry, open) = (text.find("retry: 3000\n\n"), text.find(": stream open\n\n"));
    assert!(
        retry.is_some() && open.is_some() && retry < open,
        "{text:?}"
    );
    // Multi-line data becomes several data fields; CR LF counts as one break; fields are ordered event, id, data.
    assert!(
        text.contains("event: note\nid: 1\ndata: multi\ndata: line\n\n"),
        "{text:?}"
    );
    assert!(
        text.contains("id: 2\ndata: windows\ndata: line\n\n"),
        "{text:?}"
    );
    assert!(text.contains(": just a comment\n\n"), "{text:?}");
    assert!(
        text.contains("retry: 1234\ndata: custom retry\n\n"),
        "{text:?}"
    );

    // Field injection and oversize are refused before anything is queued.
    eventually("producer finished", T, || async {
        probe.notes().len() == 4
    })
    .await;
    assert_eq!(
        probe.notes(),
        [
            "Err(InvalidField)",
            "Err(InvalidField)",
            "Err(InvalidField)",
            "Err(TooLarge)"
        ]
    );
    assert!(
        !text.contains("a\nb") && !text.contains("data: x"),
        "an injected event must never reach the wire: {text:?}"
    );

    // When the producer is done the stream ends cleanly: the terminating chunk arrived after the last event.
    assert!(
        ended && text.ends_with("0\r\n\r\n"),
        "a finished stream ends with the terminating chunk: {text:?}"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn last_event_id_is_exposed_only_when_sane() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;

    let mut stream = http_get(server.addr(), "/id", &[("Last-Event-ID", "41")]).await;
    let (found, text) = read_until(&mut stream, "data: 41", T).await;
    assert!(found, "{text:?}");

    let mut stream = http_get(server.addr(), "/id", &[]).await;
    let (found, text) = read_until(&mut stream, "data: none", T).await;
    assert!(found, "{text:?}");

    let long = "9".repeat(129);
    let mut stream = http_get(server.addr(), "/id", &[("Last-Event-ID", &long)]).await;
    let (found, text) = read_until(&mut stream, "data: none", T).await;
    assert!(found, "an over-long id is ignored: {text:?}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn keep_alive_comments_flow_while_idle() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.sse.heartbeat_interval_ms = 100;
    let server = start(cfg, &probe).await;
    let mut stream = http_get(server.addr(), "/watch", &[]).await;
    let (_, text) = read_until(&mut stream, ": keep-alive\n\n: keep-alive\n\n", T).await;
    assert!(text.matches(": keep-alive").count() >= 2, "{text:?}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_disconnecting_client_is_noticed_and_its_slot_freed() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.max_connections = 1;
    cfg.sse.heartbeat_interval_ms = 100; // a keep-alive write is what surfaces a closed socket promptly
    let server = start(cfg, &probe).await;

    let mut first = http_get(server.addr(), "/watch", &[]).await;
    let (open, _) = read_until(&mut first, ": stream open", T).await;
    assert!(open);

    // At the cap: a second stream is refused with a retry hint, and plain requests are unaffected.
    let mut second = http_get(server.addr(), "/watch", &[]).await;
    let (_, refused) = read_until(&mut second, "\r\n\r\n", T).await;
    assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
    assert!(
        refused.to_ascii_lowercase().contains("retry-after"),
        "{refused}"
    );
    assert_eq!(server.get("/health").send().await.unwrap().text(), "ok");

    drop(first);
    eventually("producer told the client is gone", T, || async {
        probe.notes().iter().any(|n| n == "client gone")
    })
    .await;
    eventually("slot freed", T, || async {
        let mut again = http_get(server.addr(), "/watch", &[]).await;
        let (_, text) = read_until(&mut again, "\r\n\r\n", T).await;
        text.starts_with("HTTP/1.1 200")
    })
    .await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_peer_cannot_hold_more_streams_than_max_per_peer() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.max_connections = 10;
    cfg.max_per_peer = 2;
    cfg.sse.heartbeat_interval_ms = 100;
    let server = start(cfg, &probe).await;

    let mut first = http_get(server.addr(), "/watch", &[]).await;
    let (open, _) = read_until(&mut first, ": stream open", T).await;
    assert!(open);
    let mut second = http_get(server.addr(), "/watch", &[]).await;
    let (open, _) = read_until(&mut second, ": stream open", T).await;
    assert!(open);

    let mut third = http_get(server.addr(), "/watch", &[]).await;
    let (_, refused) = read_until(&mut third, "\r\n\r\n", T).await;
    assert!(refused.starts_with("HTTP/1.1 429"), "{refused}");
    assert!(
        refused.to_ascii_lowercase().contains("retry-after"),
        "{refused}"
    );
    assert_eq!(server.get("/health").send().await.unwrap().text(), "ok");

    drop(first);
    eventually("the peer's slot is released", T, || async {
        let mut again = http_get(server.addr(), "/watch", &[]).await;
        let (_, text) = read_until(&mut again, "\r\n\r\n", T).await;
        text.starts_with("HTTP/1.1 200")
    })
    .await;
    drop(second);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_client_that_never_reads_is_cut_off_and_resources_are_reclaimed() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.max_connections = 1;
    cfg.sse.queue = 2;
    cfg.sse.send_timeout_ms = 300;
    cfg.sse.max_event_bytes = 64 * 1024;
    let mut server_config = ServerConfig::default();
    server_config.write_stall_timeout = Duration::from_millis(500);
    let server = TestServer::start(app(cfg, server_config, &probe))
        .await
        .unwrap();

    let mut stalled = http_get(server.addr(), "/flood", &[]).await; // requests the stream, then never reads
    eventually("producer stopped", Duration::from_secs(20), || async {
        !probe.notes().is_empty()
    })
    .await;
    let notes = probe.notes();
    assert!(
        notes[0].contains("Closed") || notes[0].contains("SlowConsumer"),
        "{notes:?}"
    );

    // The server dropped the connection (write stall) and gave the slot back, so the cap of 1 is free again.
    assert!(closed_by_peer(&mut stalled, Duration::from_secs(20)).await);
    eventually(
        "slot freed after the stalled client was cut off",
        Duration::from_secs(10),
        || async {
            let mut fresh = http_get(server.addr(), "/watch", &[]).await;
            let (_, text) = read_until(&mut fresh, "\r\n\r\n", T).await;
            text.starts_with("HTTP/1.1 200")
        },
    )
    .await;
    assert_eq!(server.get("/health").send().await.unwrap().text(), "ok");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_stream_ends_when_its_lifetime_is_up() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.sse.max_lifetime_ms = Some(1_000);
    let server = start(cfg, &probe).await;
    let mut stream = http_get(server.addr(), "/watch", &[]).await;
    let started = std::time::Instant::now();
    let (ended, _) = read_until(&mut stream, "0\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        ended,
        "the stream is terminated cleanly so EventSource reconnects"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "ended too early: {:?}",
        started.elapsed()
    );
    eventually("producer told", T, || async {
        probe.notes().iter().any(|n| n == "client gone")
    })
    .await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_ends_open_streams_and_returns_promptly() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;
    let mut a = http_get(server.addr(), "/watch", &[]).await;
    let mut b = http_get(server.addr(), "/watch", &[]).await;
    read_until(&mut a, ": stream open", T).await;
    read_until(&mut b, ": stream open", T).await;

    let started = std::time::Instant::now();
    server.shutdown().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    for stream in [&mut a, &mut b] {
        let mut rest = Vec::new();
        let _ = tokio::time::timeout(T, stream.read_to_end(&mut rest)).await;
        assert!(
            String::from_utf8_lossy(&rest).ends_with("0\r\n\r\n"),
            "the stream was terminated, not cut"
        );
    }
    eventually("producers told", T, || async {
        probe.notes().iter().filter(|n| *n == "client gone").count() == 2
    })
    .await;
}

#[tokio::test]
async fn queue_and_send_errors_are_distinct() {
    // try_send on a full queue is a plain `Full`, the stream stays open.
    let mut app = App::new();
    let mut cfg = config();
    cfg.sse.queue = 1;
    install(&mut app, cfg).unwrap();
    let probe = Arc::new(Probe::default());
    let p = Arc::clone(&probe);
    app.get("/q", move |ctx: Context| {
        let p = Arc::clone(&p);
        async move {
            let realtime = ctx.service::<Realtime>()?;
            let (sender, response) = realtime.sse(&ctx)?;
            let first = sender.try_send(Event::data("a"));
            let second = sender.try_send(Event::data("b"));
            p.note(format!(
                "{first:?} {second:?} closed={}",
                sender.is_closed()
            ));
            assert_eq!(
                sender.try_send(Event::data("x").id("bad\n")),
                Err(SseError::InvalidField)
            );
            // Keep the sender alive until the test is done.
            tokio::spawn(async move {
                sender.closed().await;
            });
            Ok::<_, AppError>(response)
        }
    })
    .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let mut stream = http_get(server.addr(), "/q", &[]).await;
    read_until(&mut stream, "data: a", T).await;
    assert_eq!(probe.notes(), ["Ok(()) Err(Full) closed=false"]);
    server.shutdown().await.unwrap();
}

fn verifier() -> JwtVerifier {
    JwtVerifier::new(
        JwtConfig::new(
            "https://auth.example.test",
            &["steelwake-api"],
            &[JwtAlgorithm::Hs256],
        ),
        KeySet::new()
            .with(VerificationKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap())
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn authentication_is_checked_before_a_stream_opens() {
    let probe = Arc::new(Probe::default());
    let mut app = App::new();
    install_auth(&mut app, verifier(), TokenSource::bearer()).unwrap();
    install(&mut app, config()).unwrap();
    let p = Arc::clone(&probe);
    app.register(
        Module::new("live")
            .prefix("/live")
            .on_request(require(Access::authenticated()))
            .get("/events", move |ctx: Context| {
                let p = Arc::clone(&p);
                async move {
                    p.note("handler ran");
                    let realtime = ctx.service::<Realtime>()?;
                    let (_sender, response) = realtime.sse(&ctx)?;
                    Ok::<_, AppError>(response)
                }
            }),
    )
    .unwrap();
    let server = TestServer::start(app).await.unwrap();

    let mut anonymous = http_get(server.addr(), "/live/events", &[]).await;
    let (_, text) = read_until(&mut anonymous, "\r\n\r\n", T).await;
    assert!(text.starts_with("HTTP/1.1 401"), "{text}");
    assert!(
        probe.notes().is_empty(),
        "the handler must not run for an unauthenticated stream"
    );

    let token = JwtIssuer::new(
        SigningKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap(),
        "https://auth.example.test",
        &["steelwake-api"],
        Duration::from_secs(600),
        Duration::from_secs(3600),
    )
    .unwrap()
    .issue(&steelwake_auth::IssueRequest {
        subject: "u",
        roles: &[],
        scopes: &[],
        ttl: None,
    })
    .unwrap()
    .token;
    let bearer = format!("Bearer {token}");
    let mut authed = http_get(server.addr(), "/live/events", &[("Authorization", &bearer)]).await;
    let (_, text) = read_until(&mut authed, ": stream open", T).await;
    assert!(text.starts_with("HTTP/1.1 200"), "{text}");
    server.shutdown().await.unwrap();
}
