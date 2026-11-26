//! The network server answers common requests through a short path (`fast.rs`); the in-process client always uses the
//! general pipeline. Both must produce the same response: status, every header (except the ones that differ per
//! request) and body, including for errors, `HEAD`, `OPTIONS`, 404 and 405.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use http::Method;
use steelwake_core::prelude::*;
use steelwake_core::{PeerAddr, RequestHead, Shutdown};
use steelwake_testing::{TestClient, TestResponse, TestServer};

/// `content-length` is added by Hyper on the socket for bodies the app did not size; it is compared for `HEAD`, where
/// the app sets it itself.
fn shape(response: &TestResponse, head: bool) -> (u16, BTreeMap<String, String>, Vec<u8>) {
    let headers = response
        .headers()
        .iter()
        // `date` changes with the clock. Requests carry a fixed request ID, so that it (and the problem bodies that
        // repeat it) can be compared too.
        .filter(|(name, _)| name.as_str() != "date" && (head || name.as_str() != "content-length"))
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or("<binary>").to_owned(),
            )
        })
        .collect();
    (
        response.status().as_u16(),
        headers,
        response.bytes().to_vec(),
    )
}

#[tokio::test]
async fn the_short_path_answers_exactly_like_the_general_pipeline() {
    let running = common::app().build().await.unwrap();
    let in_process = TestClient::new(&running);
    let server = TestServer::start(common::app()).await.unwrap();

    // (method, path, body)
    let cases: &[(Method, &str, &str)] = &[
        (Method::GET, "/", ""),
        (Method::GET, "/users", ""),
        (Method::GET, "/users/7", ""),
        (Method::GET, "/users/not-a-number", ""),
        (Method::GET, "/users/me", ""),
        (Method::GET, "/users/1/posts/2", ""),
        (Method::GET, "/files/a/b/c.txt", ""),
        (Method::POST, "/users", r#"{"name":"Ada"}"#),
        (Method::POST, "/users", r#"{"name":"#),
        (Method::POST, "/len", "twelve bytes"),
        (Method::GET, "/boom", ""),
        (Method::GET, "/conflict", ""),
        (Method::GET, "/trailing/", ""),
        (Method::HEAD, "/", ""),
        (Method::HEAD, "/explicit-head", ""),
        (Method::GET, "/explicit-head", ""),
        (Method::GET, "/missing", ""),
        (Method::DELETE, "/", ""),
        (Method::OPTIONS, "/users", ""),
        (Method::OPTIONS, "/missing", ""),
    ];
    for (method, path, body) in cases {
        let mut a = in_process
            .request(method.clone(), path)
            .header("x-request-id", "parity-1");
        let mut b = server
            .request(method.clone(), path)
            .header("x-request-id", "parity-1");
        if !body.is_empty() {
            a = a.header("content-type", "application/json").body(*body);
            b = b.header("content-type", "application/json").body(*body);
        }
        let (a, b) = (a.send().await.unwrap(), b.send().await.unwrap());
        let head = *method == Method::HEAD;
        assert_eq!(shape(&a, head), shape(&b, head), "{method} {path}");
    }

    // Without one, both generate a fresh 32-hex-digit ID.
    for response in [
        in_process.get("/").send().await.unwrap(),
        server.get("/").send().await.unwrap(),
        server.get("/missing").send().await.unwrap(),
    ] {
        assert!(
            response
                .header("x-request-id")
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())),
            "generated request ID"
        );
    }

    // A valid client-supplied request ID is echoed on both paths.
    for response in [
        in_process
            .get("/")
            .header("x-request-id", "client-id-1")
            .send()
            .await
            .unwrap(),
        server
            .get("/")
            .header("x-request-id", "client-id-1")
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(response.header("x-request-id"), Some("client-id-1"));
    }

    // A handler panic becomes the same sanitised 500 on both.
    let (a, b) = (
        in_process
            .get("/panic")
            .header("x-request-id", "parity-1")
            .send()
            .await
            .unwrap(),
        server
            .get("/panic")
            .header("x-request-id", "parity-1")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(a.status().as_u16(), 500);
    assert_eq!(shape(&a, false), shape(&b, false));

    server.shutdown().await.unwrap();
}

// ---- what handlers and hooks see in the request extensions ---------------------------------------------------------
//
// The network server does not build the extensions map for a request that never looks at it; it materialises the
// peer address and the shutdown signals on the first access. None of that may be observable.

/// A value some code puts into the extensions itself.
#[derive(Debug, Clone, Copy)]
struct Marker(u32);

/// What the connection entries and the map's contents look like from one place.
fn observe(head: &RequestHead) -> String {
    let extensions = head.extensions();
    let signals = match extensions.get::<Shutdown>().map(Shutdown::is_requested) {
        None => "absent",
        Some(false) => "live",
        Some(true) => "requested",
    };
    format!(
        "peer_loopback={} shutdown={signals} marker={:?} len={}",
        extensions
            .get::<PeerAddr>()
            .is_some_and(|peer| peer.0.ip().is_loopback()),
        extensions.get::<Marker>().map(|m| m.0),
        extensions.len(),
    )
}

const SOCKET: &str = "peer_loopback=true shutdown=live marker=None len=2";
const SOCKET_MARKED_7: &str = "peer_loopback=true shutdown=live marker=Some(7) len=3";
const SOCKET_MARKED_9: &str = "peer_loopback=true shutdown=live marker=Some(9) len=3";
// In process there is a test peer and no shutdown signals (there is no server to shut down).
const IN_PROCESS: &str = "peer_loopback=true shutdown=absent marker=None len=1";
const IN_PROCESS_MARKED_7: &str = "peer_loopback=true shutdown=absent marker=Some(7) len=2";
const IN_PROCESS_MARKED_9: &str = "peer_loopback=true shutdown=absent marker=Some(9) len=2";

fn extensions_app() -> App {
    let mut app = App::new();
    app.get("/seen", |ctx: Context| async move { observe(&ctx) })
        .unwrap();
    // Reads, writes, reads again: what was read is still there, the write is added to it and a later read sees both.
    app.get("/read-write-read", |mut ctx: Context| async move {
        let before = observe(&ctx);
        ctx.extensions_mut().insert(Marker(7));
        let after = observe(&ctx);
        let again = observe(&ctx);
        format!("{before} | {after} | {again}")
    })
    .unwrap();
    // Writes without having read first.
    app.get("/write-first", |mut ctx: Context| async move {
        ctx.extensions_mut().insert(Marker(9));
        observe(&ctx)
    })
    .unwrap();
    app
}

#[tokio::test]
async fn handlers_see_the_same_extensions_on_the_short_path_the_general_path_and_in_process() {
    let in_process = TestClient::new(&extensions_app().build().await.unwrap());
    // The short path: nothing but a handler.
    let fast = TestServer::start(extensions_app()).await.unwrap();
    // An `on_response` observer takes every request of the same app through the general pipeline.
    let mut general_app = extensions_app();
    general_app.on_response(|_| {});
    let general = TestServer::start(general_app).await.unwrap();

    let read_write_read = format!("{SOCKET} | {SOCKET_MARKED_7} | {SOCKET_MARKED_7}");
    for (name, server) in [("short path", &fast), ("general path", &general)] {
        for (path, expected) in [
            ("/seen", SOCKET),
            ("/read-write-read", read_write_read.as_str()),
            ("/write-first", SOCKET_MARKED_9),
        ] {
            let response = server.get(path).send().await.unwrap();
            assert_eq!(response.status().as_u16(), 200, "{name} {path}");
            assert_eq!(response.text(), expected, "{name} {path}");
        }
    }

    let read_write_read = format!("{IN_PROCESS} | {IN_PROCESS_MARKED_7} | {IN_PROCESS_MARKED_7}");
    for (path, expected) in [
        ("/seen", IN_PROCESS),
        ("/read-write-read", read_write_read.as_str()),
        ("/write-first", IN_PROCESS_MARKED_9),
    ] {
        assert_eq!(
            in_process.get(path).send().await.unwrap().text(),
            expected,
            "in process {path}"
        );
    }

    // An upgrade request carries an entry Hyper added itself: the connection entries are still there beside it, on
    // both paths.
    for (name, server) in [("short path", &fast), ("general path", &general)] {
        let text = server
            .get("/seen")
            .header("connection", "upgrade")
            .header("upgrade", "custom")
            .send()
            .await
            .unwrap()
            .text();
        assert!(
            text.starts_with("peer_loopback=true shutdown=live marker=None len="),
            "{name}: {text}"
        );
        assert_ne!(text, SOCKET, "{name}: Hyper's own entry is expected too");
    }

    fast.shutdown().await.unwrap();
    general.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_pre_parsing_hook_sees_the_connection_entries_and_may_add_to_them() {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let make = |seen: &Arc<Mutex<Vec<String>>>| {
        let seen = Arc::clone(seen);
        let mut app = App::new();
        app.get("/seen", |ctx: Context| async move { observe(&ctx) })
            .unwrap();
        // A parts-only hook keeps the short path; it reads the extensions and then writes to them.
        app.pre_parsing(move |mut req: HookRequest| {
            seen.lock().unwrap().push(observe(&req));
            req.extensions_mut().insert(Marker(7));
            std::future::ready(req.proceed())
        });
        app
    };
    let server = TestServer::start(make(&seen)).await.unwrap();
    let in_process = TestClient::new(&make(&seen).build().await.unwrap());

    assert_eq!(
        server.get("/seen").send().await.unwrap().text(),
        SOCKET_MARKED_7
    );
    assert_eq!(
        in_process.get("/seen").send().await.unwrap().text(),
        IN_PROCESS_MARKED_7
    );
    // The hook saw the connection's entries and nothing else before it added its own.
    assert_eq!(*seen.lock().unwrap(), [SOCKET, IN_PROCESS]);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn requests_that_reach_no_handler_are_answered_as_before_over_a_socket() {
    let server = TestServer::start(extensions_app()).await.unwrap();
    let missing = server.get("/missing").send().await.unwrap();
    assert_eq!(missing.status().as_u16(), 404);
    assert_eq!(
        missing.header("content-type"),
        Some("application/problem+json")
    );
    let wrong_method = server.post("/seen").send().await.unwrap();
    assert_eq!(wrong_method.status().as_u16(), 405);
    assert!(wrong_method.header("allow").is_some());
    let options = server
        .request(Method::OPTIONS, "/seen")
        .send()
        .await
        .unwrap();
    assert!(options.status().is_success(), "{}", options.status());
    server.shutdown().await.unwrap();
}
