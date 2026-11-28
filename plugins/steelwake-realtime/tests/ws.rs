//! WebSocket behaviour over real loopback sockets: handshake validation, origin policy, limits, heartbeat,
//! slow peers, cancellation, connection cap, shutdown and authentication before the upgrade.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use steelwake_auth::{
    Access, JwtAlgorithm, JwtConfig, JwtIssuer, JwtVerifier, KeySet, SigningKey, TokenSource,
    VerificationKey, install as install_auth, require,
};
use steelwake_core::{App, AppError, Context, Module, Response, ServerConfig};
use steelwake_realtime::{Message, Realtime, RealtimeConfig, WebSocket, install};
use steelwake_testing::TestServer;
use support::*;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as Wire;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const SECRET: &[u8] = b"test-only-secret-0123456789abcdef-0123456789";

fn config() -> RealtimeConfig {
    let mut config = RealtimeConfig::default();
    config.websocket.heartbeat_interval_ms = 60_000; // out of the way unless a test is about heartbeats
    config.websocket.pong_timeout_ms = 60_000;
    config
}

fn upgrade_handler<F, Fut>(
    probe: &Arc<Probe>,
    handler: F,
) -> impl Fn(Context) -> std::pin::Pin<Box<dyn Future<Output = Result<Response, AppError>> + Send>>
+ Send
+ Sync
+ Clone
+ 'static
where
    F: Fn(WebSocket, Arc<Probe>) -> Fut + Send + Sync + Clone + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let probe = Arc::clone(probe);
    move |mut ctx: Context| {
        let handler = handler.clone();
        let probe = Arc::clone(&probe);
        Box::pin(async move {
            let realtime = ctx.service::<Realtime>()?;
            let upgrade = realtime.upgrade(&mut ctx)?;
            Ok(upgrade.on_upgrade(move |socket| handler(socket, probe)))
        })
    }
}

async fn echo(mut socket: WebSocket, probe: Arc<Probe>) {
    let mut guard = CancelGuard::new(&probe);
    while let Some(message) = socket.recv().await {
        if socket.send(message).await.is_err() {
            break;
        }
    }
    guard.finish();
}

/// Waits forever (until cancelled): the handler for tests about the connection itself.
async fn idle(mut socket: WebSocket, probe: Arc<Probe>) {
    let _guard = CancelGuard::new(&probe);
    while socket.recv().await.is_some() {}
    std::future::pending::<()>().await;
}

async fn start(config: RealtimeConfig, probe: &Arc<Probe>) -> TestServer {
    start_with(config, ServerConfig::default(), probe).await
}

async fn start_with(
    config: RealtimeConfig,
    server: ServerConfig,
    probe: &Arc<Probe>,
) -> TestServer {
    let mut app = App::with_config(server);
    install(&mut app, config).unwrap();
    app.get("/echo", upgrade_handler(probe, echo)).unwrap();
    app.get("/idle", upgrade_handler(probe, idle)).unwrap();
    app.get("/health", || async { "ok" }).unwrap();
    app.get(
        "/proto",
        upgrade_handler(
            probe,
            |mut socket: WebSocket, probe: Arc<Probe>| async move {
                let _guard = CancelGuard::new(&probe);
                let chosen = socket.protocol().unwrap_or("none").to_owned();
                let _ = socket.send(Message::Text(chosen)).await;
                while socket.recv().await.is_some() {}
            },
        ),
    )
    .unwrap();
    TestServer::start(app).await.unwrap()
}

fn ws_url(server: &TestServer, path: &str) -> String {
    format!("ws://{}{path}", server.addr())
}

const T: Duration = Duration::from_secs(5);

