//! A streamed request body that stops arriving must not hold an in-flight slot until the handler deadline.
//!
//! Bodies of up to 32 KiB are read together with the head under the header deadline; larger and chunked bodies are
//! streamed, and `body_read_timeout` bounds how long the peer may leave them idle.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::time::{Duration, Instant};

use steelwake_core::ServerConfig;
use steelwake_core::prelude::*;
use steelwake_testing::TestServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn app(body_read_timeout: Duration, hooked: bool) -> App {
    let mut config = ServerConfig::default();
    config.max_in_flight = 1;
    config.body_read_timeout = body_read_timeout;
    let mut app = App::with_config(config);
    if hooked {
        // A hook keeps requests off the short path: they take the general pipeline.
        app.on_request(|req: HookRequest| std::future::ready(req.proceed()));
    }
    app.post("/read", |mut ctx: Context| async move {
        Ok::<_, AppError>(ctx.bytes().await?.len().to_string())
    })
    .unwrap();
    app.get("/ping", || async { "pong" }).unwrap();
    app
}

fn status_line(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

const PING: &[u8] = b"GET /ping HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";

async fn read_until_close(stream: &mut TcpStream, within: Duration) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = tokio::time::timeout(within, stream.read_to_end(&mut out)).await;
    out
}

async fn stalled_upload_releases_its_slot(head: &[u8], hooked: bool) {
    let server = TestServer::start(app(Duration::from_millis(400), hooked))
        .await
        .unwrap();
    let mut stalled = TcpStream::connect(server.addr()).await.unwrap();
    stalled.write_all(head).await.unwrap();

    // The premise: the stalled upload holds the only slot, so everything else is shed.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let shed = server.raw(PING, Duration::from_secs(2)).await.unwrap();
    assert!(
        status_line(&shed).contains("503"),
        "the slot should be held: {}",
        status_line(&shed)
    );

    let started = Instant::now();
    let out = read_until_close(&mut stalled, Duration::from_secs(5)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.starts_with("HTTP/1.1 408"), "got: {text}");
    assert!(text.contains("SWK-E106"), "got: {text}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the body timeout, not the handler deadline, must end the request"
    );

    let ok = server.raw(PING, Duration::from_secs(2)).await.unwrap();
    assert!(status_line(&ok).contains("200"), "{}", status_line(&ok));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_stalled_content_length_upload_releases_its_in_flight_slot() {
    stalled_upload_releases_its_slot(
        b"POST /read HTTP/1.1\r\nHost: x\r\nContent-Length: 40000\r\n\r\nX",
        false,
    )
    .await;
}

#[tokio::test]
async fn a_stalled_upload_is_released_on_the_general_pipeline_too() {
    stalled_upload_releases_its_slot(
        b"POST /read HTTP/1.1\r\nHost: x\r\nContent-Length: 40000\r\n\r\nX",
        true,
    )
    .await;
}

#[tokio::test]
async fn a_stalled_chunked_upload_releases_its_in_flight_slot() {
    stalled_upload_releases_its_slot(
        b"POST /read HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
        false,
    )
    .await;
}

#[tokio::test]
async fn an_upload_that_keeps_making_progress_is_not_cut_off() {
    let server = TestServer::start(app(Duration::from_millis(400), false))
        .await
        .unwrap();
    let mut stream = TcpStream::connect(server.addr()).await.unwrap();
    stream
        .write_all(
            b"POST /read HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 40000\r\n\r\n",
        )
        .await
        .unwrap();
    // 600 ms in total, more than the timeout, but never 400 ms without bytes.
    for _ in 0..5 {
        stream.write_all(&[b'a'; 8000]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let out = read_until_close(&mut stream, Duration::from_secs(5)).await;
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.starts_with("HTTP/1.1 200"), "got: {text}");
    assert!(text.ends_with("40000"), "got: {text}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn small_bodies_are_untouched_by_the_body_timeout() {
    // Fully pre-read by the connection loop: the body timeout is not involved at all.
    let server = TestServer::start(app(Duration::from_millis(50), false))
        .await
        .unwrap();
    let out = server
        .raw(
            b"POST /read HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 5\r\n\r\nhello",
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.starts_with("HTTP/1.1 200"), "got: {text}");
    server.shutdown().await.unwrap();
}
