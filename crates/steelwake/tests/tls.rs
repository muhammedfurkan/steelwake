//! TLS with a local test CA, ALPN negotiation of HTTP/2 and HTTP/1.1, certificate verification, mutual TLS,
//! HTTP/2 abuse resistance and graceful shutdown over TLS. All over real loopback sockets.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::RootCertStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use steelwake::prelude::*;
use steelwake::{PeerAddr, RunningApp, TlsConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../../test-fixtures/tls/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn server_tls() -> TlsConfig {
    TlsConfig::from_pem(&fixture("server.pem"), &fixture("server.key")).unwrap()
}

fn app() -> App {
    let mut app = App::new();
    app.get("/hello", || async { "hello" }).unwrap();
    app.get("/peer", |ctx: Context| async move {
        ctx.extensions()
            .get::<PeerAddr>()
            .map(|p| p.0.ip().to_string())
            .unwrap_or_default()
    })
    .unwrap();
    app.get("/slow", || async {
        tokio::time::sleep(Duration::from_millis(400)).await;
        "slow done"
    })
    .unwrap();
    app.post("/echo", |body: Body<serde_json::Value>| async move {
        Json(body.0)
    })
    .unwrap();
    app
}

struct Running {
    addr: SocketAddr,
    app: RunningApp,
    task: tokio::task::JoinHandle<Result<()>>,
}

async fn start(app: App, tls: TlsConfig) -> Running {
    let running = app.build().await.unwrap();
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

fn roots(ca: &str) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(&fixture(ca)) {
        roots.add(cert.unwrap()).unwrap();
    }
    roots
}

struct Client {
    roots: RootCertStore,
    alpn: Vec<Vec<u8>>,
    name: &'static str,
    identity: Option<(&'static str, &'static str)>,
}

impl Client {
    fn trusting(ca: &str) -> Self {
        Self {
            roots: roots(ca),
            alpn: vec![b"h2".to_vec(), b"http/1.1".to_vec()],
            name: "localhost",
            identity: None,
        }
    }

    fn alpn(mut self, protocols: &[&[u8]]) -> Self {
        self.alpn = protocols.iter().map(|p| p.to_vec()).collect();
        self
    }

    fn server_name(mut self, name: &'static str) -> Self {
        self.name = name;
        self
    }

    fn identity(mut self, cert: &'static str, key: &'static str) -> Self {
        self.identity = Some((cert, key));
        self
    }

    fn connector(&self) -> TlsConnector {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let builder = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .unwrap()
            .with_root_certificates(self.roots.clone());
        let mut config = match self.identity {
            None => builder.with_no_client_auth(),
            Some((cert, key)) => {
                let certs = CertificateDer::pem_slice_iter(&fixture(cert))
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap();
                builder
                    .with_client_auth_cert(
                        certs,
                        PrivateKeyDer::from_pem_slice(&fixture(key)).unwrap(),
                    )
                    .unwrap()
            }
        };
        config.alpn_protocols = self.alpn.clone();
        TlsConnector::from(Arc::new(config))
    }

    /// Connects and completes the handshake. With TLS 1.3 a rejected client certificate only shows on first I/O.
    async fn connect(&self, addr: SocketAddr) -> std::io::Result<TlsStream<TcpStream>> {
        let tcp = TcpStream::connect(addr).await?;
        let name = ServerName::try_from(self.name).unwrap();
        self.connector().connect(name, tcp).await
    }
}

fn negotiated(stream: &TlsStream<TcpStream>) -> Option<String> {
    stream
        .get_ref()
        .1
        .alpn_protocol()
        .map(|p| String::from_utf8_lossy(p).into_owned())
}

/// One GET over whatever ALPN chose; returns (HTTP version, status, body).
async fn get(stream: TlsStream<TcpStream>, path: &str) -> (http::Version, u16, String) {
    let h2 = negotiated(&stream).as_deref() == Some("h2");
    let request = http::Request::get(path)
        .header("host", "localhost")
        .body(Full::new(Bytes::new()))
        .unwrap();
    let response = if h2 {
        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
                .await
                .unwrap();
        tokio::spawn(connection);
        sender.send_request(request).await.unwrap()
    } else {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(connection);
        sender.send_request(request).await.unwrap()
    };
    let version = response.version();
    let status = response.status().as_u16();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (version, status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn alpn_negotiates_http2_or_http11_and_both_serve_the_same_app() {
    let server = start(app(), server_tls()).await;

    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(
        negotiated(&stream).as_deref(),
        Some("h2"),
        "a client that offers h2 gets h2"
    );
    assert_eq!(
        get(stream, "/hello").await,
        (http::Version::HTTP_2, 200, "hello".to_owned())
    );

    let stream = Client::trusting("ca.pem")
        .alpn(&[b"http/1.1"])
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(negotiated(&stream).as_deref(), Some("http/1.1"));
    assert_eq!(
        get(stream, "/hello").await,
        (http::Version::HTTP_11, 200, "hello".to_owned())
    );

    // No ALPN at all falls back to HTTP/1.1.
    let stream = Client::trusting("ca.pem")
        .alpn(&[])
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(negotiated(&stream), None);
    assert_eq!(get(stream, "/hello").await.0, http::Version::HTTP_11);

    // The peer address is the real client over TLS too, and errors render the same problem document on both versions.
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(get(stream, "/peer").await.2, "127.0.0.1");
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    let (_, status, body) = get(stream, "/missing").await;
    assert_eq!(status, 404);
    assert!(body.contains("SWK-E120"), "{body}");
    server.stop().await;

    // HTTP/2 can be withheld: a client offering h2 is served HTTP/1.1.
    let server = start(app(), server_tls().http2(false)).await;
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(negotiated(&stream).as_deref(), Some("http/1.1"));
    assert_eq!(get(stream, "/hello").await.0, http::Version::HTTP_11);
    server.stop().await;
}

#[tokio::test]
async fn certificate_verification_is_never_relaxed() {
    // The client side of the test, with a real rustls verifier, must refuse these server certificates.
    for (cert, key, name, why) in [
        (
            "untrusted-server.pem",
            "untrusted-server.key",
            "localhost",
            "issued by a CA the client does not trust",
        ),
        (
            "wrong-host.pem",
            "wrong-host.key",
            "localhost",
            "valid chain but for another host name",
        ),
        (
            "expired-server.pem",
            "expired-server.key",
            "localhost",
            "expired in 2020",
        ),
    ] {
        let tls = TlsConfig::from_pem(&fixture(cert), &fixture(key)).unwrap();
        let server = start(app(), tls).await;
        let error = Client::trusting("ca.pem")
            .server_name(name)
            .connect(server.addr)
            .await
            .unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains("certificate") || text.contains("Cert") || text.contains("invalid"),
            "{why}: {text}"
        );
        server.stop().await;
    }
    // Control: the right certificate, right name, trusted CA works; the same CA but a wrong requested name does not.
    let server = start(app(), server_tls()).await;
    assert!(
        Client::trusting("ca.pem")
            .connect(server.addr)
            .await
            .is_ok()
    );
    assert!(
        Client::trusting("ca.pem")
            .server_name("other.example.test")
            .connect(server.addr)
            .await
            .is_err()
    );
    assert!(
        Client::trusting("other-ca.pem")
            .connect(server.addr)
            .await
            .is_err(),
        "a client that trusts another CA refuses it"
    );
    server.stop().await;
}

#[tokio::test]
async fn tls_configuration_is_validated_and_never_leaks_key_material() {
    let key_pem = String::from_utf8(fixture("server.key")).unwrap();
    let key_body: String = key_pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    let good = server_tls();
    let dump = format!("{good:?}");
    assert!(
        !dump.contains(&key_body[..20]) && dump.contains("[redacted]"),
        "{dump}"
    );

    let cases: Vec<(&str, Vec<u8>, Vec<u8>)> = vec![
        (
            "garbage chain",
            b"not a pem".to_vec(),
            fixture("server.key"),
        ),
        ("empty chain", Vec::new(), fixture("server.key")),
        (
            "garbage key",
            fixture("server.pem"),
            b"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n".to_vec(),
        ),
        ("no key", fixture("server.pem"), Vec::new()),
        (
            "key of another certificate",
            fixture("server.pem"),
            fixture("wrong-host.key"),
        ),
        (
            "certificate where the key should be",
            fixture("server.pem"),
            fixture("server.pem"),
        ),
        (
            "private key where the chain should be",
            fixture("server.key"),
            fixture("server.key"),
        ),
    ];
    for (label, chain, key) in cases {
        let error = TlsConfig::from_pem(&chain, &key).unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{label}");
        let text = format!("{error:?}");
        assert!(
            !text.contains(&key_body[..20]),
            "{label}: key material in the error"
        );
    }
    assert!(TlsConfig::from_pem_files("/no/such/cert.pem", "/no/such/key.pem").is_err());
    assert!(good.require_client_certificates(b"nothing").is_err());
}

#[tokio::test]
async fn plain_text_garbage_and_stalled_handshakes_only_cost_their_own_connection() {
    let server = start(
        app(),
        server_tls().handshake_timeout(Duration::from_millis(300)),
    )
    .await;

    // Plain HTTP on the TLS port gets no HTTP answer.
    let mut tcp = TcpStream::connect(server.addr).await.unwrap();
    tcp.write_all(b"GET /hello HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut buffer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), tcp.read_to_end(&mut buffer)).await;
    assert!(
        !String::from_utf8_lossy(&buffer).contains("hello"),
        "plain HTTP must not be served on a TLS port"
    );
    assert!(!buffer.starts_with(b"HTTP/1.1 200"));

    // Garbage and a client that connects and says nothing (the handshake timeout closes it).
    let mut tcp = TcpStream::connect(server.addr).await.unwrap();
    tcp.write_all(&[0x16, 0x03, 0x01, 0xff, 0xff, 1, 2, 3])
        .await
        .unwrap();
    let mut idle = TcpStream::connect(server.addr).await.unwrap();
    let started = Instant::now();
    let mut buffer = [0u8; 16];
    let read = tokio::time::timeout(Duration::from_secs(5), idle.read(&mut buffer))
        .await
        .expect("closed by the server");
    assert!(matches!(read, Ok(0) | Err(_)));
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );

    // And the server still serves proper clients.
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(get(stream, "/hello").await.1, 200);
    server.stop().await;
}

#[tokio::test]
async fn mutual_tls_requires_a_client_certificate_from_the_configured_ca() {
    let tls = server_tls()
        .require_client_certificates(&fixture("ca.pem"))
        .unwrap();
    let server = start(app(), tls).await;
    let ok = Client::trusting("ca.pem")
        .identity("client.pem", "client.key")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(get(ok, "/hello").await.1, 200);

    // Without a certificate, and with one from an untrusted CA: refused (with TLS 1.3 the alert arrives on first use).
    for client in [
        Client::trusting("ca.pem"),
        Client::trusting("ca.pem").identity("other-client.pem", "other-client.key"),
    ] {
        let outcome = async {
            let mut stream = client.connect(server.addr).await?;
            stream
                .write_all(b"GET /hello HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await?;
            let mut buffer = Vec::new();
            stream.read_to_end(&mut buffer).await?;
            Ok::<_, std::io::Error>(buffer)
        }
        .await;
        match outcome {
            Err(_) => {}
            Ok(buffer) => assert!(
                !String::from_utf8_lossy(&buffer).starts_with("HTTP/1.1 200"),
                "served without a valid client certificate"
            ),
        }
    }
    server.stop().await;
}

#[tokio::test]
async fn http2_multiplexes_streams_and_enforces_body_limits() {
    let server = start(app(), server_tls()).await;
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(negotiated(&stream).as_deref(), Some("h2"));
    let (mut sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .unwrap();
    tokio::spawn(connection);

    // 50 concurrent requests share one connection.
    let started = Instant::now();
    let mut calls = Vec::new();
    for _ in 0..50 {
        let request = http::Request::get("/slow")
            .body(Full::new(Bytes::new()))
            .unwrap();
        calls.push(sender.send_request(request));
    }
    for call in calls {
        let response = call.await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(
            response.into_body().collect().await.unwrap().to_bytes(),
            "slow done"
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "streams ran concurrently, not one after another: {:?}",
        started.elapsed()
    );

    // A JSON echo works and an oversized body is refused with the same 413 as over HTTP/1.1.
    let request = http::Request::post("/echo")
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from_static(br#"{"a":1}"#)))
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let big = Bytes::from(vec![b'x'; 2 * 1024 * 1024]);
    let request = http::Request::post("/echo")
        .header("content-type", "application/json")
        .body(Full::new(big))
        .unwrap();
    let response = sender.send_request(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 413);
    server.stop().await;
}

#[tokio::test]
async fn http2_rapid_reset_is_cut_off_with_goaway_and_the_server_stays_up() {
    let server = start(app(), server_tls()).await;
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(negotiated(&stream).as_deref(), Some("h2"));
    let (mut client, connection) = h2::client::handshake(stream).await.unwrap();
    let driver = tokio::spawn(connection);

    // CVE-2023-44487 shape: open a stream and reset it at once, as fast as possible, many times over.
    let mut refused_after = None;
    for i in 0..5000 {
        let ready = match client.ready().await {
            Ok(ready) => ready,
            Err(error) => {
                refused_after = Some((i, error.to_string()));
                break;
            }
        };
        client = ready;
        let request = http::Request::get("https://localhost/slow")
            .body(())
            .unwrap();
        match client.send_request(request, true) {
            Ok((_response, mut stream)) => stream.send_reset(h2::Reason::CANCEL),
            Err(error) => {
                refused_after = Some((i, error.to_string()));
                break;
            }
        }
    }
    let ended = tokio::time::timeout(Duration::from_secs(5), driver).await;
    let (count, reason) = refused_after
        .clone()
        .unwrap_or((5000, "never refused".into()));
    let outcome = match &ended {
        Err(_) => "still open".to_owned(),
        Ok(Err(join)) => format!("task failed: {join}"),
        Ok(Ok(Ok(()))) => "closed cleanly".to_owned(),
        Ok(Ok(Err(error))) => format!("closed with: {error}"),
    };
    eprintln!("rapid reset: client loop stopped after {count} ({reason}); connection: {outcome}");
    assert!(
        refused_after.is_some() || matches!(ended, Ok(Ok(Err(_)))),
        "5000 immediate resets must be answered with GOAWAY / a protocol error, not absorbed silently: {outcome}"
    );
    if let Ok(Ok(Err(error))) = &ended {
        assert!(
            error.is_go_away()
                || error.reason() == Some(h2::Reason::ENHANCE_YOUR_CALM)
                || error.is_io(),
            "unexpected failure: {error}"
        );
    }
    // The process is fine and a normal client is served at once.
    let stream = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    assert_eq!(
        get(stream, "/hello").await,
        (http::Version::HTTP_2, 200, "hello".to_owned())
    );
    server.stop().await;
}

#[tokio::test]
async fn shutdown_drains_in_flight_http2_and_http11_requests_over_tls() {
    let server = start(app(), server_tls()).await;
    let h2 = Client::trusting("ca.pem")
        .connect(server.addr)
        .await
        .unwrap();
    let h1 = Client::trusting("ca.pem")
        .alpn(&[b"http/1.1"])
        .connect(server.addr)
        .await
        .unwrap();
    let calls = tokio::spawn(async move { tokio::join!(get(h2, "/slow"), get(h1, "/slow")) });
    tokio::time::sleep(Duration::from_millis(150)).await; // both requests are running
    let addr = server.addr;
    let started = Instant::now();
    server.app.shutdown();
    let ((_, s2, b2), (_, s1, b1)) = calls.await.unwrap();
    assert_eq!(
        (s2, b2.as_str()),
        (200, "slow done"),
        "the HTTP/2 request finished during the drain"
    );
    assert_eq!(
        (s1, b1.as_str()),
        (200, "slow done"),
        "the HTTP/1.1 request finished during the drain"
    );
    tokio::time::timeout(Duration::from_secs(10), server.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    // The port is released: new connections are refused.
    assert!(TcpStream::connect(addr).await.is_err());
}