#[tokio::test]
async fn echoes_text_and_binary_with_a_real_client() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;
    let (mut client, response) = tokio_tungstenite::connect_async(ws_url(&server, "/echo"))
        .await
        .unwrap();
    assert_eq!(response.status(), 101);

    client.send(Wire::text("héllo")).await.unwrap();
    assert_eq!(client.next().await.unwrap().unwrap(), Wire::text("héllo"));
    client.send(Wire::binary(vec![0u8, 255, 7])).await.unwrap();
    assert_eq!(
        client.next().await.unwrap().unwrap(),
        Wire::binary(vec![0u8, 255, 7])
    );

    // A frame far larger than the per-session read buffer still arrives intact.
    let big: Vec<u8> = (0..60_000_u32)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect();
    client.send(Wire::binary(big.clone())).await.unwrap();
    assert_eq!(client.next().await.unwrap().unwrap(), Wire::binary(big));

    // Order is preserved across many messages.
    for n in 0..200 {
        client.send(Wire::text(n.to_string())).await.unwrap();
    }
    for n in 0..200 {
        assert_eq!(
            client.next().await.unwrap().unwrap(),
            Wire::text(n.to_string())
        );
    }

    // A client-initiated close is acknowledged and the handler is dropped.
    client.close(None).await.unwrap();
    eventually("handler cancelled after the peer closed", T, || async {
        probe.started() == 1
            && probe.cancelled() + probe.finished.load(std::sync::atomic::Ordering::SeqCst) == 1
    })
    .await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn subprotocol_is_negotiated_and_an_unsupported_one_is_refused() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.protocols = vec!["chat.v2".into(), "chat.v1".into()];
    let server = start(cfg, &probe).await;

    let mut request = ws_url(&server, "/proto").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("sec-websocket-protocol", "other, chat.v1".parse().unwrap());
    let (mut client, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(
        response.headers().get("sec-websocket-protocol").unwrap(),
        "chat.v1"
    );
    assert_eq!(client.next().await.unwrap().unwrap(), Wire::text("chat.v1"));

    let (_stream, head) = raw_upgrade(
        server.addr(),
        "/proto",
        &[("Sec-WebSocket-Protocol", "nope")],
    )
    .await;
    assert_eq!(status_of(&head), 400, "{head}");

    // Offering no protocol at all is fine: the application decides what that means.
    let (_stream, head) = raw_upgrade(server.addr(), "/proto", &[]).await;
    assert_eq!(status_of(&head), 101, "{head}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_handshakes_are_rejected_without_a_101() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;

    // A duplicated version header is ambiguous (the helper already sent 13): refused, not guessed.
    let (_s, head) = raw_upgrade(server.addr(), "/echo", &[("Sec-WebSocket-Version", "8")]).await;
    assert_eq!(status_of(&head), 400, "{head}");
    let (_s, head) = raw_upgrade(server.addr(), "/echo", &[("Sec-WebSocket-Key", KEY)]).await;
    assert_eq!(status_of(&head), 400, "{head}");

    // Wrong version: 426 and the supported version is advertised.

    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    let request = format!(
        "GET /echo HTTP/1.1\r\nHost: l\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 8\r\nSec-WebSocket-Key: {KEY}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let head = read_head(&mut stream).await;
    assert_eq!(status_of(&head), 426, "{head}");
    assert_eq!(header_of(&head, "sec-websocket-version"), Some("13"));

    // Missing or malformed key.
    for key in [
        "",
        "short",
        "not-base64-not-base64-not-==",
        "dGhlIHNhbXBsZSBub25jZQ",
    ] {
        let mut stream = TcpStream::connect(server.addr()).await.unwrap();
        let request = format!(
            "GET /echo HTTP/1.1\r\nHost: l\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n{}\r\n",
            if key.is_empty() {
                String::new()
            } else {
                format!("Sec-WebSocket-Key: {key}\r\n")
            }
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let head = read_head(&mut stream).await;
        assert_eq!(status_of(&head), 400, "key {key:?}: {head}");
    }

    // A plain GET (no upgrade headers) and a wrong Upgrade token.
    let plain = server.get("/echo").send().await.unwrap();
    assert_eq!(plain.status().as_u16(), 400);
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    stream
        .write_all(format!("GET /echo HTTP/1.1\r\nHost: l\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(status_of(&read_head(&mut stream).await), 400);

    // HTTP/1.0 cannot upgrade.
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    stream
        .write_all(format!("GET /echo HTTP/1.0\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(status_of(&read_head(&mut stream).await), 400);

    assert_eq!(
        probe.started(),
        0,
        "no handler ran for any rejected handshake"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn accept_key_matches_rfc_6455() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;
    let (_s, head) = raw_upgrade(server.addr(), "/echo", &[]).await;
    assert_eq!(status_of(&head), 101, "{head}");
    assert_eq!(header_of(&head, "sec-websocket-accept"), Some(ACCEPT));
    assert_eq!(
        header_of(&head, "upgrade")
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("websocket")
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn origin_policy_blocks_cross_site_upgrades() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.allowed_origins = vec!["https://app.example.com".into()];
    cfg.websocket.allow_missing_origin = true;
    let server = start(cfg, &probe).await;

    let (_a, head) = raw_upgrade(
        server.addr(),
        "/echo",
        &[("Origin", "https://app.example.com")],
    )
    .await;
    assert_eq!(status_of(&head), 101, "{head}");
    let (_b, head) = raw_upgrade(
        server.addr(),
        "/echo",
        &[("Origin", "HTTPS://APP.EXAMPLE.COM")],
    )
    .await;
    assert_eq!(
        status_of(&head),
        101,
        "origin comparison is case-insensitive: {head}"
    );
    for evil in [
        "https://evil.example",
        "http://app.example.com",
        "https://app.example.com.evil.example",
        "https://app.example.com:444",
        "null",
    ] {
        let (_c, head) = raw_upgrade(server.addr(), "/echo", &[("Origin", evil)]).await;
        assert_eq!(status_of(&head), 403, "{evil}: {head}");
    }
    // No Origin header = a non-browser client: allowed by this configuration.
    let (_d, head) = raw_upgrade(server.addr(), "/echo", &[]).await;
    assert_eq!(status_of(&head), 101, "{head}");
    server.shutdown().await.unwrap();

    let mut strict = config();
    strict.websocket.allowed_origins = vec!["https://app.example.com".into()];
    strict.websocket.allow_missing_origin = false;
    let server = start(strict, &probe).await;
    let (_e, head) = raw_upgrade(server.addr(), "/echo", &[]).await;
    assert_eq!(status_of(&head), 403, "{head}");
    server.shutdown().await.unwrap();

    // With no allow-list at all, any browser Origin is refused.
    let server = start(config(), &probe).await;
    let (_f, head) = raw_upgrade(
        server.addr(),
        "/echo",
        &[("Origin", "https://app.example.com")],
    )
    .await;
    assert_eq!(status_of(&head), 403, "{head}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn connection_cap_is_enforced_and_slots_are_released() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.max_connections = 2;
    let server = start(cfg, &probe).await;

    let (a, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    let (b, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    let (_c, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 503, "{head}");
    assert!(header_of(&head, "retry-after").is_some(), "{head}");

    drop(a);
    // Once the dropped connection is noticed, its slot is free again.
    eventually("slot released after a peer vanished", T, || async {
        let (_s, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
        status_of(&head) == 101
    })
    .await;
    drop(b);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_peer_cannot_take_every_slot() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.max_connections = 10;
    cfg.max_per_peer = 2;
    let server = start(cfg, &probe).await;

    let (a, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    let (b, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    let (_c, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 429, "{head}");
    assert!(header_of(&head, "retry-after").is_some(), "{head}");

    drop(a);
    eventually("the peer's slot is released", T, || async {
        let (_s, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
        status_of(&head) == 101
    })
    .await;
    drop(b);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_default_per_peer_cap_is_sixteen_and_zero_means_unlimited() {
    assert_eq!(RealtimeConfig::default().max_per_peer, 16);

    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;
    let mut held = Vec::new();
    for _ in 0..16 {
        let (stream, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
        assert_eq!(status_of(&head), 101, "{head}");
        held.push(stream);
    }
    let (_extra, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 429, "{head}");
    drop(held);
    server.shutdown().await.unwrap();

    let mut cfg = config();
    cfg.max_per_peer = 0;
    let server = start(cfg, &probe).await;
    let mut held = Vec::new();
    for _ in 0..20 {
        let (stream, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
        assert_eq!(status_of(&head), 101, "{head}");
        held.push(stream);
    }
    drop(held);
    server.shutdown().await.unwrap();
}

#[test]
fn realtime_limits_are_validated() {
    let cfg = RealtimeConfig {
        max_per_peer: 100_001,
        ..RealtimeConfig::default()
    };
    assert!(cfg.validate().is_err());
    let mut cfg = RealtimeConfig::default();
    cfg.websocket.max_lifetime_ms = Some(10);
    assert!(cfg.validate().is_err());
    let mut cfg = RealtimeConfig::default();
    cfg.websocket.max_lifetime_ms = None;
    assert!(cfg.validate().is_ok());
    assert_eq!(
        RealtimeConfig::default().websocket.max_lifetime_ms,
        Some(3_600_000)
    );
}

#[tokio::test]
async fn a_session_is_closed_with_1001_when_its_lifetime_is_up() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.max_lifetime_ms = Some(1_000);
    let server = start(cfg, &probe).await;

    let (mut stream, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    let started = std::time::Instant::now();
    assert_eq!(
        expect_close(&mut stream, Duration::from_secs(5)).await,
        Some(1001)
    );
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "closed too early: {:?}",
        started.elapsed()
    );
    // The handler is cancelled and the slot is free again.
    stream
        .write_all(&client_frame(0x8, &1000u16.to_be_bytes(), true))
        .await
        .unwrap();
    eventually("handler cancelled", T, || async { probe.cancelled() == 1 }).await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn close_reasons_are_cut_by_bytes_and_unsendable_codes_become_1011() {
    let probe = Arc::new(Probe::default());
    let mut app = App::new();
    install(&mut app, config()).unwrap();
    for (path, code, reason) in [
        ("/long", 4000_u16, "\u{e9}".repeat(100)),
        ("/ascii", 1000, "x".repeat(500)),
        ("/c1005", 1005, "no".to_owned()),
        ("/c1006", 1006, String::new()),
        ("/c1015", 1015, String::new()),
        ("/c999", 999, String::new()),
        ("/c2000", 2000, String::new()),
        ("/c5000", 5000, String::new()),
        ("/c3000", 3000, "iana".to_owned()),
    ] {
        app.get(
            path,
            upgrade_handler(&probe, move |socket: WebSocket, _probe: Arc<Probe>| {
                let reason = reason.clone();
                async move { socket.close(code, &reason).await }
            }),
        )
        .unwrap();
    }
    let server = TestServer::start(app).await.unwrap();
    let close_of = |path: &'static str| {
        let addr = server.addr();
        async move {
            let (mut stream, _) = raw_upgrade(addr, path, &[]).await;
            let (opcode, payload) = read_frame(&mut stream, T).await.unwrap();
            assert_eq!(opcode, 0x8, "{path}");
            payload
        }
    };

    let payload = close_of("/long").await;
    assert!(
        payload.len() <= 125,
        "control frame payload: {}",
        payload.len()
    );
    assert_eq!(close_code(&payload), Some(4000));
    let reason = std::str::from_utf8(&payload[2..]).expect("cut on a character boundary");
    assert_eq!(reason, "\u{e9}".repeat(61)); // 122 bytes: the 62nd character would end at 124

    let payload = close_of("/ascii").await;
    assert_eq!(payload.len(), 125);
    assert_eq!(close_code(&payload), Some(1000));

    for path in ["/c1005", "/c1006", "/c1015", "/c999", "/c2000", "/c5000"] {
        let payload = close_of(path).await;
        assert_eq!(close_code(&payload), Some(1011), "{path}");
    }
    let payload = close_of("/c3000").await;
    assert_eq!(close_code(&payload), Some(3000));
    assert_eq!(&payload[2..], b"iana");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_frames_and_messages_close_with_1009() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.max_message_bytes = 1024;
    cfg.websocket.max_frame_bytes = 1024;
    let server = start(cfg, &probe).await;

    // One frame over the limit.
    let (mut stream, head) = raw_upgrade(server.addr(), "/echo", &[]).await;
    assert_eq!(status_of(&head), 101);
    stream
        .write_all(&client_frame(0x2, &vec![1u8; 2000], true))
        .await
        .unwrap();
    assert_eq!(expect_close(&mut stream, T).await, Some(1009));
    assert!(closed_by_peer(&mut stream, T).await);

    // Fragments that each fit but add up past the message limit.
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    stream
        .write_all(&client_frame(0x2, &vec![1u8; 800], false))
        .await
        .unwrap();
    stream
        .write_all(&client_frame(0x0, &vec![1u8; 800], true))
        .await
        .unwrap();
    assert_eq!(expect_close(&mut stream, T).await, Some(1009));

    // A message exactly at the limit is fine.
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    stream
        .write_all(&client_frame(0x2, &vec![9u8; 1024], true))
        .await
        .unwrap();
    let (opcode, payload) = read_frame(&mut stream, T)
        .await
        .expect("echo of a message at the limit");
    assert_eq!((opcode, payload.len()), (0x2, 1024));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn protocol_violations_get_the_right_close_codes() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;

    // Text that is not UTF-8: 1007.
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    stream
        .write_all(&client_frame(0x1, &[0xff, 0xfe, 0xfd], true))
        .await
        .unwrap();
    assert_eq!(expect_close(&mut stream, T).await, Some(1007));

    // A client frame that is not masked: 1002.
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    stream.write_all(&unmasked_frame(0x1, b"hi")).await.unwrap();
    assert_eq!(expect_close(&mut stream, T).await, Some(1002));

    // A reserved opcode: 1002.
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    stream
        .write_all(&client_frame(0x3, b"x", true))
        .await
        .unwrap();
    assert_eq!(expect_close(&mut stream, T).await, Some(1002));

    // An oversized control frame (> 125 bytes): 1002.
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    stream
        .write_all(&client_frame(0x9, &[0u8; 200], true))
        .await
        .unwrap();
    assert_eq!(expect_close(&mut stream, T).await, Some(1002));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn pings_are_answered_and_control_frames_never_reach_the_handler() {
    let probe = Arc::new(Probe::default());
    let server = start(config(), &probe).await;
    let (mut stream, _) = raw_upgrade(server.addr(), "/echo", &[]).await;

    stream
        .write_all(&client_frame(0x9, b"are-you-there", true))
        .await
        .unwrap();
    let (opcode, payload) = read_frame(&mut stream, T).await.expect("pong");
    assert_eq!(opcode, 0xA);
    assert_eq!(payload, b"are-you-there");

    // An unsolicited pong is ignored; the echo that follows is the only data frame.
    stream
        .write_all(&client_frame(0xA, b"", true))
        .await
        .unwrap();
    stream
        .write_all(&client_frame(0x1, b"after", true))
        .await
        .unwrap();
    let (opcode, payload) = read_frame(&mut stream, T).await.expect("echo");
    assert_eq!((opcode, payload.as_slice()), (0x1, b"after".as_slice()));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_peer_that_ignores_pings_is_dropped_and_its_handler_cancelled() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.heartbeat_interval_ms = 100;
    cfg.websocket.pong_timeout_ms = 150;
    cfg.max_connections = 1;
    let server = start(cfg, &probe).await;

    let (mut stream, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    // The raw client sees the pings but never answers.
    let mut pings = 0;
    let started = std::time::Instant::now();
    while let Some((opcode, _)) = read_frame(&mut stream, Duration::from_secs(3)).await {
        if opcode == 0x9 {
            pings += 1;
        }
        if started.elapsed() > Duration::from_secs(4) {
            break;
        }
    }
    assert!(pings >= 1, "the server pinged");
    assert!(
        closed_by_peer(&mut stream, T).await,
        "the silent peer was dropped"
    );
    eventually("handler cancelled", T, || async { probe.cancelled() == 1 }).await;

    // The slot is back: the cap is 1 and a new connection works.
    let (_s, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101, "{head}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_responsive_client_survives_many_heartbeats() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.heartbeat_interval_ms = 100;
    cfg.websocket.pong_timeout_ms = 300;
    let server = start(cfg, &probe).await;
    let (mut client, _) = tokio_tungstenite::connect_async(ws_url(&server, "/echo"))
        .await
        .unwrap();

    // Reading is what lets the client library answer pings; ~15 heartbeat periods pass.
    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(200), client.next()).await {
            Err(_) | Ok(Some(Ok(Wire::Ping(_)))) => {}
            Ok(other) => panic!("unexpected: {other:?}"),
        }
    }
    client.send(Wire::text("still here")).await.unwrap();
    loop {
        match client.next().await.unwrap().unwrap() {
            Wire::Ping(_) => {}
            message => {
                assert_eq!(message, Wire::text("still here"));
                break;
            }
        }
    }
    assert_eq!(probe.cancelled(), 0);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn an_abrupt_disconnect_cancels_the_handler_and_frees_the_slot() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.max_connections = 1;
    let server = start(cfg, &probe).await;

    let (stream, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    eventually("handler started", T, || async { probe.started() == 1 }).await;
    drop(stream); // no close frame: the TCP connection just goes away
    eventually("handler cancelled", T, || async { probe.cancelled() == 1 }).await;
    eventually("slot freed", T, || async {
        let (_s, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
        status_of(&head) == 101
    })
    .await;
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_peer_that_never_reads_is_dropped_and_the_server_stays_healthy() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.send_timeout_ms = 300;
    cfg.websocket.send_queue = 2;
    cfg.websocket.max_message_bytes = 512 * 1024;
    cfg.websocket.max_frame_bytes = 512 * 1024;
    let mut app = App::new();
    install(&mut app, cfg).unwrap();
    app.get(
        "/flood",
        upgrade_handler(&probe, |socket: WebSocket, probe: Arc<Probe>| async move {
            let _guard = CancelGuard::new(&probe);
            let payload = bytes::Bytes::from(vec![0xABu8; 256 * 1024]);
            // Far more than any socket buffer holds: the peer must be cut off, not buffered for.
            for n in 0..4096 {
                if let Err(error) = socket.send(Message::Binary(payload.clone())).await {
                    probe.note(format!("send #{n} failed: {error:?}"));
                    return;
                }
            }
            probe.note("flood completed: the peer was never cut off");
        }),
    )
    .unwrap();
    app.get("/health", || async { "ok" }).unwrap();
    let server = TestServer::start(app).await.unwrap();

    let (mut stream, head) = raw_upgrade(server.addr(), "/flood", &[]).await;
    assert_eq!(status_of(&head), 101);
    // Do not read. The handler's sends must fail and the session end.
    // The session ends and the handler either sees its send fail or is cancelled mid-send; never "completed".
    eventually(
        "handler stopped producing",
        Duration::from_secs(20),
        || async { probe.cancelled() == 1 || !probe.notes().is_empty() },
    )
    .await;
    let notes = probe.notes();
    assert!(notes.iter().all(|n| n.contains("failed")), "{notes:?}");
    // The server stays responsive for everyone else.
    let health = server.get("/health").send().await.unwrap();
    assert_eq!(health.text(), "ok");
    // And the connection is torn down; draining it eventually ends in EOF/reset.
    assert!(closed_by_peer(&mut stream, Duration::from_secs(20)).await);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_handler_that_does_not_consume_gets_1008() {
    let probe = Arc::new(Probe::default());
    let mut app = App::new();
    install(&mut app, {
        let mut c = config();
        c.websocket.recv_queue = 1;
        c.websocket.send_timeout_ms = 200;
        c
    })
    .unwrap();
    app.get(
        "/stall",
        upgrade_handler(&probe, |socket: WebSocket, probe: Arc<Probe>| async move {
            let _guard = CancelGuard::new(&probe);
            let _keep_the_session_open = socket;
            std::future::pending::<()>().await; // never receives
        }),
    )
    .unwrap();
    let stalled = TestServer::start(app).await.unwrap();
    let (mut stream, head) = raw_upgrade(stalled.addr(), "/stall", &[]).await;
    assert_eq!(status_of(&head), 101);
    for n in 0..6 {
        stream
            .write_all(&client_frame(0x1, format!("m{n}").as_bytes(), true))
            .await
            .unwrap();
    }
    assert_eq!(expect_close(&mut stream, T).await, Some(1008));
    stalled.shutdown().await.unwrap();
}

#[tokio::test]
async fn graceful_shutdown_sends_1001_and_returns_promptly() {
    let probe = Arc::new(Probe::default());
    let mut cfg = config();
    cfg.websocket.close_timeout_ms = 300;
    let server = start(cfg, &probe).await;

    let (mut a, head) = raw_upgrade(server.addr(), "/idle", &[]).await;
    assert_eq!(status_of(&head), 101);
    let (mut b, _) = raw_upgrade(server.addr(), "/echo", &[]).await;
    eventually("both handlers running", T, || async {
        probe.started() == 2
    })
    .await;

    let started = std::time::Instant::now();
    server.app().shutdown();
    // Both peers are told the server is going away; neither answers the close handshake.
    assert_eq!(expect_close(&mut a, T).await, Some(1001));
    assert_eq!(expect_close(&mut b, T).await, Some(1001));
    server.shutdown().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );
    assert_eq!(
        probe.cancelled() + probe.finished.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "both handlers ended"
    );
}

#[tokio::test]
async fn a_handler_that_returns_closes_normally_and_close_codes_pass_through() {
    let probe = Arc::new(Probe::default());
    let mut app = App::new();
    install(&mut app, config()).unwrap();
    app.get(
        "/once",
        upgrade_handler(&probe, |socket: WebSocket, _probe: Arc<Probe>| async move {
            socket.send(Message::Text("bye".into())).await.unwrap();
        }),
    )
    .unwrap();
    app.get(
        "/custom",
        upgrade_handler(&probe, |socket: WebSocket, _probe: Arc<Probe>| async move {
            socket.close(4000, "custom reason").await;
        }),
    )
    .unwrap();
    let server = TestServer::start(app).await.unwrap();

    let (mut stream, _) = raw_upgrade(server.addr(), "/once", &[]).await;
    let (opcode, payload) = read_frame(&mut stream, T).await.unwrap();
    assert_eq!((opcode, payload.as_slice()), (0x1, b"bye".as_slice()));
    assert_eq!(expect_close(&mut stream, T).await, Some(1000));

    let (mut stream, _) = raw_upgrade(server.addr(), "/custom", &[]).await;
    let (opcode, payload) = read_frame(&mut stream, T).await.unwrap();
    assert_eq!(opcode, 0x8);
    assert_eq!(close_code(&payload), Some(4000));
    assert_eq!(&payload[2..], b"custom reason");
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

fn token(roles: &[&str]) -> String {
    JwtIssuer::new(
        SigningKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap(),
        "https://auth.example.test",
        &["steelwake-api"],
        Duration::from_secs(600),
        Duration::from_secs(3600),
    )
    .unwrap()
    .issue(&steelwake_auth::IssueRequest {
        subject: "user-1",
        roles,
        scopes: &[],
        ttl: None,
    })
    .unwrap()
    .token
}

#[tokio::test]
async fn authentication_and_authorisation_happen_before_the_upgrade() {
    let probe = Arc::new(Probe::default());
    let mut app = App::new();
    install_auth(&mut app, verifier(), TokenSource::bearer()).unwrap();
    install(&mut app, config()).unwrap();
    app.register(
        Module::new("live")
            .prefix("/live")
            .on_request(require(Access::authenticated().any_role(&["member"])))
            .get("/ws", upgrade_handler(&probe, echo)),
    )
    .unwrap();
    let server = TestServer::start(app).await.unwrap();

    let (_s, head) = raw_upgrade(server.addr(), "/live/ws", &[]).await;
    assert_eq!(status_of(&head), 401, "{head}");
    let (_s, head) = raw_upgrade(
        server.addr(),
        "/live/ws",
        &[("Authorization", "Bearer garbage")],
    )
    .await;
    assert_eq!(status_of(&head), 401, "{head}");
    let wrong_role = format!("Bearer {}", token(&["guest"]));
    let (_s, head) =
        raw_upgrade(server.addr(), "/live/ws", &[("Authorization", &wrong_role)]).await;
    assert_eq!(status_of(&head), 403, "{head}");
    assert_eq!(probe.started(), 0, "no handler ran for a rejected upgrade");

    let good = format!("Bearer {}", token(&["member"]));
    let mut request = ws_url(&server, "/live/ws").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", good.parse().unwrap());
    let (mut client, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(response.status(), 101);
    client.send(Wire::text("authed")).await.unwrap();
    assert_eq!(client.next().await.unwrap().unwrap(), Wire::text("authed"));
    server.shutdown().await.unwrap();
}
