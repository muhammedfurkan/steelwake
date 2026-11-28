//! Real-socket lifecycle: binding, concurrency, timeouts, graceful shutdown, framing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use steelwake_core::ServerConfig;
use steelwake_core::prelude::*;
use steelwake_testing::TestServer;
use tokio::net::TcpListener;
use tokio::sync::Notify;

fn status_line(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned()
}

#[tokio::test]
async fn bind_failure_is_a_startup_error_with_stable_code() {
    let occupied = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = occupied.local_addr().unwrap();
    let mut app = App::new();
    app.get("/", || async { "x" }).unwrap();
    let err = app.listen(addr).await.unwrap_err();
    assert_eq!(err.code(), "SWK-E005");
    assert!(err.detail().contains(&addr.to_string()));
}

#[tokio::test]
async fn many_simultaneous_connections_are_served() {
    let server = Arc::new(TestServer::start(common::app()).await.unwrap());
    let mut tasks = Vec::new();
    for i in 0..64 {
        let server = Arc::clone(&server);
        tasks.push(tokio::spawn(async move {
            let res = server.get(&format!("/tuple/n/{i}")).send().await.unwrap();
            assert_eq!(res.text(), format!("n:{i}"));
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    Arc::try_unwrap(server)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
}

#[tokio::test]
async fn slow_header_connections_are_closed_by_the_read_timeout() {
    let mut config = ServerConfig::default();
    config.header_read_timeout = Duration::from_millis(300);
    let mut app = App::with_config(config);
    app.get("/", || async { "x" }).unwrap();
    let server = TestServer::start(app).await.unwrap();

    let started = Instant::now();
    // Headers never finish: no terminating blank line.
    let out = server
        .raw(
            b"GET / HTTP/1.1\r\nHost: localhost\r\nX-Slow: ",
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "server must close the stalled connection"
    );
    // Either a 408 or a plain close is acceptable; a 200 would mean the request was served.
    assert!(!String::from_utf8_lossy(&out).contains("200 OK"));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_headers_are_rejected() {
    let server = TestServer::start(common::app()).await.unwrap();
    let request = format!(
        "GET / HTTP/1.1\r\nHost: localhost\r\nX-Big: {}\r\n\r\n",
        "a".repeat(100 * 1024)
    );
    let out = server
        .raw(request.as_bytes(), Duration::from_secs(3))
        .await
        .unwrap();
    let line = status_line(&out);
    assert!(line.contains("431"), "expected 431, got: {line}");
    assert!(!line.contains("200"), "oversized head must not be served");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn ambiguous_framing_never_reaches_the_handler() {
    let hits = Arc::new(AtomicUsize::new(0));
    let mut app = App::new();
    let counter = Arc::clone(&hits);
    app.post("/count", move || {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            "counted"
        }
    })
    .unwrap();
    app.post("/read", |mut ctx: Context| async move {
        Ok::<_, AppError>(ctx.bytes().await?.len().to_string())
    })
    .unwrap();
    let server = TestServer::start(app).await.unwrap();

    // Conflicting Content-Length values.
    let out = server
        .raw(b"POST /count HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello!", Duration::from_secs(3))
        .await
        .unwrap();
    assert!(
        status_line(&out).contains("400"),
        "got: {}",
        status_line(&out)
    );

    // Garbage request line.
    let out = server
        .raw(b"NOT A REQUEST\r\n\r\n", Duration::from_secs(3))
        .await
        .unwrap();
    assert!(
        status_line(&out).contains("400"),
        "got: {}",
        status_line(&out)
    );

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no malformed request may invoke the handler"
    );

    // Invalid chunk size: the handler runs only when it reads the body, and then sees a clean 400.
    let out = server
        .raw(b"POST /read HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\nZZ\r\nhi\r\n0\r\n\r\n", Duration::from_secs(3))
        .await
        .unwrap();
    assert!(
        status_line(&out).contains("400"),
        "got: {}",
        status_line(&out)
    );
    assert!(String::from_utf8_lossy(&out).contains("SWK-E105"));

    // Transfer-Encoding wins over Content-Length (RFC 9112 6.3): exactly the 5 chunked bytes are read.
    let out = server
        .raw(b"POST /read HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n", Duration::from_secs(3))
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(status_line(&out).contains("200"), "got: {text}");
    assert!(text.ends_with('5'), "got: {text}");

    server.shutdown().await.unwrap();
}

struct Gate {
    entered: Notify,
    release: Notify,
}

fn gated_app(gate: &Arc<Gate>, config: ServerConfig) -> App {
    async fn hold(Service(gate): Service<Gate>) -> &'static str {
        gate.entered.notify_one();
        gate.release.notified().await;
        "finished"
    }
    let mut app = App::with_config(config);
    app.provide_arc(Arc::clone(gate)).unwrap();
    app.get("/hold", hold).unwrap();
    app.get("/ping", || async { "pong" }).unwrap();
    app
}

#[tokio::test]
async fn graceful_shutdown_drains_in_flight_and_releases_the_port_first() {
    let gate = Arc::new(Gate {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let server = TestServer::start(gated_app(&gate, ServerConfig::default()))
        .await
        .unwrap();
    let addr: SocketAddr = server.addr();

    let in_flight = {
        let request = server.get("/hold");
        tokio::spawn(async move { request.send().await })
    };
    gate.entered.notified().await;

    server.app().shutdown();
    // The listener is dropped as soon as shutdown is signalled: the port can be rebound
    // even though a request is still draining.
    let mut rebound = None;
    for _ in 0..100 {
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                rebound = Some(listener);
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
        }
    }
    assert!(rebound.is_some(), "port must be released while draining");
    drop(rebound);

    gate.release.notify_one();
    let res = in_flight.await.unwrap().unwrap();
    assert_eq!(
        res.text(),
        "finished",
        "in-flight request must complete during drain"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_deadline_cancels_stuck_requests_and_serve_returns() {
    let gate = Arc::new(Gate {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let mut config = ServerConfig::default();
    config.shutdown_deadline = Duration::from_millis(200);
    let server = TestServer::start(gated_app(&gate, config)).await.unwrap();

    let stuck = {
        let request = server.get("/hold");
        tokio::spawn(async move { request.send().await })
    };
    gate.entered.notified().await;

    let started = Instant::now();
    server.shutdown().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown must be bounded by the deadline"
    );
    // The client sees the connection drop; a cancelled request is never a success.
    assert!(stuck.await.unwrap().is_err());
}

#[tokio::test]
async fn new_connections_are_refused_after_shutdown() {
    let server = TestServer::start(common::app()).await.unwrap();
    let addr = server.addr();
    assert_eq!(
        server.get("/").send().await.unwrap().status(),
        StatusCode::OK
    );
    server.shutdown().await.unwrap();
    assert!(
        tokio::net::TcpStream::connect(addr).await.is_err(),
        "port must be released after serve returns"
    );
}

#[tokio::test]
async fn invalid_config_fails_before_listening() {
    for mutate in [
        (|c: &mut ServerConfig| c.max_body_bytes = 0) as fn(&mut ServerConfig),
        |c| c.max_in_flight = 0,
        |c| c.max_header_bytes = 100,
        |c| c.handler_deadline = Duration::ZERO,
        |c| c.header_read_timeout = Duration::ZERO,
        |c| c.shutdown_deadline = Duration::ZERO,
        |c| c.max_connections = 0,
        |c| c.max_json_bytes = 0,
        |c| c.body_read_timeout = Duration::ZERO,
        |c| c.max_connections = usize::MAX,
        |c| c.max_in_flight = usize::MAX,
        |c| c.header_read_timeout = Duration::MAX,
        |c| c.http2_idle_timeout = Duration::from_secs(25 * 60 * 60),
    ] {
        let mut config = ServerConfig::default();
        mutate(&mut config);
        let mut app = App::with_config(config);
        app.get("/", || async { "x" }).unwrap();
        let err = app.build().await.unwrap_err();
        assert_eq!(err.code(), "SWK-E004");
    }
}
