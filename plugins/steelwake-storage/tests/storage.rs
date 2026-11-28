//! The S3 adapter against a real, disposable S3-compatible server (`rclone serve s3`, which verifies `SigV4` signatures) and
//! against fault-injecting proxies in front of it. These tests fail, they do not skip, when `rclone` is missing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::{StreamExt, stream};
use sha2::{Digest, Sha256};
use steelwake_core::{App, AppError, Service};
use steelwake_storage::testing::{ACCESS_KEY, SECRET_KEY, TestS3, TestS3Tls};
use steelwake_storage::{Storage, StorageConfig, UploadOptions, validate_key};
use steelwake_testing::TestClient;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing_subscriber::fmt::MakeWriter;

fn config(server: &TestS3) -> StorageConfig {
    let mut config = StorageConfig::new(server.bucket(), ACCESS_KEY, SECRET_KEY)
        .with_endpoint(server.endpoint());
    config.connect_timeout_ms = 1_000;
    config.request_timeout_ms = 10_000;
    config.max_retries = 1;
    config.retry_timeout_ms = 3_000;
    config
}

fn server() -> TestS3 {
    TestS3::start("test-bucket")
        .expect("rclone is required: put it on PATH or set STEELWAKE_RCLONE")
}

fn storage(server: &TestS3) -> Storage {
    Storage::connect(&config(server)).unwrap()
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Deterministic, non-repeating-looking content of `len` bytes.
fn pattern(len: usize) -> Vec<u8> {
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state & 0xff) as u8
        })
        .collect()
}

// ---- log capture (one global subscriber per test binary, see the telemetry tests for why) ----------------------------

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
fn capture() -> Capture {
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let sink = Capture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(sink.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("no other global subscriber in this binary");
            sink
        })
        .clone()
}

// ---- a fault-injecting TCP/HTTP proxy ---------------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Mode {
    /// Answer the first `n` connections with `status`, then forward.
    FailFirst(usize, u16),
    /// Answer every connection with `status`.
    Always(u16),
    /// Accept and never answer.
    Blackhole,
}

struct Proxy {
    port: u16,
    connections: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 4096];
    let (head_end, length) = loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..pos]).to_ascii_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            break (pos + 4, length);
        }
    };
    while data.len() < head_end + length {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    Ok(())
}

