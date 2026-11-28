//! HTTP/2 connection-level time limits: the client preface and first request, idle connections and connection age.
//!
//! The client is a hand-written frame reader over TLS: a real HTTP/2 client would hide exactly the behaviours that
//! matter here (silence, no request, ignoring the graceful shutdown).

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body::Frame;
use http_body_util::StreamBody;
use rustls::RootCertStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use steelwake_core::prelude::*;
use steelwake_core::{HttpBody, RunningApp, ServerConfig, TlsConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const HEADERS: u8 = 0x1;
const SETTINGS: u8 = 0x4;
const PING: u8 = 0x6;
const GOAWAY: u8 = 0x7;
const ACK: u8 = 0x1;
const END_STREAM: u8 = 0x1;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../../test-fixtures/tls/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn app(config: ServerConfig) -> App {
    let mut app = App::with_config(config);
    app.get("/hello", || async { "hello" }).unwrap();
    app.get("/stream", || async {
        let body = StreamBody::new(futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Ok::<_, std::io::Error>(Frame::data(Bytes::from_static(b"late")))
        }));
        Response::new(HttpBody::new(body))
    })
    .unwrap();
    app
}

struct Running {
    addr: SocketAddr,
    app: RunningApp,
    task: tokio::task::JoinHandle<Result<()>>,
}

async fn start(config: ServerConfig) -> Running {
    let tls = TlsConfig::from_pem(&fixture("server.pem"), &fixture("server.key")).unwrap();
    let running = app(config).build().await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = running.clone();
    let task = tokio::spawn(running.serve_tls(listener, tls));
    Running {
        addr,
        app: handle,
        task,
    }
}

impl Running {
    async fn stop(self) {
        self.app.shutdown();
        tokio::time::timeout(Duration::from_secs(10), self.task)
            .await
            .expect("drain in time")
            .unwrap()
            .unwrap();
    }
}

async fn connect(addr: SocketAddr) -> TlsStream<TcpStream> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&fixture("ca.pem")) {
        roots.add(cert.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = TcpStream::connect(addr).await.unwrap();
    let tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    tls
}

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut out = len.to_be_bytes()[1..].to_vec();
    out.push(kind);
    out.push(flags);
    out.extend_from_slice(&stream.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// `GET path` on `stream`: indexed `:method GET` and `:scheme https`, then literal `:path` (static table entry 4) and
/// `:authority` (entry 1).
fn get(stream: u32, path: &str) -> Vec<u8> {
    let mut block = vec![0x82, 0x87];
    block.push(0x04); // literal without indexing, name = :path
    block.push(u8::try_from(path.len()).unwrap());
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, 0x09]);
    block.extend_from_slice(b"localhost");
    frame(HEADERS, 0x4 | END_STREAM, stream, &block)
}

struct H2Frame {
    kind: u8,
    flags: u8,
    stream: u32,
}

/// The next frame, `None` when the connection ended (closed, reset or failed) or `within` ran out (`timed_out`).
async fn read_frame(
    tls: &mut TlsStream<TcpStream>,
    within: Duration,
    timed_out: &mut bool,
) -> Option<H2Frame> {
    let read = async {
        let mut head = [0u8; 9];
        tls.read_exact(&mut head).await.ok()?;
        let len = usize::from(head[0]) << 16 | usize::from(head[1]) << 8 | usize::from(head[2]);
        let mut payload = vec![0u8; len];
        tls.read_exact(&mut payload).await.ok()?;
        let stream = u32::from_be_bytes([head[5] & 0x7f, head[6], head[7], head[8]]);
        Some((
            H2Frame {
                kind: head[3],
                flags: head[4],
                stream,
            },
            payload,
        ))
    };
    match tokio::time::timeout(within, read).await {
        Ok(Some((frame, payload))) => {
            if frame.kind == PING && frame.flags & ACK == 0 {
                let _ = tls.write_all(&self::frame(PING, ACK, 0, &payload)).await;
            }
            if frame.kind == SETTINGS && frame.flags & ACK == 0 {
                let _ = tls.write_all(&self::frame(SETTINGS, ACK, 0, &[])).await;
            }
            Some(frame)
        }
        Ok(None) => None,
        Err(_elapsed) => {
            *timed_out = true;
            None
        }
    }
}

async fn open(tls: &mut TlsStream<TcpStream>) {
    tls.write_all(PREFACE).await.unwrap();
    tls.write_all(&frame(SETTINGS, 0, 0, &[])).await.unwrap();
}

/// Reads until the response on `stream` ends, panicking on a `GOAWAY` or a closed connection before that.
async fn response_on(tls: &mut TlsStream<TcpStream>, stream: u32) {
    loop {
        let mut timed_out = false;
        let frame = read_frame(tls, Duration::from_secs(5), &mut timed_out)
            .await
            .expect("the connection ended before the response");
        assert_ne!(frame.kind, GOAWAY, "unexpected GOAWAY");
        if frame.stream == stream && frame.flags & END_STREAM != 0 {
            return;
        }
    }
}

