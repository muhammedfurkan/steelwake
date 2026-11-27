//! The lean HTTP/1.1 loop (`h1.rs`) serves the common request itself and hands everything else to Hyper, together
//! with the bytes it has already read. These tests speak raw HTTP over a socket to check both halves and the seam
//! between them: keep-alive and pipelining, requests that arrive in pieces, every kind of request the loop must not
//! take, a handler whose response only Hyper can write (and that must still run exactly once), and the connection
//! lifecycle (idle timeout, graceful shutdown).

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body::Frame;
use http_body_util::StreamBody;
use steelwake_core::prelude::*;
use steelwake_core::{HttpBody, ServerConfig};
use steelwake_testing::TestServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// What a handler counts, so that a test can tell how often it ran.
#[derive(Default)]
struct Calls(AtomicUsize);

fn app(config: ServerConfig) -> App {
    let mut app = App::with_config(config);
    app.provide(Calls::default()).unwrap();
    app.get("/ping", || async { "pong" }).unwrap();
    app.get("/big", || async { "x".repeat(200 * 1024) })
        .unwrap();
    app.post("/len", |mut ctx: Context| async move {
        let bytes = ctx.bytes().await?;
        Ok::<_, AppError>(bytes.len().to_string())
    })
    .unwrap();
    app.get("/calls", |Service(calls): Service<Calls>| async move {
        calls.0.load(Ordering::SeqCst).to_string()
    })
    .unwrap();
    // A streamed body: only Hyper can write it, after the handler has already run.
    app.get("/stream", |Service(calls): Service<Calls>| async move {
        calls.0.fetch_add(1, Ordering::SeqCst);
        let chunks = ["a", "b", "c"]
            .into_iter()
            .map(|piece| Ok::<_, io::Error>(Frame::data(Bytes::from(piece))));
        Response::new(HttpBody::new(StreamBody::new(futures_util::stream::iter(
            chunks,
        ))))
    })
    .unwrap();
    // Reads headers, so the request's header map has to be built from the raw head.
    app.get("/headers", |ctx: Context| async move {
        let headers = ctx.headers();
        let mut names: Vec<String> = headers
            .iter()
            .map(|(name, value)| format!("{}={}", name, value.to_str().unwrap_or("?")))
            .collect();
        names.sort();
        names.join(";")
    })
    .unwrap();
    app.post(
        "/echo-json",
        |Body(value): Body<serde_json::Value>| async move { Json(value) },
    )
    .unwrap();
    app.get("/nap", || async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        "nap"
    })
    .unwrap();
    // A handler that waits, and tells when it is dropped.
    app.get("/slow", |Service(calls): Service<Calls>| async move {
        struct Dropped(Arc<Calls>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.0.fetch_add(100, Ordering::SeqCst);
            }
        }
        let _guard = Dropped(calls);
        tokio::time::sleep(Duration::from_secs(5)).await;
        "late"
    })
    .unwrap();
    // The handler asks for the connection to be closed.
    app.get("/close", || async {
        Response::text("bye").with_header(
            http::header::CONNECTION,
            http::HeaderValue::from_static("close"),
        )
    })
    .unwrap();
    app
}

struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// A socket and the bytes read from it and not yet parsed into an answer.
struct Client {
    stream: TcpStream,
    pending: Vec<u8>,
}

impl Client {
    async fn connect(server: &TestServer) -> Self {
        let stream = TcpStream::connect(server.addr()).await.unwrap();
        stream.set_nodelay(true).unwrap();
        Self {
            stream,
            pending: Vec::new(),
        }
    }