async fn proxy(target_port: u16, mode: Mode) -> Proxy {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&connections);
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                return;
            };
            let n = counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let fail = match mode {
                    Mode::FailFirst(k, status) if n < k => Some(status),
                    Mode::Always(status) => Some(status),
                    Mode::Blackhole => {
                        tokio::time::sleep(Duration::from_secs(3600)).await;
                        return;
                    }
                    Mode::FailFirst(..) => None,
                };
                if let Some(status) = fail {
                    let _ = read_request(&mut client).await;
                    let reply = format!(
                        "HTTP/1.1 {status} Injected\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    let _ = client.write_all(reply.as_bytes()).await;
                    let _ = client.shutdown().await;
                    return;
                }
                if let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", target_port)).await {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
            });
        }
    });
    Proxy {
        port,
        connections,
        task,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Pure checks
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn keys_are_validated_before_anything_else() {
    for good in [
        "a",
        "avatars/2024/u-42.png",
        "reports/Ünï cødé 2024.txt",
        "emoji/😀.txt",
        "with spaces/and.dots.in.names/file.tar.gz",
        &"k".repeat(1024),
        "a/b/c/d/e/f",
        ".hidden",
        "..double-dot-prefix-is-fine-inside-a-name",
    ] {
        validate_key(good).unwrap_or_else(|e| panic!("{good:?} rejected: {e}"));
    }
    for bad in [
        "",
        "/leading",
        "trailing/",
        "a//b",
        "a/./b",
        "a/../b",
        "..",
        ".",
        "../etc/passwd",
        "a/..",
        "back\\slash",
        "nul\0byte",
        "new\nline",
        "tab\there",
        "del\u{7f}",
        "c1\u{85}control",
        "percent%2e%2e",
        "hash#fragment",
        "query?x=1",
        "star*",
        "pipe|",
        "angle<>",
        "brace{x}",
        "bracket[0]",
        "quote\"",
        "caret^",
        "tilde~",
        &"k".repeat(1025),
    ] {
        let error = validate_key(bad).expect_err(bad);
        assert_eq!(error.status().as_u16(), 400, "{bad:?}");
        assert_eq!(error.code(), "SWKST-001");
    }
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of invalid configurations checked in a single loop; splitting it would scatter the table"
)]
fn configuration_is_validated_and_secrets_are_redacted() {
    type Mutation = Box<dyn Fn(&mut StorageConfig)>;

    let ok = || StorageConfig::new("my-bucket", "AKIA-CANARY-ID", "canary-secret-key");
    assert!(ok().validate().is_ok());
    let debug = format!("{:?}", ok().with_endpoint("https://s3.example.com"));
    assert!(
        !debug.contains("AKIA-CANARY-ID") && !debug.contains("canary-secret-key"),
        "{debug}"
    );
    assert!(debug.contains("REDACTED"));

    let cases: Vec<(&str, Mutation)> = vec![
        ("storage.bucket", Box::new(|c| c.bucket = "AB".into())),
        (
            "storage.bucket",
            Box::new(|c| c.bucket = "Upper-Case".into()),
        ),
        ("storage.bucket", Box::new(|c| c.bucket = "-leading".into())),
        ("storage.bucket", Box::new(|c| c.bucket = "a..b".into())),
        ("storage.region", Box::new(|c| c.region = String::new())),
        ("storage.region", Box::new(|c| c.region = "US East".into())),
        (
            "storage.access_key_id",
            Box::new(|c| c.access_key_id = steelwake_core::Secret::new("has space".into())),
        ),
        (
            "storage.secret_access_key",
            Box::new(|c| c.secret_access_key = steelwake_core::Secret::new(String::new())),
        ),
        (
            "storage.endpoint",
            Box::new(|c| c.endpoint = Some("http://storage.example.com".into())),
        ),
        (
            "storage.endpoint",
            Box::new(|c| c.endpoint = Some("ftp://storage.example.com".into())),
        ),
        (
            "storage.endpoint",
            Box::new(|c| c.endpoint = Some("https://user:pass@storage.example.com".into())),
        ),
        (
            "storage.endpoint",
            Box::new(|c| c.endpoint = Some("https://storage.example.com/?x=1".into())),
        ),
        (
            "storage.endpoint",
            Box::new(|c| c.endpoint = Some("not a url".into())),
        ),
        (
            "storage.key_prefix",
            Box::new(|c| c.key_prefix = Some("../x".into())),
        ),
        (
            "storage.key_prefix",
            Box::new(|c| c.key_prefix = Some("trailing/".into())),
        ),
        (
            "storage.max_object_bytes",
            Box::new(|c| c.max_object_bytes = 0),
        ),
        (
            "storage.max_object_bytes",
            Box::new(|c| c.max_object_bytes = 6 * 1024 * 1024 * 1024),
        ),
        (
            "storage.max_signed_url_seconds",
            Box::new(|c| c.max_signed_url_seconds = 0),
        ),
        (
            "storage.max_signed_url_seconds",
            Box::new(|c| c.max_signed_url_seconds = 8 * 24 * 3600),
        ),
        (
            "storage.request_timeout_ms",
            Box::new(|c| c.request_timeout_ms = 1),
        ),
        (
            "storage.connect_timeout_ms",
            Box::new(|c| c.connect_timeout_ms = 0),
        ),
        ("storage.max_retries", Box::new(|c| c.max_retries = 11)),
        (
            "storage.retry_timeout_ms",
            Box::new(|c| c.retry_timeout_ms = 1),
        ),
    ];
    for (field, change) in cases {
        let mut config = ok();
        change(&mut config);
        let error = config.validate().expect_err(field);
        assert_eq!(error.code(), "SWK-E004");
        let issues = format!("{:?}", error.issues());
        assert!(issues.contains(field), "{field}: {issues}");
        assert!(
            !issues.contains("canary"),
            "an issue never echoes a value: {issues}"
        );
        assert!(
            Storage::connect(&config).is_err(),
            "{field}: connect validates too"
        );
    }
    // Plain HTTP is fine to this machine only.
    for local in [
        "http://localhost:9000",
        "http://127.0.0.1:9000",
        "http://[::1]:9000",
    ] {
        assert!(ok().with_endpoint(local).validate().is_ok(), "{local}");
    }
    // Unknown keys are refused when read from a config file.
    let error = serde_json::from_str::<StorageConfig>(
        r#"{"bucket":"my-bucket","access_key_id":"a","secret_access_key":"b","verify_tls":false}"#,
    );
    assert!(
        error.is_err(),
        "there is no switch to turn certificate verification off, and unknown keys are rejected"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Objects
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn upload_download_head_delete_round_trip() {
    let server = server();
    let store = storage(&server);
    let body = Bytes::from(pattern(100_000));
    let key = "reports/Ünï cødé 2024.bin";

    let put = store
        .put(
            key,
            body.clone(),
            UploadOptions::default().content_type("application/x-steelwake-test"),
        )
        .await
        .unwrap();
    assert_eq!((put.key.as_str(), put.size), (key, 100_000));

    // What is on the server's disk is byte-for-byte the key and the content that were given.
    assert_eq!(
        std::fs::read(server.bucket_dir().join(key)).unwrap(),
        body.as_ref()
    );

    let head = store.head(key).await.unwrap().expect("exists");
    assert_eq!((head.size, head.key.as_str()), (100_000, key));
    assert!(head.etag.is_some());

    let object = store.get(key).await.unwrap();
    assert_eq!(object.info.size, 100_000);
    assert_eq!(
        object.info.content_type.as_deref(),
        Some("application/x-steelwake-test"),
        "content type round-trips"
    );
    assert_eq!(sha(&object.bytes().await.unwrap()), sha(&body));

    assert_eq!(
        store.get_range(key, 10..20).await.unwrap(),
        body.slice(10..20)
    );

    store.delete(key).await.unwrap();
    assert!(store.head(key).await.unwrap().is_none());
    store.delete(key).await.unwrap(); // idempotent
    let error = store.get(key).await.unwrap_err();
    assert_eq!((error.status().as_u16(), error.code()), (404, "SWKST-002"));
    assert!(!server.bucket_dir().join(key).exists());
}

#[tokio::test]
async fn a_prefix_is_applied_and_hidden() {
    let server = server();
    let mut config = config(&server);
    config.key_prefix = Some("tenant-7/uploads".into());
    let store = Storage::connect(&config).unwrap();
    let info = store
        .put(
            "a/b.txt",
            Bytes::from_static(b"hello"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(info.key, "a/b.txt");
    assert_eq!(
        std::fs::read(server.bucket_dir().join("tenant-7/uploads/a/b.txt")).unwrap(),
        b"hello"
    );
    assert_eq!(
        store.head("a/b.txt").await.unwrap().unwrap().key,
        "a/b.txt",
        "the caller never sees the prefix"
    );
    // A key cannot climb out of the prefix.
    assert_eq!(
        store
            .put(
                "../other-tenant/x",
                Bytes::from_static(b"x"),
                UploadOptions::default()
            )
            .await
            .unwrap_err()
            .code(),
        "SWKST-001"
    );
    assert!(!server.bucket_dir().join("other-tenant").exists());
}

#[tokio::test]
async fn invalid_input_fails_locally_without_touching_the_network() {
    let mut server = server();
    let store = storage(&server);
    server.crash(); // nothing is listening any more
    let started = Instant::now();
    for result in [
        store
            .put("../x", Bytes::from_static(b"x"), UploadOptions::default())
            .await
            .map(|_| ()),
        store
            .put(
                "ok",
                Bytes::from_static(b"x"),
                UploadOptions::default().content_type("text/plain\r\nX-Injected: 1"),
            )
            .await
            .map(|_| ()),
        store
            .put(
                "ok",
                Bytes::from_static(b"x"),
                UploadOptions::default().content_type("noslash"),
            )
            .await
            .map(|_| ()),
        store.get("a//b").await.map(|_| ()),
        store.head("").await.map(|_| ()),
        store.delete("/abs").await,
        store.get_range("ok", 5..5).await.map(|_| ()),
        store
            .presign_get("../x", Duration::from_secs(10))
            .await
            .map(|_| ()),
    ] {
        assert_eq!(result.unwrap_err().status().as_u16(), 400);
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "refused before any connection attempt: {:?}",
        started.elapsed()
    );
    // Whereas a *valid* request to the dead server is a 503.
    assert_eq!(store.head("ok").await.unwrap_err().status().as_u16(), 503);
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "a single scenario that shares one expensive fixture across its steps; splitting it would repeat the setup"
)]
async fn upload_and_download_limits_are_enforced_and_leave_nothing_behind() {
    let server = server();
    let mut config = config(&server);
    config.max_object_bytes = 1_000;
    let store = Storage::connect(&config).unwrap();

    // Buffered upload.
    let error = store
        .put(
            "big",
            Bytes::from(vec![0u8; 1_001]),
            UploadOptions::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 413);
    assert!(!server.bucket_dir().join("big").exists());
    // A per-call limit can only tighten.
    assert_eq!(
        store
            .put(
                "tight",
                Bytes::from(vec![0u8; 600]),
                UploadOptions::default().max_bytes(500)
            )
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        413
    );
    assert!(
        store
            .put(
                "loose",
                Bytes::from(vec![0u8; 900]),
                UploadOptions::default().max_bytes(1_000_000)
            )
            .await
            .is_ok(),
        "max_bytes cannot raise the configured limit above it, 900 is within it"
    );
    assert_eq!(
        store
            .put(
                "loose2",
                Bytes::from(vec![0u8; 1_001]),
                UploadOptions::default().max_bytes(1_000_000)
            )
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        413
    );

    // Streaming upload: stops when the total passes the limit, not after reading everything.
    let pulled = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&pulled);
    let endless = stream::unfold((), move |()| {
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            Some((Ok::<_, std::io::Error>(Bytes::from(vec![7u8; 400])), ()))
        }
    })
    .boxed();
    let error = store
        .put_stream("endless", endless, UploadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 413);
    assert_eq!(
        pulled.load(Ordering::SeqCst),
        3,
        "400+400 fit, the third chunk crosses 1000: the body is not read further"
    );
    assert!(!server.bucket_dir().join("endless").exists());

    // Download: an object over the limit is refused before the first byte, with a stricter per-call limit too.
    let roomy = Storage::connect(&self::config(&server)).unwrap();
    roomy
        .put(
            "stored-large",
            Bytes::from(vec![1u8; 5_000]),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    let error = store.get("stored-large").await.unwrap_err();
    assert_eq!(
        error.status().as_u16(),
        413,
        "5000 > 1000: refused up front"
    );
    roomy
        .put(
            "stored-small",
            Bytes::from(vec![1u8; 600]),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get("stored-small")
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .len(),
        600
    );
    assert_eq!(
        store
            .get_with_limit("stored-small", 500)
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        413
    );
    assert_eq!(
        store
            .get_range("stored-large", 0..2_000)
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        400,
        "a range larger than the limit"
    );
}

#[tokio::test]
async fn a_large_streaming_upload_uses_multipart_with_bounded_memory_and_arrives_intact() {
    let server = server();
    let mut config = config(&server);
    config.max_object_bytes = 64 * 1024 * 1024;
    config.request_timeout_ms = 60_000;
    let store = Storage::connect(&config).unwrap();

    let content = pattern(20 * 1024 * 1024 + 12_345); // > 2 parts of 8 MiB, ragged end
    let chunks: Vec<Result<Bytes, std::io::Error>> = content
        .chunks(1_000_000)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let info = store
        .put_stream(
            "big/stream.bin",
            stream::iter(chunks),
            UploadOptions::default().content_type("application/octet-stream"),
        )
        .await
        .unwrap();
    assert_eq!(info.size, content.len() as u64);
    let stored = std::fs::read(server.bucket_dir().join("big/stream.bin")).unwrap();
    assert_eq!(
        sha(&stored),
        sha(&content),
        "the multipart object is byte-identical"
    );

    // Download as a stream, never materialised by the adapter, and check it chunk by chunk.
    let mut object = store.get("big/stream.bin").await.unwrap();
    assert_eq!(object.info.size, content.len() as u64);
    let mut hasher = Sha256::new();
    let mut received = 0usize;
    while let Some(chunk) = object.next().await {
        let chunk = chunk.unwrap();
        received += chunk.len();
        hasher.update(&chunk);
    }
    assert_eq!(received, content.len());
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(digest, sha(&content));

    // A small streamed body is a single request and also intact.
    let small = store
        .put_stream(
            "small.bin",
            stream::iter(vec![
                Ok::<_, std::io::Error>(Bytes::from_static(b"abc")),
                Ok(Bytes::from_static(b"def")),
            ]),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(small.size, 6);
    assert_eq!(
        std::fs::read(server.bucket_dir().join("small.bin")).unwrap(),
        b"abcdef"
    );
}

#[tokio::test]
async fn a_body_that_fails_midway_leaves_no_object_and_is_a_400() {
    let server = server();
    let store = storage(&server);
    // Small: the failure happens before anything was sent.
    let failing = stream::iter(vec![
        Ok(Bytes::from_static(b"partial")),
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "client went away",
        )),
    ]);
    let error = store
        .put_stream("small-fail", failing, UploadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 400);
    assert!(!server.bucket_dir().join("small-fail").exists());
    // Large: the multipart upload had started and is aborted.
    let mut parts: Vec<Result<Bytes, std::io::Error>> = (0..10)
        .map(|_| Ok(Bytes::from(vec![9u8; 1_000_000])))
        .collect();
    parts.push(Err(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "client went away",
    )));
    let error = store
        .put_stream("large-fail", stream::iter(parts), UploadOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 400);
    assert!(
        !server.bucket_dir().join("large-fail").exists(),
        "no partial object"
    );
}

