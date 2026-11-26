//! Shared helpers: raw sockets, a minimal WebSocket frame codec and probes that observe handler cancellation.

#![allow(dead_code, unreachable_pub)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Default)]
pub struct Probe {
    pub started: AtomicUsize,
    pub cancelled: AtomicUsize,
    pub finished: AtomicUsize,
    pub slow_consumer: AtomicBool,
    pub notes: Mutex<Vec<String>>,
}

impl Probe {
    pub fn note(&self, text: impl Into<String>) {
        self.notes.lock().unwrap().push(text.into());
    }
    pub fn notes(&self) -> Vec<String> {
        self.notes.lock().unwrap().clone()
    }
    pub fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }
    pub fn cancelled(&self) -> usize {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// Counts a drop as a cancellation of the handler future (it is dropped without finishing).
pub struct CancelGuard {
    probe: Arc<Probe>,
    done: bool,
}

impl CancelGuard {
    pub fn new(probe: &Arc<Probe>) -> Self {
        probe.started.fetch_add(1, Ordering::SeqCst);
        Self {
            probe: Arc::clone(probe),
            done: false,
        }
    }
    pub fn finish(&mut self) {
        self.done = true;
        self.probe.finished.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if !self.done {
            self.probe.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }
}

pub async fn eventually<F, Fut>(what: &str, deadline: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    while !check().await {
        assert!(
            started.elapsed() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
pub const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

pub fn upgrade_request(path: &str, extra: &[(&str, &str)]) -> String {
    let mut text = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n"
    );
    for (name, value) in extra {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str("\r\n");
    text
}

/// Reads until the end of the HTTP head and returns it (leaving the stream positioned at the body/frames).
pub async fn read_head(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    let started = Instant::now();
    while !head.ends_with(b"\r\n\r\n") {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "no response head: {}",
            String::from_utf8_lossy(&head)
        );
        match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut byte)).await {
            Ok(Ok(1)) => head.push(byte[0]),
            other => panic!(
                "connection ended before a response head: {other:?} after {:?}",
                String::from_utf8_lossy(&head)
            ),
        }
    }
    String::from_utf8(head).unwrap()
}

pub async fn raw_upgrade(
    addr: SocketAddr,
    path: &str,
    extra: &[(&str, &str)],
) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(upgrade_request(path, extra).as_bytes())
        .await
        .unwrap();
    let head = read_head(&mut stream).await;
    (stream, head)
}

pub fn status_of(head: &str) -> u16 {
    head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap()
}

pub fn header_of<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (n, v) = line.split_once(':')?;
        n.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// A masked client frame (the mask key is fixed: it only has to be present).
pub fn client_frame(opcode: u8, payload: &[u8], fin: bool) -> Vec<u8> {
    let mut out = vec![(if fin { 0x80 } else { 0 }) | opcode];
    let mask = [1u8, 2, 3, 4];
    match payload.len() {
        n if n < 126 => out.push(0x80 | u8::try_from(n).unwrap()),
        n if n <= usize::from(u16::MAX) => {
            out.push(0x80 | 126);
            out.extend_from_slice(&u16::try_from(n).unwrap().to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&u64::try_from(n).unwrap().to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

/// An unmasked frame (a protocol violation when sent by a client).
pub fn unmasked_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0x80 | opcode, u8::try_from(payload.len()).unwrap()];
    out.extend_from_slice(payload);
    out
}

/// Reads one server frame: `(opcode, payload)`; `None` on EOF or after `timeout`.
pub async fn read_frame(stream: &mut TcpStream, timeout: Duration) -> Option<(u8, Vec<u8>)> {
    let read = async {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).await.ok()?;
        let opcode = head[0] & 0x0F;
        let mut len = u64::from(head[1] & 0x7F);
        if len == 126 {
            let mut b = [0u8; 2];
            stream.read_exact(&mut b).await.ok()?;
            len = u64::from(u16::from_be_bytes(b));
        } else if len == 127 {
            let mut b = [0u8; 8];
            stream.read_exact(&mut b).await.ok()?;
            len = u64::from_be_bytes(b);
        }
        let mut payload = vec![0u8; usize::try_from(len).ok()?];
        stream.read_exact(&mut payload).await.ok()?;
        Some((opcode, payload))
    };
    tokio::time::timeout(timeout, read).await.ok().flatten()
}

pub fn close_code(payload: &[u8]) -> Option<u16> {
    (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]]))
}

/// Reads frames until a Close arrives (or the stream ends); returns its code.
pub async fn expect_close(stream: &mut TcpStream, timeout: Duration) -> Option<u16> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        match read_frame(stream, timeout.saturating_sub(started.elapsed())).await {
            Some((0x8, payload)) => return close_code(&payload),
            Some(_) => {}
            None => return None,
        }
    }
    None
}

/// Whether the peer has closed the TCP connection (EOF or reset) within `timeout`, discarding any data until then.
pub async fn closed_by_peer(stream: &mut TcpStream, timeout: Duration) -> bool {
    let started = Instant::now();
    let mut buffer = vec![0u8; 64 * 1024];
    while started.elapsed() < timeout {
        match tokio::time::timeout(
            timeout.saturating_sub(started.elapsed()),
            stream.read(&mut buffer),
        )
        .await
        {
            Ok(Ok(0) | Err(_)) => return true,
            Ok(Ok(_)) => {}
            Err(_) => return false,
        }
    }
    false
}

/// Reads an HTTP/1.1 response from `stream` until `needle` appears in what has arrived (or `timeout`).
pub async fn read_until(stream: &mut TcpStream, needle: &str, timeout: Duration) -> (bool, String) {
    let mut seen = Vec::new();
    let mut buffer = vec![0u8; 16 * 1024];
    let started = Instant::now();
    while started.elapsed() < timeout {
        if String::from_utf8_lossy(&seen).contains(needle) {
            return (true, String::from_utf8_lossy(&seen).into_owned());
        }
        match tokio::time::timeout(
            timeout.saturating_sub(started.elapsed()),
            stream.read(&mut buffer),
        )
        .await
        {
            Ok(Ok(0) | Err(_)) | Err(_) => break,
            Ok(Ok(n)) => seen.extend_from_slice(&buffer[..n]),
        }
    }
    let text = String::from_utf8_lossy(&seen).into_owned();
    (text.contains(needle), text)
}

pub async fn http_get(addr: SocketAddr, path: &str, extra: &[(&str, &str)]) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut request =
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n");
    for (name, value) in extra {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}
