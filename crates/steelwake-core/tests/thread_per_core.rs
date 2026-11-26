//! `serve_thread_per_core`: connections are served by dedicated worker threads, and shutdown still drains and ends cleanly.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::time::Duration;

use steelwake_core::prelude::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn get(addr: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

fn body(response: &str) -> &str {
    response.split("\r\n\r\n").nth(1).unwrap_or("")
}

fn app() -> App {
    let mut app = App::new();
    app.get("/who", || async {
        std::thread::current().name().unwrap_or("").to_owned()
    })
    .unwrap();
    // A task spawned by a handler runs on the worker's own runtime.
    app.get("/spawned", || async {
        tokio::spawn(async { std::thread::current().name().unwrap_or("").to_owned() })
            .await
            .unwrap()
    })
    .unwrap();
    app
}

#[tokio::test]
async fn requests_run_on_the_workers_and_shutdown_is_clean() {
    let running = app().build().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(running.clone().serve_thread_per_core(listener, 3));

    let mut names = BTreeSet::new();
    for _ in 0..24 {
        let response = get(addr, "/who").await;
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        names.insert(body(&response).to_owned());
    }
    assert!(
        names.iter().all(|n| n.starts_with("steelwake-worker-")),
        "every request runs on a worker thread, got {names:?}"
    );
    assert_eq!(
        names.len(),
        3,
        "connections are dealt round robin over all workers"
    );

    let spawned = get(addr, "/spawned").await;
    assert!(
        body(&spawned).starts_with("steelwake-worker-"),
        "a task a handler spawns stays on the workers: {spawned}"
    );

    let missing = get(addr, "/nope").await;
    assert!(missing.starts_with("HTTP/1.1 404"), "{missing}");
    assert!(missing.to_lowercase().contains("x-request-id"));

    running.shutdown();
    let result = tokio::time::timeout(Duration::from_secs(10), serving)
        .await
        .expect("serve returns after shutdown")
        .unwrap();
    result.unwrap();
    // The port was released.
    TcpListener::bind(addr).await.unwrap();
}

#[tokio::test]
async fn zero_workers_is_an_error() {
    let running = app().build().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let err = running
        .serve_thread_per_core(listener, 0)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "SWK-E008");
}