#[tokio::test]
async fn concurrent_writers_do_not_corrupt_each_other() {
    let server = server();
    let store = storage(&server);
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..20 {
        let store = store.clone();
        tasks.spawn(async move {
            store
                .put(
                    &format!("distinct/{n}"),
                    Bytes::from(vec![n as u8; 10_000]),
                    UploadOptions::default(),
                )
                .await
                .unwrap()
        });
    }
    for n in 0..8 {
        let store = store.clone();
        tasks.spawn(async move {
            store
                .put(
                    "contested",
                    Bytes::from(vec![n as u8; 50_000]),
                    UploadOptions::default(),
                )
                .await
                .unwrap()
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
    }
    for n in 0..20u8 {
        // `rclone serve s3` now and then closes a response body early under this much parallel load (seen once in about 25 runs:
        // hyper `IncompleteBody`, reported as 502). The library does not retry a body that was cut off after the headers arrived,
        // so the read-back retries here; the assertion is about what was stored, not about the server's read reliability.
        let mut read = None;
        for _ in 0..3 {
            let body = match store.get(&format!("distinct/{n}")).await {
                Ok(object) => object.bytes().await,
                Err(error) => Err(error),
            };
            if let Ok(bytes) = body {
                read = Some(bytes);
                break;
            }
        }
        assert_eq!(
            read.expect("three reads failed").as_ref(),
            vec![n; 10_000].as_slice()
        );
    }
    let winner = store.get("contested").await.unwrap().bytes().await.unwrap();
    assert_eq!(winner.len(), 50_000);
    assert!(
        winner.iter().all(|b| *b == winner[0]),
        "last writer wins as a whole: never a mix of two uploads"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Signed URLs
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn signed_download_urls_work_without_credentials_and_expire() {
    let server = server();
    let store = storage(&server);
    store
        .put(
            "shared/doc.txt",
            Bytes::from_static(b"top secret contents"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let signed = store
        .presign_get("shared/doc.txt", Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(signed.method, "GET");
    let ok = http.get(signed.expose()).send().await.unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    assert_eq!(ok.bytes().await.unwrap().as_ref(), b"top secret contents");

    // Without the signature the same path is refused by the service.
    let bare = signed.expose().split('?').next().unwrap();
    assert!(matches!(
        http.get(bare).send().await.unwrap().status().as_u16(),
        401 | 403
    ));

    // A tampered signature, and the signature of one key used for another key, are refused.
    let tampered = signed
        .expose()
        .replace("X-Amz-Signature=", "X-Amz-Signature=00");
    assert!(matches!(
        http.get(&tampered).send().await.unwrap().status().as_u16(),
        400 | 401 | 403
    ));
    let other_key = signed
        .expose()
        .replace("shared/doc.txt", "shared/other.txt");
    assert!(matches!(
        http.get(&other_key).send().await.unwrap().status().as_u16(),
        400 | 401 | 403 | 404
    ));

    // After expiry it stops working.
    tokio::time::sleep(Duration::from_millis(3_200)).await;
    let late = http.get(signed.expose()).send().await.unwrap();
    assert!(
        matches!(late.status().as_u16(), 400 | 401 | 403),
        "expired URL answered {}",
        late.status()
    );
}

#[tokio::test]
async fn expiry_is_bounded_by_configuration() {
    let server = server();
    let mut config = config(&server);
    config.max_signed_url_seconds = 600;
    let store = Storage::connect(&config).unwrap();
    for bad in [
        Duration::ZERO,
        Duration::from_millis(500),
        Duration::from_secs(601),
        Duration::from_secs(7 * 24 * 3600),
    ] {
        let error = store.presign_get("k", bad).await.unwrap_err();
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (400, "SWKST-001"),
            "{bad:?}"
        );
        assert!(store.presign_put("k", bad, &[0u8; 32], None).await.is_err());
    }
    let url = store
        .presign_get("k", Duration::from_secs(600))
        .await
        .unwrap();
    assert!(url.expose().contains("X-Amz-Expires=600"), "{url:?}");
    let expiry = url.expires_at - jiff_now();
    assert!((595..=605).contains(&expiry), "{expiry}");
}

fn jiff_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "a single scenario that shares one expensive fixture across its steps; splitting it would repeat the setup"
)]
async fn signed_upload_urls_bind_the_content_hash_and_type() {
    let server = server();
    let store = storage(&server);
    let http = reqwest::Client::new();
    let body = pattern(4_096);
    let digest: [u8; 32] = Sha256::digest(&body).into();

    let signed = store
        .presign_put(
            "uploads/photo.bin",
            Duration::from_secs(60),
            &digest,
            Some("image/png"),
        )
        .await
        .unwrap();
    assert_eq!(signed.method, "PUT");
    let header = |name: &str| {
        signed
            .required_headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    let checksum = header("x-amz-checksum-sha256");
    assert_eq!(checksum.len(), 44, "base64 of 32 bytes");
    assert_eq!(header("content-type"), "image/png");

    // Wrong content type, no checksum header, and another content's checksum: each refused, nothing stored.
    let wrong_type = http
        .put(signed.expose())
        .header("content-type", "text/html")
        .header("x-amz-checksum-sha256", &checksum)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert!(
        matches!(wrong_type.status().as_u16(), 400 | 401 | 403),
        "wrong type: {}",
        wrong_type.status()
    );
    let no_checksum = http
        .put(signed.expose())
        .header("content-type", "image/png")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert!(
        matches!(no_checksum.status().as_u16(), 400 | 401 | 403),
        "no checksum: {}",
        no_checksum.status()
    );
    let other: [u8; 32] = Sha256::digest(b"some other content").into();
    let other_checksum = store
        .presign_put(
            "uploads/photo.bin",
            Duration::from_secs(60),
            &other,
            Some("image/png"),
        )
        .await
        .unwrap();
    let swapped = http
        .put(signed.expose())
        .header("content-type", "image/png")
        .header(
            "x-amz-checksum-sha256",
            header_value(&other_checksum, "x-amz-checksum-sha256"),
        )
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert!(
        matches!(swapped.status().as_u16(), 400 | 401 | 403),
        "swapped checksum: {}",
        swapped.status()
    );
    assert!(
        !server.bucket_dir().join("uploads/photo.bin").exists(),
        "nothing was stored by the refused attempts"
    );

    // Exactly what was signed: accepted, and it is the object.
    let accepted = http
        .put(signed.expose())
        .header("content-type", "image/png")
        .header("x-amz-checksum-sha256", &checksum)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(accepted.status().as_u16(), 200, "{}", accepted.status());
    assert_eq!(
        sha(&std::fs::read(server.bucket_dir().join("uploads/photo.bin")).unwrap()),
        sha(&body)
    );
    assert_eq!(
        store.head("uploads/photo.bin").await.unwrap().unwrap().size,
        4_096
    );

    // Invalid inputs are refused before signing.
    assert_eq!(
        store
            .presign_put("x", Duration::from_secs(60), &digest, Some("bad\r\ntype"))
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        store
            .presign_put("../x", Duration::from_secs(60), &digest, None)
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        400
    );
}

fn header_value(url: &steelwake_storage::PresignedUrl, name: &str) -> String {
    url.required_headers
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
        .unwrap()
}

/// Right signed headers but a different body: the service verifies the body against the signed checksum, so the uploader cannot
/// substitute other content (observed with `rclone serve s3`; real S3 documents the same `BadDigest` behaviour).
#[tokio::test]
async fn a_body_that_does_not_match_the_signed_checksum_is_refused() {
    let server = server();
    let store = storage(&server);
    let http = reqwest::Client::new();
    let claimed: [u8; 32] = Sha256::digest(b"the content that was signed").into();
    let signed = store
        .presign_put("mismatch.bin", Duration::from_secs(60), &claimed, None)
        .await
        .unwrap();
    let response = http
        .put(signed.expose())
        .header(
            "x-amz-checksum-sha256",
            header_value(&signed, "x-amz-checksum-sha256"),
        )
        .body("completely different bytes")
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status().as_u16(),
        400,
        "the service rejects a body that does not hash to the signed checksum"
    );
    assert!(
        !server.bucket_dir().join("mismatch.bin").exists(),
        "and stores nothing"
    );
}

#[tokio::test]
async fn a_signed_download_can_force_attachment_and_the_parameter_cannot_be_stripped() {
    let server = server();
    let store = storage(&server);
    store
        .put(
            "uploads/page.html",
            Bytes::from_static(b"<script>alert(1)</script>"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let plain = store
        .presign_get("uploads/page.html", Duration::from_secs(60))
        .await
        .unwrap();
    assert!(!plain.expose().contains("response-content-disposition"));
    let signed = store
        .presign_get_attachment("uploads/page.html", Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(signed.method, "GET");
    assert!(
        signed
            .expose()
            .contains("response-content-disposition=attachment"),
        "the disposition is part of the URL"
    );
    let ok = http.get(signed.expose()).send().await.unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    // It is covered by the signature: removing it or changing it to `inline` is refused by the service.
    let stripped = signed
        .expose()
        .replace("response-content-disposition=attachment&", "");
    assert_ne!(stripped, signed.expose());
    let inline = signed.expose().replace(
        "response-content-disposition=attachment",
        "response-content-disposition=inline",
    );
    for url in [stripped, inline] {
        assert!(
            matches!(
                http.get(&url).send().await.unwrap().status().as_u16(),
                400 | 401 | 403
            ),
            "{url}"
        );
    }
    // The same bounds as every signed URL.
    assert!(
        store
            .presign_get_attachment("uploads/page.html", Duration::ZERO)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn signed_urls_are_not_printable_by_accident() {
    let server = server();
    let store = storage(&server);
    let signed = store
        .presign_get("secret/path.txt", Duration::from_secs(60))
        .await
        .unwrap();
    let signature = signed
        .expose()
        .split("X-Amz-Signature=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    assert!(signature.len() >= 32);
    for text in [
        format!("{signed:?}"),
        format!("{signed}"),
        format!("{signed:#?}"),
    ] {
        assert!(!text.contains(&signature), "{text}");
        assert!(!text.contains("X-Amz-"), "{text}");
        assert!(!text.contains(ACCESS_KEY), "{text}");
        assert!(text.contains("REDACTED"), "{text}");
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Credentials never leak
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn wrong_credentials_are_a_502_that_names_no_secret() {
    let sink = capture();
    let server = server();
    let canary_id = "AKIACANARYIDENTIFIER";
    let canary_secret = "canary-secret-access-key-do-not-leak";
    let mut config = StorageConfig::new(server.bucket(), canary_id, canary_secret)
        .with_endpoint(server.endpoint());
    config.max_retries = 0;
    config.connect_timeout_ms = 1_000;
    let store = Storage::connect(&config).unwrap();
    let mut texts = Vec::new();
    for error in [
        store.head("some/key").await.map(|_| ()).unwrap_err(),
        store
            .put(
                "some/key",
                Bytes::from_static(b"x"),
                UploadOptions::default(),
            )
            .await
            .map(|_| ())
            .unwrap_err(),
        store.get("some/key").await.map(|_| ()).unwrap_err(),
        store.delete("some/key").await.unwrap_err(),
        store.check().await.unwrap_err(),
    ] {
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (502, "SWKST-003"),
            "{error:?}"
        );
        texts.push(format!(
            "{error:?} {error} {} {:?}",
            error.detail(),
            error.cause_chain()
        ));
    }
    texts.push(format!("{store:?} {config:?}"));
    texts.push(format!(
        "{:?}",
        store
            .presign_get("some/key", Duration::from_secs(30))
            .await
            .unwrap()
    ));
    for text in &texts {
        assert!(
            !text.contains(canary_id) && !text.contains(canary_secret),
            "{text}"
        );
    }
    let logs = sink.text();
    assert!(
        !logs.contains(canary_id) && !logs.contains(canary_secret),
        "credentials reached the logs: {logs}"
    );
    assert!(
        !logs.contains("X-Amz-Signature") && !logs.contains("Authorization"),
        "no signature material in logs"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Failure, retry, recovery
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn transient_server_errors_are_retried_with_backoff_and_then_succeed() {
    let server = server();
    let proxy = proxy(server.port(), Mode::FailFirst(2, 503)).await;
    let mut config = config(&server);
    config.endpoint = Some(format!("http://127.0.0.1:{}", proxy.port));
    config.max_retries = 3;
    let store = Storage::connect(&config).unwrap();
    let started = Instant::now();
    store
        .put(
            "retried",
            Bytes::from_static(b"payload"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        proxy.connections.load(Ordering::SeqCst),
        3,
        "two injected 503s, then the real request"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "the retries were spaced out (backoff), took {:?}",
        started.elapsed()
    );
    assert_eq!(
        std::fs::read(server.bucket_dir().join("retried")).unwrap(),
        b"payload",
        "and the object is whole"
    );
}

#[tokio::test]
async fn persistent_server_errors_stop_after_the_retry_budget() {
    let server = server();
    let proxy = proxy(server.port(), Mode::Always(503)).await;
    let mut config = config(&server);
    config.endpoint = Some(format!("http://127.0.0.1:{}", proxy.port));
    config.max_retries = 2;
    let store = Storage::connect(&config).unwrap();
    let started = Instant::now();
    let error = store.get("anything").await.unwrap_err();
    assert_eq!(error.status().as_u16(), 502, "{error:?}");
    assert_eq!(
        proxy.connections.load(Ordering::SeqCst),
        3,
        "the first attempt plus exactly max_retries = 2"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let server = server();
    for (status, expected) in [(403u16, 502u16), (400, 502)] {
        let proxy = proxy(server.port(), Mode::Always(status)).await;
        let mut config = config(&server);
        config.endpoint = Some(format!("http://127.0.0.1:{}", proxy.port));
        config.max_retries = 5;
        let store = Storage::connect(&config).unwrap();
        let error = store.head("k").await.unwrap_err();
        assert_eq!(error.status().as_u16(), expected, "{status}: {error:?}");
        assert_eq!(
            proxy.connections.load(Ordering::SeqCst),
            1,
            "{status} is final"
        );
    }
}

#[tokio::test]
async fn an_unresponsive_service_times_out_within_the_budget() {
    let server = server();
    let proxy = proxy(server.port(), Mode::Blackhole).await;
    let mut config = config(&server);
    config.endpoint = Some(format!("http://127.0.0.1:{}", proxy.port));
    config.request_timeout_ms = 300;
    config.max_retries = 1;
    config.retry_timeout_ms = 3_000;
    let store = Storage::connect(&config).unwrap();
    let started = Instant::now();
    let error = store.head("k").await.unwrap_err();
    assert_eq!(
        (error.status().as_u16(), error.code()),
        (504, "SWKST-004"),
        "{error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "bounded by request_timeout × attempts plus backoff: {:?}",
        started.elapsed()
    );
    assert!(proxy.connections.load(Ordering::SeqCst) <= 2);
}

#[tokio::test]
async fn the_service_going_away_and_coming_back_is_survived() {
    let mut server = server();
    let store = storage(&server);
    store
        .put(
            "durable",
            Bytes::from_static(b"before"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    store.check().await.unwrap();

    server.crash();
    let started = Instant::now();
    for error in [
        store.head("durable").await.map(|_| ()).unwrap_err(),
        store.check().await.unwrap_err(),
    ] {
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (503, "SWKST-005"),
            "{error:?}"
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "refused connections fail fast: {:?}",
        started.elapsed()
    );

    server.restart().unwrap();
    // The same handle works again, with no reconnect step, and the data written before the crash is still there.
    assert_eq!(
        store
            .get("durable")
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"before"
    );
    store
        .put(
            "after",
            Bytes::from_static(b"after"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    store.check().await.unwrap();
}

// ---------------------------------------------------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------------------------------------------------

/// Certificates valid for 30 days, made for this test run. The checked-in fixtures are valid for 100 years, which the macOS
/// platform verifier (used by `reqwest` through `rustls-platform-verifier`) refuses; a short-lived leaf is what real
/// deployments present, and generating them here means the test cannot expire.
struct FreshTls {
    _dir: tempfile::TempDir,
    ca: PathBuf,
    other_ca: PathBuf,
    cert: PathBuf,
    key: PathBuf,
}

fn fresh_tls() -> FreshTls {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = std::process::Command::new("openssl")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("openssl is required for the TLS test");
        assert!(
            output.status.success(),
            "openssl {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    for (name, cn) in [
        ("ca", "Steelwake Storage Test CA"),
        ("other-ca", "Steelwake Storage Other CA"),
    ] {
        run(&[
            "genpkey",
            "-algorithm",
            "EC",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-out",
            &format!("{name}.key"),
        ]);
        run(&[
            "req",
            "-x509",
            "-new",
            "-key",
            &format!("{name}.key"),
            "-subj",
            &format!("/CN={cn}"),
            "-days",
            "30",
            "-sha256",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-out",
            &format!("{name}.pem"),
        ]);
    }
    run(&[
        "genpkey",
        "-algorithm",
        "EC",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-out",
        "server.key",
    ]);
    run(&[
        "req",
        "-new",
        "-key",
        "server.key",
        "-subj",
        "/CN=localhost",
        "-out",
        "server.csr",
    ]);
    std::fs::write(dir.path().join("server.ext"), "basicConstraints=CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\nsubjectAltName=DNS:localhost,IP:127.0.0.1\n").unwrap();
    run(&[
        "x509",
        "-req",
        "-in",
        "server.csr",
        "-CA",
        "ca.pem",
        "-CAkey",
        "ca.key",
        "-CAcreateserial",
        "-extfile",
        "server.ext",
        "-sha256",
        "-days",
        "30",
        "-out",
        "server.pem",
    ]);
    FreshTls {
        ca: dir.path().join("ca.pem"),
        other_ca: dir.path().join("other-ca.pem"),
        cert: dir.path().join("server.pem"),
        key: dir.path().join("server.key"),
        _dir: dir,
    }
}

#[tokio::test]
async fn https_verifies_the_server_certificate() {
    let tls = fresh_tls();
    let server = TestS3::start_tls(
        "test-bucket",
        TestS3Tls {
            cert: tls.cert.clone(),
            key: tls.key.clone(),
        },
    )
    .expect("rclone is required");
    assert!(server.endpoint().starts_with("https://"));
    let base = || {
        let mut config = StorageConfig::new("test-bucket", ACCESS_KEY, SECRET_KEY)
            .with_endpoint(server.endpoint());
        config.max_retries = 0;
        config.connect_timeout_ms = 2_000;
        config
    };
    // Trusted CA: works.
    let trusted = Storage::connect(&base().with_root_ca_file(tls.ca.to_str().unwrap())).unwrap();
    trusted
        .put(
            "tls.txt",
            Bytes::from_static(b"over tls"),
            UploadOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        trusted
            .get("tls.txt")
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
            .as_ref(),
        b"over tls"
    );
    trusted.check().await.unwrap();
    // A different CA, and no CA at all: the certificate is not trusted, nothing is sent.
    for (name, config) in [
        (
            "other CA",
            base().with_root_ca_file(tls.other_ca.to_str().unwrap()),
        ),
        ("system roots only", base()),
    ] {
        let store = Storage::connect(&config).unwrap();
        let error = store
            .put(
                "must-not-arrive.txt",
                Bytes::from_static(b"x"),
                UploadOptions::default(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error.status().as_u16(), 502 | 503),
            "{name}: {error:?}"
        );
        assert!(
            !server.bucket_dir().join("must-not-arrive.txt").exists(),
            "{name}: the request was never made"
        );
    }
    // A bad or missing CA file is a start-up error that names the option and not the path.
    let error =
        Storage::connect(&base().with_root_ca_file("/definitely/not/here.pem")).unwrap_err();
    assert!(format!("{:?}", error.issues()).contains("storage.root_ca_file"));
    assert!(!format!("{error:?}").contains("/definitely/not/here.pem"));
    let junk = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(junk.path(), "this is not a certificate").unwrap();
    assert!(Storage::connect(&base().with_root_ca_file(junk.path().to_str().unwrap())).is_err());
}

// ---------------------------------------------------------------------------------------------------------------------
// install()
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn install_provides_a_storage_handle_to_handlers() {
    let server = server();
    let mut app = App::new();
    steelwake_storage::install(&mut app, config(&server)).unwrap();
    app.get("/put", |storage: Service<Storage>| async move {
        let info = storage
            .put(
                "via/app.txt",
                Bytes::from_static(b"from a handler"),
                UploadOptions::default().content_type("text/plain"),
            )
            .await?;
        Ok::<_, AppError>(format!("{} {}", info.key, info.size))
    })
    .unwrap();
    app.get("/get", |storage: Service<Storage>| async move {
        let bytes = storage.get("via/app.txt").await?.bytes().await?;
        Ok::<_, AppError>(String::from_utf8_lossy(&bytes).into_owned())
    })
    .unwrap();
    app.get("/missing", |storage: Service<Storage>| async move {
        storage.get("via/absent.txt").await?;
        Ok::<_, AppError>("unreachable".to_owned())
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    assert_eq!(
        client.get("/put").send().await.unwrap().text(),
        "via/app.txt 14"
    );
    assert_eq!(
        client.get("/get").send().await.unwrap().text(),
        "from a handler"
    );
    let missing = client.get("/missing").send().await.unwrap();
    assert_eq!(missing.status().as_u16(), 404);
    assert!(missing.text().contains("SWKST-002"));
    // An invalid configuration is refused at install time.
    let mut bad = StorageConfig::new("x", "a", "b");
    bad.bucket = "X".into();
    assert!(steelwake_storage::install(&mut App::new(), bad).is_err());
}