    async fn send(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).await.unwrap();
    }

    async fn more(&mut self) -> bool {
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            self.stream.read_buf(&mut self.pending),
        )
        .await
        .expect("the server answers within 5 s")
        .unwrap_or(0);
        read > 0
    }

    /// The next answer on the connection, or `None` if the server closed it first.
    async fn answer(&mut self) -> Option<Answer> {
        let head_end = loop {
            if let Some(at) = find(&self.pending, b"\r\n\r\n") {
                break at;
            }
            if !self.more().await {
                return None;
            }
        };
        let head = String::from_utf8(self.pending[..head_end].to_vec()).unwrap();
        self.pending.drain(..head_end + 4);
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers: Vec<(String, String)> = lines
            .map(|line| {
                let (name, value) = line.split_once(':').unwrap();
                (name.trim().to_owned(), value.trim().to_owned())
            })
            .collect();
        let mut answer = Answer {
            status,
            headers,
            body: Vec::new(),
        };
        let chunked = answer
            .header("transfer-encoding")
            .is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
        let length = answer.header("content-length").map(|v| v.parse().unwrap());
        if chunked {
            answer.body = self.chunked_body().await;
        } else if let Some(length) = length {
            while self.pending.len() < length {
                assert!(self.more().await, "connection closed inside a body");
            }
            answer.body = self.pending.drain(..length).collect();
        } else if answer.status != 204 && answer.status != 304 && answer.status >= 200 {
            while self.more().await {}
            answer.body = std::mem::take(&mut self.pending);
        }
        Some(answer)
    }

    async fn chunked_body(&mut self) -> Vec<u8> {
        let mut body = Vec::new();
        loop {
            let line_end = loop {
                if let Some(at) = find(&self.pending, b"\r\n") {
                    break at;
                }
                assert!(self.more().await, "connection closed inside chunks");
            };
            let size = usize::from_str_radix(
                std::str::from_utf8(&self.pending[..line_end])
                    .unwrap()
                    .trim(),
                16,
            )
            .unwrap();
            self.pending.drain(..line_end + 2);
            while self.pending.len() < size + 2 {
                assert!(self.more().await, "connection closed inside a chunk");
            }
            body.extend(self.pending.drain(..size));
            self.pending.drain(..2);
            if size == 0 {
                return body;
            }
        }
    }

    /// Whether the server closes the connection within `within` (everything still unread is discarded).
    async fn closed_within(&mut self, within: Duration) -> bool {
        let mut sink = [0u8; 1024];
        tokio::time::timeout(within, async {
            loop {
                match self.stream.read(&mut sink).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        })
        .await
        .is_ok()
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

const PING: &[u8] = b"GET /ping HTTP/1.1\r\nHost: t\r\n\r\n";

async fn start(config: ServerConfig) -> TestServer {
    TestServer::start(app(config)).await.unwrap()
}

#[tokio::test]
async fn cached_captures_and_misses_follow_the_current_target() {
    #[derive(serde::Deserialize)]
    struct Options {
        verbose: Option<bool>,
    }
    let mut app = App::new();
    app.get(
        "/u/{id}",
        |Path(id): Path<u64>, Query(q): Query<Options>| async move {
            format!("{id}:{}", q.verbose.unwrap_or(false))
        },
    )
    .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let mut client = Client::connect(&server).await;
    for (target, expected) in [
        ("/u/12?verbose=true", "12:true"),
        ("/u/12?verbose=true", "12:true"),
        ("/u/12?verbose=true", "12:true"),
        ("/u/12", "12:false"),
        ("/u/13?verbose=true", "13:true"),
        ("/u/%31%34", "14:false"),
    ] {
        client
            .send(format!("GET {target} HTTP/1.1\r\nHost: t\r\n\r\n").as_bytes())
            .await;
        let reply = client.answer().await.unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.text(), expected);
    }
    for id in ["one", "two", "three"] {
        client
            .send(
                format!("GET /absent HTTP/1.1\r\nHost: t\r\nX-Request-Id: {id}\r\n\r\n").as_bytes(),
            )
            .await;
        let reply = client.answer().await.unwrap();
        assert_eq!(reply.status, 404);
        assert_eq!(reply.header("x-request-id"), Some(id));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&reply.body).unwrap()["request_id"],
            id
        );
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_suspended_handler_observes_the_same_id_as_the_wire() {
    let mut app = App::new();
    app.get("/id", |ctx: Context| async move {
        tokio::task::yield_now().await;
        ctx.request_id().to_owned()
    })
    .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let mut client = Client::connect(&server).await;
    let mut ids = Vec::new();
    for supplied in [None, Some("client-id"), None] {
        let extra = supplied
            .map(|id| format!("x-request-id: {id}\r\n"))
            .unwrap_or_default();
        client
            .send(format!("GET /id HTTP/1.1\r\nHost: t\r\n{extra}\r\n").as_bytes())
            .await;
        let reply = client.answer().await.unwrap();
        let id = reply.header("x-request-id").unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.text(), id);
        if let Some(expected) = supplied {
            assert_eq!(id, expected);
        } else {
            assert_eq!(id.len(), 32);
        }
        ids.push(id.to_owned());
    }
    assert_ne!(ids[0], ids[2]);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn repeated_literal_route_reads_each_body_and_generates_a_new_id() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;
    let mut ids = std::collections::HashSet::new();
    for body in ["123", "456", "789"] {
        client.send(format!("POST /echo-json HTTP/1.1\r\nHost: t\r\nContent-Length: 3\r\nContent-Type: application/json\r\n\r\n{body}").as_bytes()).await;
        let reply = client.answer().await.unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.text(), body);
        assert!(ids.insert(reply.header("x-request-id").unwrap().to_owned()));
    }
    client
        .send(b"GET /echo-json HTTP/1.1\r\nHost: t\r\n\r\n")
        .await;
    assert_eq!(client.answer().await.unwrap().status, 405);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn keep_alive_pipelining_and_split_requests_are_answered_in_order() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;

    // One request, then three in one write.
    client.send(PING).await;
    let first = client.answer().await.unwrap();
    assert_eq!((first.status, first.text().as_str()), (200, "pong"));
    assert_eq!(first.header("content-length"), Some("4"));
    assert!(first.header("date").is_some_and(|d| d.ends_with(" GMT")));
    assert!(first.header("x-request-id").is_some());

    let mut burst = Vec::new();
    burst.extend_from_slice(PING);
    burst.extend_from_slice(b"GET /nope HTTP/1.1\r\nHost: t\r\n\r\n");
    burst.extend_from_slice(PING);
    client.send(&burst).await;
    let statuses: Vec<u16> = [
        client.answer().await.unwrap(),
        client.answer().await.unwrap(),
        client.answer().await.unwrap(),
    ]
    .iter()
    .map(|a| a.status)
    .collect();
    assert_eq!(statuses, [200, 404, 200]);

    // A request that arrives a few bytes at a time, with its body in a later segment.
    let request = b"POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: 11\r\n\r\nhello world";
    for piece in request.chunks(7) {
        client.send(piece).await;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let split = client.answer().await.unwrap();
    assert_eq!((split.status, split.text().as_str()), (200, "11"));

    // The connection is still usable, and large responses (written head and body apart) are intact.
    client.send(b"GET /big HTTP/1.1\r\nHost: t\r\n\r\n").await;
    let big = client.answer().await.unwrap();
    assert_eq!((big.status, big.body.len()), (200, 200 * 1024));
    client.send(PING).await;
    assert_eq!(client.answer().await.unwrap().text(), "pong");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn what_the_loop_does_not_take_is_still_served_by_hyper_on_the_same_connection() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;

    // A fast request first, then a chunked body (Hyper), then fast ones again on what is now Hyper's connection.
    client.send(PING).await;
    assert_eq!(client.answer().await.unwrap().text(), "pong");
    client
        .send(
            b"POST /len HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n",
        )
        .await;
    assert_eq!(client.answer().await.unwrap().text(), "5");
    client.send(PING).await;
    assert_eq!(client.answer().await.unwrap().text(), "pong");

    // A body above what the loop waits for, absolute-form, and `Expect: 100-continue` (the interim response is read
    // and skipped).
    let body = "z".repeat(100 * 1024);
    client
        .send(
            format!(
                "POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
    assert_eq!(client.answer().await.unwrap().text(), "102400");
    client
        .send(b"GET http://t/ping HTTP/1.1\r\nHost: t\r\n\r\n")
        .await;
    assert_eq!(client.answer().await.unwrap().text(), "pong");
    client
        .send(
            b"POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\nhi",
        )
        .await;
    let mut answer = client.answer().await.unwrap();
    if answer.status == 100 {
        answer = client.answer().await.unwrap();
    }
    assert_eq!((answer.status, answer.text().as_str()), (200, "2"));

    // HTTP/1.0 and `Connection: close` end the connection after the answer.
    for request in [
        &b"GET /ping HTTP/1.0\r\n\r\n"[..],
        b"GET /ping HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n",
        b"GET /close HTTP/1.1\r\nHost: t\r\n\r\n",
    ] {
        let mut once = Client::connect(&server).await;
        once.send(request).await;
        let answer = once.answer().await.unwrap();
        assert_eq!(answer.status, 200, "{}", String::from_utf8_lossy(request));
        assert!(
            once.closed_within(Duration::from_secs(2)).await,
            "{} must end the connection",
            String::from_utf8_lossy(request)
        );
    }
    // `Connection: keep-alive` is the default spelled out; the connection stays open.
    client
        .send(b"GET /ping HTTP/1.1\r\nHost: t\r\nConnection: keep-alive\r\n\r\n")
        .await;
    assert_eq!(client.answer().await.unwrap().text(), "pong");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_handler_whose_response_needs_hyper_runs_once_and_the_connection_goes_on() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;

    // The streamed response is written by Hyper; the request after it, pipelined in the same write, is answered too.
    let mut burst = Vec::new();
    burst.extend_from_slice(b"GET /stream HTTP/1.1\r\nHost: t\r\n\r\n");
    burst.extend_from_slice(PING);
    client.send(&burst).await;
    let streamed = client.answer().await.unwrap();
    assert_eq!((streamed.status, streamed.text().as_str()), (200, "abc"));
    assert_eq!(streamed.header("transfer-encoding"), Some("chunked"));
    assert_eq!(client.answer().await.unwrap().text(), "pong");

    // Exactly one call, even though the request was replayed through Hyper.
    client.send(b"GET /calls HTTP/1.1\r\nHost: t\r\n\r\n").await;
    assert_eq!(client.answer().await.unwrap().text(), "1");
    client
        .send(b"GET /stream HTTP/1.1\r\nHost: t\r\n\r\n")
        .await;
    assert_eq!(client.answer().await.unwrap().text(), "abc");
    client.send(b"GET /calls HTTP/1.1\r\nHost: t\r\n\r\n").await;
    assert_eq!(client.answer().await.unwrap().text(), "2");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn broken_requests_get_hyper_s_answers() {
    let server = start(ServerConfig::default()).await;
    for (request, expected) in [
        (&b"GET /ping HTTP/1.1\r\nBad Header\r\n\r\n"[..], 400),
        (
            b"GET /ping HTTP/1.1\r\nHost: t\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nx",
            400,
        ),
        (
            b"GET /ping HTTP/1.1\r\nHost: t\r\nContent-Length: abc\r\n\r\n",
            400,
        ),
        (b"GET /ping HTTP/9.9\r\nHost: t\r\n\r\n", 400),
        (b"\x00\x01\x02\r\n\r\n", 400),
    ] {
        let mut client = Client::connect(&server).await;
        client.send(request).await;
        let answer = client.answer().await.unwrap();
        assert_eq!(
            answer.status,
            expected,
            "{}",
            String::from_utf8_lossy(request)
        );
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn oversized_heads_and_bodies_keep_their_limits() {
    let mut config = ServerConfig::default();
    config.max_header_bytes = 8192;
    config.max_body_bytes = 1024;
    let server = start(config).await;

    let mut client = Client::connect(&server).await;
    client
        .send(
            format!(
                "GET /ping HTTP/1.1\r\nHost: t\r\nX-Big: {}\r\n\r\n",
                "a".repeat(12_000)
            )
            .as_bytes(),
        )
        .await;
    assert_eq!(client.answer().await.unwrap().status, 431);

    let mut client = Client::connect(&server).await;
    client
        .send(b"POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: 5000\r\n\r\n")
        .await;
    assert_eq!(client.answer().await.unwrap().status, 413);

    // Within the limits, on a fresh connection, nothing changed.
    let mut client = Client::connect(&server).await;
    client
        .send(b"POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: 1024\r\n\r\n")
        .await;
    client.send(&[b'x'; 1024]).await;
    assert_eq!(client.answer().await.unwrap().text(), "1024");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn idle_and_stalled_connections_are_closed_by_the_header_timeout() {
    let mut config = ServerConfig::default();
    config.header_read_timeout = Duration::from_millis(300);
    let server = start(config).await;

    // Idle after a request: closed when the timeout runs out, not before.
    let mut idle = Client::connect(&server).await;
    idle.send(PING).await;
    assert_eq!(idle.answer().await.unwrap().text(), "pong");
    let started = Instant::now();
    assert!(idle.closed_within(Duration::from_secs(3)).await);
    assert!(started.elapsed() >= Duration::from_millis(200));

    // A head that never ends, and a body that never arrives, are cut off too.
    for partial in [
        &b"GET /ping HTTP/1.1\r\nHost: t\r\nX-Slow: "[..],
        b"POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: 10\r\n\r\nabc",
    ] {
        let mut stalled = Client::connect(&server).await;
        stalled.send(partial).await;
        assert!(stalled.closed_within(Duration::from_secs(3)).await);
    }

    // Requests that keep arriving keep the connection alive well past one timeout period.
    let mut busy = Client::connect(&server).await;
    for _ in 0..6 {
        busy.send(PING).await;
        assert_eq!(busy.answer().await.unwrap().text(), "pong");
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn graceful_shutdown_closes_idle_connections_and_finishes_requests_in_flight() {
    let server = start(ServerConfig::default()).await;
    let mut idle = Client::connect(&server).await;
    idle.send(PING).await;
    assert_eq!(idle.answer().await.unwrap().text(), "pong");

    let started = Instant::now();
    let shutdown = tokio::spawn(server.shutdown());
    assert!(
        idle.closed_within(Duration::from_secs(5)).await,
        "an idle keep-alive connection must not hold the shutdown"
    );
    shutdown.await.unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn concurrent_connections_do_not_interfere() {
    let server = Arc::new(start(ServerConfig::default()).await);
    let mut tasks = Vec::new();
    for worker in 0..16 {
        let server = Arc::clone(&server);
        tasks.push(tokio::spawn(async move {
            let mut client = Client::connect(&server).await;
            for round in 0..50 {
                if (worker + round) % 5 == 0 {
                    let body = "q".repeat(round + 1);
                    client
                        .send(
                            format!(
                                "POST /len HTTP/1.1\r\nHost: t\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                    assert_eq!(
                        client.answer().await.unwrap().text(),
                        (round + 1).to_string()
                    );
                } else {
                    client.send(PING).await;
                    assert_eq!(client.answer().await.unwrap().text(), "pong");
                }
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    Arc::into_inner(server).unwrap().shutdown().await.unwrap();
}

#[tokio::test]
async fn a_client_that_disconnects_cancels_the_handler_it_was_waiting_for() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;
    client.send(b"GET /slow HTTP/1.1\r\nHost: t\r\n\r\n").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(client);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut probe = Client::connect(&server).await;
    probe.send(b"GET /calls HTTP/1.1\r\nHost: t\r\n\r\n").await;
    assert_eq!(
        probe.answer().await.unwrap().text(),
        "100",
        "the handler future must be dropped when the peer closes"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn requests_pipelined_while_a_handler_waits_are_not_lost() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;
    client.send(b"GET /nap HTTP/1.1\r\nHost: t\r\n\r\n").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Arrives while /nap is still running, in two pieces.
    client.send(&PING[..10]).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    client.send(&PING[10..]).await;
    assert_eq!(client.answer().await.unwrap().text(), "nap");
    assert_eq!(client.answer().await.unwrap().text(), "pong");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn headers_are_available_to_handlers_although_the_loop_never_built_the_map() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;
    client
        .send(
            b"GET /headers HTTP/1.1\r\nHost: t\r\nX-One: 1\r\nx-two: a\r\nX-Two: b\r\nX-Empty:\r\nAccept: */*\r\n\r\n",
        )
        .await;
    let answer = client.answer().await.unwrap();
    assert_eq!(
        answer.text(),
        "accept=*/*;host=t;x-empty=;x-one=1;x-two=a;x-two=b"
    );
    // The client's request ID is echoed, the generated one is a fresh 32 digits, and a bad one is replaced.
    client
        .send(b"GET /ping HTTP/1.1\r\nHost: t\r\nX-Request-Id: client-9\r\n\r\n")
        .await;
    assert_eq!(
        client.answer().await.unwrap().header("x-request-id"),
        Some("client-9")
    );
    client
        .send(b"GET /ping HTTP/1.1\r\nHost: t\r\nX-Request-Id: bad id!\r\n\r\n")
        .await;
    let generated = client.answer().await.unwrap();
    assert!(
        generated
            .header("x-request-id")
            .is_some_and(|id| id.len() == 32)
    );
    // 404 and a handler error carry it too, exactly once.
    client
        .send(b"GET /nope HTTP/1.1\r\nHost: t\r\nX-Request-Id: nf-1\r\n\r\n")
        .await;
    let not_found = client.answer().await.unwrap();
    assert_eq!(not_found.status, 404);
    assert_eq!(
        not_found
            .headers
            .iter()
            .filter(|(n, _)| n == "x-request-id")
            .count(),
        1
    );
    assert!(
        not_found.text().contains("nf-1"),
        "the problem document names the request"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn json_bodies_are_checked_against_the_content_type_and_length_without_the_header_map() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;
    let body = r#"{"a":[1,2]}"#;
    for (content_type, status) in [
        ("application/json", 200),
        ("Application/JSON; charset=utf-8", 200),
        ("application/vnd.api+json", 200),
        ("text/plain", 415),
    ] {
        client
            .send(
                format!(
                    "POST /echo-json HTTP/1.1\r\nHost: t\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await;
        assert_eq!(
            client.answer().await.unwrap().status,
            status,
            "{content_type}"
        );
    }
    // No content type at all.
    client
        .send(
            format!(
                "POST /echo-json HTTP/1.1\r\nHost: t\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await;
    assert_eq!(client.answer().await.unwrap().status, 415);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn buffered_single_body_obeys_the_json_limit_and_preserves_error_kinds() {
    let mut config = ServerConfig::default();
    config.max_json_bytes = 4;
    let mut app = App::with_config(config);
    app.post("/number", |Body(n): Body<u8>| async move { Json(n) })
        .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let mut client = Client::connect(&server).await;
    for (input, status) in [
        ("42", 200),
        ("!", 400),
        ("null", 422),
        ("  42 ", 413),
        ("7", 200),
    ] {
        client.send(format!("POST /number HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{input}", input.len()).as_bytes()).await;
        let reply = client.answer().await.unwrap();
        assert_eq!(reply.status, status, "{input}");
        if status == 200 {
            assert_eq!(reply.text(), input);
        } else {
            let problem: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(problem["status"], status);
            assert_eq!(problem["request_id"].as_str(), reply.header("x-request-id"));
        }
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn buffered_validation_stays_inside_the_panic_guard() {
    #[derive(serde::Deserialize)]
    struct Count(u8);

    impl steelwake_core::schema::Validate for Count {
        fn validate_at(
            &self,
            path: &mut steelwake_core::schema::FieldPath,
            issues: &mut Vec<steelwake_core::FieldIssue>,
        ) {
            match self.0 {
                0 => path.issue(issues, "zero", "A positive count is required.".to_owned()),
                13 => panic!("private validator failure"),
                _ => {}
            }
        }
    }

    let mut app = App::new();
    app.post(
        "/count",
        |ValidatedBody(n): ValidatedBody<Count>| async move { Json(n.0) },
    )
    .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let mut client = Client::connect(&server).await;
    for (value, status) in [("0", 422), ("13", 500), ("7", 200)] {
        client.send(format!("POST /count HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{value}", value.len()).as_bytes()).await;
        let reply = client.answer().await.unwrap();
        assert_eq!(reply.status, status);
        let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
        match status {
            422 => assert_eq!(body["errors"][0]["code"], "zero"),
            500 => assert!(!reply.text().contains("private validator failure")),
            _ => assert_eq!(body, 7),
        }
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn missing_route_wire_body_matches_the_public_problem_response() {
    let server = start(ServerConfig::default()).await;
    let mut client = Client::connect(&server).await;
    let longest_id = "x".repeat(128);
    for id in ["a", longest_id.as_str(), "new.id-2"] {
        client
            .send(
                format!("GET /missing HTTP/1.1\r\nHost: t\r\nX-Request-Id: {id}\r\n\r\n")
                    .as_bytes(),
            )
            .await;
        let actual = client.answer().await.unwrap();
        let expected = AppError::not_found("No route matches this path.")
            .into_problem_response(id)
            .into_body()
            .read_to_bytes(4096)
            .await
            .unwrap();
        assert_eq!(actual.status, 404);
        assert_eq!(actual.header("x-request-id"), Some(id));
        assert_eq!(
            actual.header("content-type"),
            Some("application/problem+json")
        );
        assert_eq!(actual.body.as_slice(), &expected[..]);
        assert_eq!(
            actual
                .header("content-length")
                .unwrap()
                .parse::<usize>()
                .unwrap(),
            expected.len()
        );
    }
    server.shutdown().await.unwrap();
}