/// Reads until a `GOAWAY` arrives; returns when it did, or `None` if the connection ended or `within` ran out first.
async fn until_goaway(tls: &mut TlsStream<TcpStream>, within: Duration) -> Option<Instant> {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        let mut timed_out = false;
        let frame = read_frame(tls, left, &mut timed_out).await?;
        if frame.kind == GOAWAY {
            return Some(Instant::now());
        }
    }
}

/// Reads until the peer closes the connection; `true` if that happened within `within`.
async fn until_closed(tls: &mut TlsStream<TcpStream>, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        let mut timed_out = false;
        if read_frame(tls, left, &mut timed_out).await.is_none() {
            return !timed_out;
        }
    }
}

fn quick() -> ServerConfig {
    let mut config = ServerConfig::default();
    config.handler_deadline = Duration::from_secs(1);
    config
}

#[tokio::test]
async fn a_peer_that_never_sends_a_request_is_closed_at_the_first_stream_deadline() {
    let mut config = quick();
    config.http2_first_stream_timeout = Duration::from_millis(400);
    let server = start(config).await;

    // The preface and SETTINGS, then silence (PING acknowledgements and SETTINGS are not requests).
    let mut tls = connect(server.addr).await;
    open(&mut tls).await;
    let started = Instant::now();
    assert!(until_closed(&mut tls, Duration::from_secs(4)).await);
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(300),
        "closed too early: {waited:?}"
    );
    assert!(
        waited < Duration::from_secs(3),
        "closed too late: {waited:?}"
    );

    // Not even the preface.
    let mut silent = connect(server.addr).await;
    let started = Instant::now();
    assert!(until_closed(&mut silent, Duration::from_secs(4)).await);
    assert!(started.elapsed() < Duration::from_secs(3));

    // A peer that does send its request in time is served.
    let mut tls = connect(server.addr).await;
    open(&mut tls).await;
    tls.write_all(&get(1, "/hello")).await.unwrap();
    response_on(&mut tls, 1).await;
    drop(tls);
    server.stop().await;
}

#[tokio::test]
async fn an_idle_connection_is_ended_with_a_graceful_goaway() {
    let mut config = quick();
    config.http2_idle_timeout = Duration::from_millis(500);
    let server = start(config).await;

    let mut tls = connect(server.addr).await;
    open(&mut tls).await;
    tls.write_all(&get(1, "/hello")).await.unwrap();
    response_on(&mut tls, 1).await;
    let served = Instant::now();

    // Idle, and answering every PING: still not a reason to keep the connection.
    let goaway = until_goaway(&mut tls, Duration::from_secs(4))
        .await
        .expect("the idle connection gets a GOAWAY");
    let idle = goaway - served;
    assert!(
        idle >= Duration::from_millis(400),
        "GOAWAY too early: {idle:?}"
    );
    assert!(idle < Duration::from_secs(3), "GOAWAY too late: {idle:?}");
    assert!(until_closed(&mut tls, Duration::from_secs(4)).await);
    server.stop().await;
}

#[tokio::test]
async fn a_connection_that_keeps_requesting_is_not_idle() {
    let mut config = quick();
    config.http2_idle_timeout = Duration::from_millis(600);
    let server = start(config).await;

    let mut tls = connect(server.addr).await;
    open(&mut tls).await;
    for round in 0..6u32 {
        let id = 2 * round + 1;
        tls.write_all(&get(id, "/hello")).await.unwrap();
        response_on(&mut tls, id).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    drop(tls);
    server.stop().await;
}

#[tokio::test]
async fn a_streaming_response_is_not_an_idle_connection() {
    let mut config = quick();
    config.http2_idle_timeout = Duration::from_millis(400);
    let server = start(config).await;

    let mut tls = connect(server.addr).await;
    open(&mut tls).await;
    // The body arrives after 1.5 s, three times the idle timeout.
    tls.write_all(&get(1, "/stream")).await.unwrap();
    response_on(&mut tls, 1).await;
    // Only once it is finished does the idle clock start.
    assert!(
        until_goaway(&mut tls, Duration::from_secs(4))
            .await
            .is_some()
    );
    server.stop().await;
}

#[tokio::test]
async fn a_connection_is_ended_at_its_maximum_age_even_when_busy() {
    let mut config = quick();
    config.http2_max_connection_age = Duration::from_millis(800);
    let server = start(config).await;

    let mut tls = connect(server.addr).await;
    open(&mut tls).await;
    let started = Instant::now();
    let mut id = 1;
    let goaway = loop {
        tls.write_all(&get(id, "/hello")).await.unwrap();
        id += 2;
        let mut timed_out = false;
        let mut seen = None;
        // Drain what the server sends for 100 ms.
        while let Some(frame) =
            read_frame(&mut tls, Duration::from_millis(100), &mut timed_out).await
        {
            if frame.kind == GOAWAY {
                seen = Some(Instant::now());
                break;
            }
        }
        if let Some(at) = seen {
            break at;
        }
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "no GOAWAY from a busy connection"
        );
    };
    let age = goaway - started;
    assert!(
        age >= Duration::from_millis(700),
        "GOAWAY too early: {age:?}"
    );
    server.stop().await;
}
