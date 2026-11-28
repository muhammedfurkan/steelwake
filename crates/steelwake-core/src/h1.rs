//! A lean HTTP/1.1 connection loop for the common request, with Hyper as the fallback for everything else.
//!
//! Hyper's connection driver is general: it handles every framing and error case of HTTP/1, streams bodies in both
//! directions and keeps a state machine for all of it. For the request that dominates real traffic (a complete head,
//! a body that is empty or already received, a handler that answers with a buffered body) that generality is most of
//! what a request costs in user space, which is the only part of the cost that differs between servers.
//!
//! The loop here reads and parses the request head itself (with the same `httparse` Hyper uses), builds the same
//! `http::request::Parts`, runs the short path of [`crate::fast`] and writes the response itself. It takes **only**
//! requests it understands completely; for anything else it stops *before* any side effect and hands the connection to
//! Hyper, together with the bytes already read, so that Hyper sees exactly what the peer sent:
//!
//! * a version other than HTTP/1.1, a target that is not an absolute path, more than [`MAX_HEADERS`] headers, a head
//!   over the configured size, any parse error (Hyper produces the `400`, `431`, ... responses);
//! * `Transfer-Encoding`, `Expect`, `Upgrade`, a `Connection` other than `keep-alive`, a missing, repeated or
//!   malformed `Content-Length`, a body over [`BODY_PREREAD_LIMIT`] (Hyper streams it, enforces the limit, answers `413`);
//! * a request that needs the general pipeline (outer layers, Tower layers, hooks, no free in-flight slot).
//!
//! A response that is not a plain buffered one (a stream, an upgrade, `Connection` or `Transfer-Encoding` set by the
//! handler, an informational status) cannot be handed back after the handler has run. For those Hyper takes the
//! connection over with the same request replayed and the response already produced: its service answers the first
//! request with that response and everything after it as usual. The handler therefore runs exactly once either way.

use std::cell::RefCell;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::mem::MaybeUninit;
use std::ops::Range;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::{Bytes, BytesMut};
use http::header::{
    CONNECTION, CONTENT_LENGTH, DATE, HeaderName, HeaderValue, TRANSFER_ENCODING, UPGRADE,
};
use http::{HeaderMap, Method, StatusCode, Uri};
use hyper::body::Incoming;
use pin_project_lite::pin_project;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::time::{Instant, Sleep};

use crate::body::HttpBody;
use crate::config::ServerConfig;
use crate::fast::{BufferedHead, BufferedPayload, CallFuture, ConnService, Reply};
use crate::lazy_timer::deadline_after;

/// Headers one request may carry on this path; more go to Hyper (which allows 100 by default).
const MAX_HEADERS: usize = 64;
/// The most body bytes that are waited for here; larger bodies are streamed by Hyper.
const BODY_PREREAD_LIMIT: usize = 32 * 1024;
/// Capacity of the read buffer: enough for a typical request, and one allocation serves many of them.
const READ_CAPACITY: usize = 8 * 1024;
/// A read is not attempted into less room than this.
const MIN_READ: usize = 1024;
/// While a handler runs, at most this many bytes that the peer sends meanwhile are buffered.
const WATCH_LIMIT: usize = 64 * 1024;
/// The response buffer of an idle connection is not kept above this size.
const RETAINED_OUT: usize = 16 * 1024;
/// Responses up to this size are copied behind their head and written with one call.
const FLATTEN_LIMIT: usize = 64 * 1024;

/// How the loop ended.
pub(crate) enum Outcome {
    /// The connection is finished: closed by the peer or by us, timed out, or failed.
    Done,
    /// Hyper takes over. `prefix` holds every byte read and not yet answered; `first` is the response to the first
    /// request in it when the handler has already run.
    Handover {
        prefix: Bytes,
        first: Option<http::Response<HttpBody>>,
    },
}

/// Serves requests on `io` until the connection ends or needs Hyper.
///
/// `closing` is set when the server wants the connection closed after the request in flight (graceful shutdown).
pub(crate) async fn run<IO>(
    io: &mut IO,
    service: &ConnService,
    config: &ServerConfig,
    closing: &AtomicBool,
) -> Outcome
where
    IO: AsyncRead + AsyncWrite + Unpin,
{
    let mut headers = HeaderCache::default();
    let mut state = State {
        routes: crate::fast::RouteCache::default(),
        buf: BytesMut::with_capacity(READ_CAPACITY),
        out: Vec::with_capacity(1024),
        common_head: CommonHead::default(),
        deadline: HeaderDeadline::new(config.header_read_timeout),
    };
    loop {
        if !state.buf.is_empty() {
            match headers.parse(&state.buf, config, state.routes.last.as_ref()) {
                Head::Complete(parsed) => {
                    let data = state
                        .buf
                        .split_to(parsed.head_len + parsed.body_len)
                        .freeze();
                    match state.serve(io, service, closing, data, parsed).await {
                        Served::Next => {
                            // Give other ready connections a turn before looking for a new
                            // request on the socket we just answered.
                            if state.buf.is_empty() {
                                tokio::task::yield_now().await;
                            }
                            continue;
                        }
                        Served::Stop(outcome) => return outcome,
                    }
                }
                Head::Incomplete => {}
                Head::Unsupported => return handover(state.buf.split().freeze(), None),
            }
        }
        match state.fill(io, closing).await {
            Fill::Data => {}
            Fill::Eof if state.buf.is_empty() => return Outcome::Done,
            Fill::Eof => return handover(state.buf.split().freeze(), None),
            // Ended by us: a TLS peer is told with a `close_notify`, as Hyper does.
            Fill::Closing | Fill::TimedOut => {
                let _ = io.shutdown().await;
                return Outcome::Done;
            }
            Fill::Failed => return Outcome::Done,
        }
    }
}

fn handover(prefix: Bytes, first: Option<http::Response<HttpBody>>) -> Outcome {
    Outcome::Handover { prefix, first }
}

/// What serving one request led to.
enum Served {
    Next,
    Stop(Outcome),
}

/// What waiting for more bytes led to.
enum Fill {
    Data,
    Eof,
    Closing,
    TimedOut,
    Failed,
}

struct State<'r> {
    routes: crate::fast::RouteCache<'r>,
    common_head: CommonHead,
    /// Bytes read and not yet part of a parsed request.
    buf: BytesMut,
    /// The response being written.
    out: Vec<u8>,
    deadline: HeaderDeadline,
}

impl<'r> State<'r> {
    /// Runs one parsed request and writes its response. Later requests stay in `buf`, in wire order.
    async fn serve<IO>(
        &mut self,
        io: &mut IO,
        service: &'r ConnService,
        closing: &AtomicBool,
        data: Bytes,
        parsed: Parsed,
    ) -> Served
    where
        IO: AsyncRead + AsyncWrite + Unpin,
    {
        let Parsed {
            method,
            target,
            head_len,
            matched_line,
            body_len: _,
            content_length,
            json,
            request_id,
        } = parsed;
        let uri = match self.routes.last.as_ref() {
            Some(last)
                if matched_line
                    || last
                        .uri
                        .path_and_query()
                        .is_some_and(|p| p.as_str().as_bytes() == &data[target.clone()]) =>
            {
                Ok(last.uri.clone())
            }
            _ => Uri::from_maybe_shared(data.slice(target)),
        };
        let Ok(uri) = uri else {
            return Served::Stop(handover(self.replay(data), None));
        };
        let is_head = method == Method::HEAD;
        let head = BufferedHead {
            method,
            uri,
            raw: &data,
            matched_line,
            head_len,
            content_length,
            json,
            request_id,
        };
        let body = BufferedPayload(&data, head_len);
        // The request is complete: its time limit is met.
        self.deadline.finish();
        let Ok(mut call) = service.try_fast(head, body, Some(&mut self.routes)) else {
            return Served::Stop(handover(self.replay(data), None));
        };
        // The short path leaves the request-ID header to the transport (see `crate::service::complete`).
        let Some(response) = self.answer_watching(io, &mut call).await else {
            // The peer went away while the handler ran: the handler is dropped, as Hyper does.
            return Served::Stop(Outcome::Done);
        };
        let request_id = call.into_request_id().unwrap_or_else(|| Arc::from(""));
        let close = closing.load(Ordering::Relaxed);
        self.out.clear();
        let encoded =
            self.common_head
                .encode_reply(&mut self.out, response, is_head, close, &request_id);
        let body = match encoded {
            Encoded::Ready(body) => body,
            Encoded::Hyper(mut response) => {
                if let Ok(value) = HeaderValue::from_str(&request_id) {
                    response
                        .headers_mut()
                        .insert(crate::request_id::HEADER_NAME, value);
                }
                return Served::Stop(handover(self.replay(data), Some(response)));
            }
        };
        let written = write_response(io, &mut self.out, &body).await;
        // A large response must not keep its buffer for the life of an idle connection.
        if self.out.capacity() > RETAINED_OUT {
            self.out = Vec::with_capacity(1024);
        }
        if written.is_err() {
            return Served::Stop(Outcome::Done);
        }
        if close {
            let _ = io.shutdown().await;
            return Served::Stop(Outcome::Done);
        }
        Served::Next
    }

    /// Restores the current request before the later bytes for Hyper to replay.
    fn replay(&mut self, data: Bytes) -> Bytes {
        if self.buf.is_empty() {
            return data;
        }
        let mut joined = BytesMut::with_capacity(data.len() + self.buf.len());
        joined.extend_from_slice(&data);
        joined.extend_from_slice(&self.buf);
        joined.freeze()
    }

    /// Runs the short path's future to the response, and watches the connection meanwhile: a peer that closes (or
    /// resets) while the handler is still running cancels it, so that closed connections cannot pin handlers. Bytes
    /// that arrive in the meantime (pipelined requests) are kept in the buffer. `None` means the peer is gone.
    async fn answer_watching<IO>(&mut self, io: &mut IO, call: &mut CallFuture) -> Option<Reply>
    where
        IO: AsyncRead + Unpin,
    {
        let mut call = Pin::new(call);
        let buf = &mut self.buf;
        std::future::poll_fn(|cx| {
            if let Poll::Ready(outcome) = call.as_mut().poll_reply(cx) {
                return Poll::Ready(match outcome {
                    Ok(response) => Some(response),
                    Err(never) => match never {},
                });
            }
            // The handler is waiting for something. Look at the socket, but never let the buffer grow past a
            // bound: a client that pipelines a lot meanwhile is simply not read from until the handler is done.
            if buf.len() >= WATCH_LIMIT {
                return Poll::Pending;
            }
            if buf.capacity() - buf.len() < MIN_READ {
                buf.reserve(READ_CAPACITY);
            }
            let mut read = pin!(io.read_buf(&mut *buf));
            match read.as_mut().poll(cx) {
                Poll::Ready(Ok(0) | Err(_)) => Poll::Ready(None),
                Poll::Ready(Ok(_)) | Poll::Pending => Poll::Pending,
            }
        })
        .await
    }

    /// Reads more bytes into the buffer. The header deadline runs while this waits, and a connection that is idle when
    /// the server wants it closed ends here.
    async fn fill<IO>(&mut self, io: &mut IO, closing: &AtomicBool) -> Fill
    where
        IO: AsyncRead + Unpin,
    {
        if self.buf.capacity() - self.buf.len() < MIN_READ {
            self.buf.reserve(READ_CAPACITY);
        }
        let idle = self.buf.is_empty();
        let deadline = &mut self.deadline;
        let mut read = pin!(io.read_buf(&mut self.buf));
        std::future::poll_fn(|cx| {
            match read.as_mut().poll(cx) {
                Poll::Ready(Ok(0)) => return Poll::Ready(Fill::Eof),
                Poll::Ready(Ok(_)) => return Poll::Ready(Fill::Data),
                Poll::Ready(Err(_)) => return Poll::Ready(Fill::Failed),
                Poll::Pending => {}
            }
            if idle && closing.load(Ordering::Relaxed) {
                return Poll::Ready(Fill::Closing);
            }
            match deadline.poll(cx) {
                Poll::Ready(()) => Poll::Ready(Fill::TimedOut),
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }
}

/// Time allowed for the head (and a small body) of a request to arrive, as Hyper's header-read timeout.
///
/// The clock starts when the loop first has to wait for the request and is not restarted by the bytes that trickle in.
/// Like [`crate::lazy_timer`], it touches the runtime's timer wheel only when it has to: the Tokio timer is armed
/// for the first deadline and is re-armed only if it fires before the current one, so a connection whose requests
/// arrive back to back never creates or moves a timer.
struct HeaderDeadline {
    timeout: Duration,
    /// When the request being waited for must be complete; `None` while no request is being waited for.
    target: Option<Instant>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl HeaderDeadline {
    fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            target: None,
            sleep: None,
        }
    }

    /// The request is complete; the next wait starts a new clock.
    fn finish(&mut self) {
        self.target = None;
    }

    fn poll(&mut self, cx: &mut TaskContext<'_>) -> Poll<()> {
        let timeout = self.timeout;
        let target = *self
            .target
            .get_or_insert_with(|| deadline_after(Instant::now(), timeout));
        let sleep = self
            .sleep
            .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(target)));
        loop {
            if sleep.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            if Instant::now() >= target {
                return Poll::Ready(());
            }
            // Armed for an earlier request's deadline: move it to this one.
            sleep.as_mut().reset(target);
        }
    }
}

/// A request head the loop accepts, as `http` types.
struct Parsed {
    /// The parser matched the current route cache entry's entire request line byte for byte.
    matched_line: bool,
    method: Method,
    target: Range<usize>,
    head_len: usize,
    body_len: usize,
    content_length: Option<u32>,
    json: bool,
    request_id: Option<Arc<str>>,
}

enum Head {
    /// The head is not complete yet.
    Incomplete,
    /// The head is complete, or broken, in a way this loop leaves to Hyper.
    Unsupported,
    Complete(Parsed),
}

/// Common keep-alive clients send the same header fields across different URLs.
/// Keep one bounded copy per connection. Only plain framing and negotiation headers qualify.
#[derive(Default)]
struct HeaderCache {
    fields: Vec<u8>,
    length: Option<u32>,
    json: bool,
}

impl HeaderCache {
    fn parse(
        &mut self,
        data: &[u8],
        config: &ServerConfig,
        last: Option<&crate::fast::LastRoute<'_>>,
    ) -> Head {
        if !self.fields.is_empty() {
            if let Some(last) = last {
                let head_len = last.request_line.len() + self.fields.len();
                if head_len <= config.max_header_bytes
                    && data
                        .strip_prefix(last.request_line.as_slice())
                        .is_some_and(|tail| tail.starts_with(&self.fields))
                {
                    let body_len = self.length.unwrap_or(0) as usize;
                    if data.len() - head_len < body_len {
                        return Head::Incomplete;
                    }
                    return Head::Complete(Parsed {
                        matched_line: true,
                        method: last.method.clone(),
                        target: last.target.clone(),
                        head_len,
                        body_len,
                        content_length: self.length,
                        json: self.json,
                        request_id: None,
                    });
                }
            }

            if let Some(end) = data.iter().take(2048).position(|&byte| byte == b'\n') {
                let line = &data[..=end];
                if data[line.len()..].starts_with(&self.fields) {
                    let head_len = line.len() + self.fields.len();
                    let mut request = httparse::Request::new(&mut []);
                    // The same parser validates the entire new request line. Partial is expected
                    // because only the line is supplied; the following fields match byte-for-byte.
                    if head_len <= config.max_header_bytes
                        && matches!(request.parse(line), Ok(httparse::Status::Partial))
                    {
                        if let (Some(method), Some(path), Some(1)) =
                            (request.method, request.path, request.version)
                        {
                            if path.starts_with('/') && method != "CONNECT" {
                                return finish_head(
                                    data,
                                    head_len,
                                    method,
                                    path,
                                    self.length,
                                    self.json,
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        }
        parse_full_head(data, config, Some(self))
    }
}

#[cfg(test)]
fn parse_head(data: &[u8], config: &ServerConfig) -> Head {
    parse_full_head(data, config, None)
}

/// Parses the request head at the start of `data`.
fn parse_full_head(data: &[u8], config: &ServerConfig, cache: Option<&mut HeaderCache>) -> Head {
    let mut raw = [MaybeUninit::uninit(); MAX_HEADERS];
    let mut request = httparse::Request::new(&mut []);
    let head_len = match request.parse_with_uninit_headers(data, &mut raw) {
        Ok(httparse::Status::Complete(len)) if len <= config.max_header_bytes => len,
        Ok(httparse::Status::Partial) if data.len() < config.max_header_bytes => {
            return Head::Incomplete;
        }
        // Too large, too many headers, malformed: Hyper decides what the peer is told.
        _ => return Head::Unsupported,
    };
    let (Some(method), Some(path), Some(1)) = (request.method, request.path, request.version)
    else {
        return Head::Unsupported;
    };
    // `CONNECT` is a tunnel request for Hyper (an upgrade), whatever its target looks like.
    if !path.starts_with('/') || method == "CONNECT" {
        return Head::Unsupported;
    }

    // The header map is not built here: most handlers never read a header. Only what the loop and the body extractors
    // need is taken from the headers, and the head's bytes are kept to build the map from if it is asked for. Header
    // names and values have been checked by `httparse` against the same character classes `http` uses.
    let mut body_len = None;
    let mut client_id = None;
    let mut content_type = None;
    for header in request.headers.iter() {
        let name = header.name.as_bytes();
        if name.eq_ignore_ascii_case(b"content-length") {
            match (body_len, content_length(header.value)) {
                (None, Some(len)) if len <= BODY_PREREAD_LIMIT.min(config.max_body_bytes) => {
                    body_len = Some(len);
                }
                // Repeated, malformed, or a body for Hyper to stream and to limit.
                _ => return Head::Unsupported,
            }
        } else if name.eq_ignore_ascii_case(b"transfer-encoding")
            || name.eq_ignore_ascii_case(b"expect")
            || name.eq_ignore_ascii_case(b"upgrade")
            || (name.eq_ignore_ascii_case(b"connection")
                && !header.value.eq_ignore_ascii_case(b"keep-alive"))
        {
            return Head::Unsupported;
        } else if name.eq_ignore_ascii_case(b"content-type") {
            content_type.get_or_insert(header.value);
        } else if name.eq_ignore_ascii_case(b"x-request-id") {
            client_id.get_or_insert(header.value);
        }
    }
    let json = content_type
        .filter(|value| value.iter().all(|&b| b == b'\t' || (32..127).contains(&b)))
        .and_then(|value| std::str::from_utf8(value).ok())
        .is_some_and(crate::context::is_json_media_type);
    let content_length = body_len.map(|len| len as u32);
    if let Some(cache) = cache {
        if head_len <= 1024
            && request.headers.iter().all(|h| {
                [
                    "host",
                    "content-type",
                    "content-length",
                    "connection",
                    "accept",
                    "accept-encoding",
                    "user-agent",
                ]
                .iter()
                .any(|name| h.name.eq_ignore_ascii_case(name))
            })
        {
            // Read the boundary after the parsed target, including when the parser accepted leading empty lines.
            let after_target = path.as_ptr().addr() - data.as_ptr().addr() + path.len();
            if let Some(end) = data[after_target..head_len]
                .iter()
                .position(|&b| b == b'\n')
            {
                cache.fields.clear();
                cache
                    .fields
                    .extend_from_slice(&data[after_target + end + 1..head_len]);
                cache.length = content_length;
                cache.json = json;
            }
        }
    }
    finish_head(
        data,
        head_len,
        method,
        path,
        content_length,
        json,
        client_id.and_then(crate::request_id::from_value),
    )
}

fn finish_head(
    data: &[u8],
    head_len: usize,
    method: &str,
    path: &str,
    content_length: Option<u32>,
    json: bool,
    request_id: Option<Arc<str>>,
) -> Head {
    let Ok(method) = Method::from_bytes(method.as_bytes()) else {
        return Head::Unsupported;
    };
    let bytes_to_read = content_length.unwrap_or(0) as usize;
    if bytes_to_read > data.len() - head_len {
        // Reject a bad target before waiting for its body, just as on the complete-request path.
        return if Uri::try_from(path).is_ok() {
            Head::Incomplete
        } else {
            Head::Unsupported
        };
    }
    // httparse borrows the target from data. Keep its position so ownership can move to the request buffer.
    let target_start = path.as_ptr().addr() - data.as_ptr().addr();
    Head::Complete(Parsed {
        matched_line: false,
        method,
        target: target_start..target_start + path.len(),
        head_len,
        body_len: bytes_to_read,
        content_length,
        json,
        request_id,
    })
}

/// The header map of a request head that [`parse_head`] accepted, built when a handler first asks for it.
pub(crate) fn build_headers(head: &Bytes) -> HeaderMap {
    let mut raw = [MaybeUninit::uninit(); MAX_HEADERS];
    let mut request = httparse::Request::new(&mut []);
    let mut headers = HeaderMap::new();
    if let Ok(httparse::Status::Complete(_)) = request.parse_with_uninit_headers(head, &mut raw) {
        headers.reserve(request.headers.len());
        for header in request.headers.iter() {
            // Both were accepted when the head was parsed; a header that is not is left out rather than guessed at.
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(header.name.as_bytes()),
                HeaderValue::from_maybe_shared(head.slice_ref(header.value)),
            ) {
                headers.append(name, value);
            }
        }
    }
    headers
}

/// A `Content-Length` value: digits only, and small enough to be a length.
fn content_length(value: &[u8]) -> Option<usize> {
    if value.is_empty() || value.len() > 9 || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    value.iter().try_fold(0usize, |len, digit| {
        Some(len * 10 + usize::from(digit - b'0'))
    })
}

/// A response written into the buffer, or one that Hyper has to write.
enum Encoded {
    /// The head is in the buffer; this is the body to write after it.
    Ready(crate::body::WireBody),
    Hyper(http::Response<HttpBody>),
}

/// Reuse the fixed wire fields of a buffered response with only a content type.
/// The body, request ID, date and connection state always belong to the current request.
#[derive(Default)]
struct CommonHead {
    status: Option<StatusCode>,
    length: usize,
    mime: Range<usize>,
    prefix: Vec<u8>,
}

impl CommonHead {
    fn encode_reply(
        &mut self,
        out: &mut Vec<u8>,
        response: Reply,
        is_head: bool,
        close: bool,
        request_id: &str,
    ) -> Encoded {
        match response {
            Reply::Missing(template, id) => {
                self.write(
                    out,
                    StatusCode::NOT_FOUND,
                    crate::response::ContentType::Problem.as_str().as_bytes(),
                    template.body_len(&id),
                    close,
                    request_id,
                );
                template.append(out, &id);
                Encoded::Ready(crate::body::WireBody::Bytes(Bytes::new()))
            }
            Reply::Buffered(response) => match response.into_standard() {
                Ok((status, kind, bytes)) => {
                    self.write(
                        out,
                        status,
                        kind.as_str().as_bytes(),
                        bytes.len(),
                        close,
                        request_id,
                    );
                    Encoded::Ready(bytes)
                }
                Err(response) => self.encode(out, response.into_http(), is_head, close, request_id),
            },
            Reply::Http(response) => self.encode(out, response, is_head, close, request_id),
        }
    }

    fn encode(
        &mut self,
        out: &mut Vec<u8>,
        response: http::Response<HttpBody>,
        is_head: bool,
        close: bool,
        request_id: &str,
    ) -> Encoded {
        let status = response.status();
        let fallback =
            |response, out: &mut Vec<u8>| encode(out, response, is_head, close, request_id);
        let Some(mime) = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .filter(|v| response.headers().len() == 1 && v.len() <= 128)
        else {
            return fallback(response, out);
        };
        let mime = mime.as_bytes();
        if is_head
            || status.is_informational()
            || status == StatusCode::NO_CONTENT
            || status == StatusCode::NOT_MODIFIED
        {
            return fallback(response, out);
        }
        let Some(length) = response.body().buffered_len() else {
            return fallback(response, out);
        };
        if status.canonical_reason().is_none() {
            return fallback(response, out);
        }
        self.write(out, status, mime, length, close, request_id);
        let (parts, body) = response.into_parts();
        let bytes = match body.into_wire_body() {
            Ok(bytes) => bytes,
            Err(body) => return fallback(http::Response::from_parts(parts, body), out),
        };
        Encoded::Ready(bytes)
    }

    fn write(
        &mut self,
        out: &mut Vec<u8>,
        status: StatusCode,
        mime: &[u8],
        length: usize,
        close: bool,
        request_id: &str,
    ) {
        if self.status != Some(status)
            || self.length != length
            || &self.prefix[self.mime.clone()] != mime
        {
            let reason = status.canonical_reason().unwrap_or_default();
            self.prefix.clear();
            self.prefix.extend_from_slice(b"HTTP/1.1 ");
            self.prefix.extend_from_slice(status.as_str().as_bytes());
            self.prefix.push(b' ');
            self.prefix.extend_from_slice(reason.as_bytes());
            self.prefix.extend_from_slice(b"\r\ncontent-type: ");
            let start = self.prefix.len();
            self.prefix.extend_from_slice(mime);
            self.mime = start..self.prefix.len();
            self.prefix.extend_from_slice(b"\r\ncontent-length: ");
            write_decimal(&mut self.prefix, length as u64);
            self.prefix.extend_from_slice(b"\r\nx-request-id: ");
            self.status = Some(status);
            self.length = length;
        }
        out.extend_from_slice(&self.prefix);
        out.extend_from_slice(request_id.as_bytes());
        out.extend_from_slice(b"\r\n");
        write_date(out);
        if close {
            out.extend_from_slice(b"connection: close\r\n");
        }
        out.extend_from_slice(b"\r\n");
    }
}

/// Writes the head of `response` into `out`, if the response is a plain buffered one.
fn encode(
    out: &mut Vec<u8>,
    response: http::Response<HttpBody>,
    is_head: bool,
    close: bool,
    request_id: &str,
) -> Encoded {
    let (parts, body) = response.into_parts();
    let status = parts.status;
    let reason = match status.canonical_reason() {
        Some(reason) if !status.is_informational() => reason,
        _ => return Encoded::Hyper(http::Response::from_parts(parts, body)),
    };
    let bytes = match body.into_wire_body() {
        Ok(bytes) => bytes,
        Err(body) => return Encoded::Hyper(http::Response::from_parts(parts, body)),
    };
    // 204 and 304 carry no body and no length; for `HEAD` the length is the one of the `GET` representation.
    let bodiless = status == StatusCode::NO_CONTENT || status == StatusCode::NOT_MODIFIED;
    let mut has_length = false;
    let mut has_date = false;
    out.extend_from_slice(b"HTTP/1.1 ");
    out.extend_from_slice(status.as_str().as_bytes());
    out.push(b' ');
    out.extend_from_slice(reason.as_bytes());
    out.extend_from_slice(b"\r\n");
    for (name, value) in &parts.headers {
        if *name == CONTENT_LENGTH {
            has_length = true;
        } else if *name == DATE {
            has_date = true;
        } else if *name == crate::request_id::HEADER_NAME {
            // The request's ID replaces whatever a handler put under this name; it is written below.
            continue;
        } else if *name == TRANSFER_ENCODING || *name == CONNECTION || *name == UPGRADE {
            out.clear();
            return Encoded::Hyper(http::Response::from_parts(parts, HttpBody::from(bytes)));
        }
        out.extend_from_slice(name.as_str().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    // A length the handler set must be the length of what is written, or the next response would start in the wrong
    // place; a mismatch is left to Hyper.
    let length_matches = !has_length
        || is_head
        || parts
            .headers
            .get(CONTENT_LENGTH)
            .is_some_and(|v| content_length(v.as_bytes()) == Some(bytes.len()));
    let well_formed = length_matches
        && if bodiless {
            bytes.is_empty() && !has_length
        } else if is_head {
            bytes.is_empty() && has_length
        } else {
            true
        };
    if !well_formed {
        out.clear();
        return Encoded::Hyper(http::Response::from_parts(parts, HttpBody::from(bytes)));
    }
    out.extend_from_slice(b"x-request-id: ");
    out.extend_from_slice(request_id.as_bytes());
    out.extend_from_slice(b"\r\n");
    if !bodiless && !is_head && !has_length {
        out.extend_from_slice(b"content-length: ");
        write_decimal(out, bytes.len() as u64);
        out.extend_from_slice(b"\r\n");
    }
    if !has_date {
        write_date(out);
    }
    if close {
        out.extend_from_slice(b"connection: close\r\n");
    }
    out.extend_from_slice(b"\r\n");
    Encoded::Ready(bytes)
}

fn write_decimal(out: &mut Vec<u8>, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[at..]);
}

thread_local! {
    /// The `Date` header line of the current second: formatting it is done once per second per thread.
    static DATE_LINE: RefCell<(u64, [u8; DATE_LINE_LEN])> = const { RefCell::new((0, [0; DATE_LINE_LEN])) };
}

/// `date: ` + an IMF-fixdate (always 29 bytes) + CRLF.
const DATE_LINE_LEN: usize = 6 + 29 + 2;

fn write_date(out: &mut Vec<u8>) {
    let now = SystemTime::now();
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    DATE_LINE.with(|cell| {
        let mut cached = cell.borrow_mut();
        if cached.0 != seconds || cached.0 == 0 {
            let formatted = httpdate::fmt_http_date(now);
            let mut line = [0u8; DATE_LINE_LEN];
            line[..6].copy_from_slice(b"date: ");
            // An IMF-fixdate has a fixed length; anything else leaves the line empty rather than corrupt.
            if formatted.len() == 29 {
                line[6..35].copy_from_slice(formatted.as_bytes());
                line[35..].copy_from_slice(b"\r\n");
                *cached = (seconds, line);
            }
        }
        if cached.0 != 0 {
            out.extend_from_slice(&cached.1);
        }
    });
}

/// Writes a response: its head (already in `head`) and its body, one call when it is small.
async fn write_response<IO>(io: &mut IO, head: &mut Vec<u8>, body: &[u8]) -> io::Result<()>
where
    IO: AsyncWrite + Unpin,
{
    if body.len() <= FLATTEN_LIMIT {
        head.extend_from_slice(body);
        io.write_all(head).await?;
    } else {
        io.write_all(head).await?;
        io.write_all(body).await?;
    }
    // A TLS stream buffers what it has encrypted until it is flushed; for a TCP stream this does nothing.
    io.flush().await
}

/// An IO that yields the bytes the loop has already read before it reads from the connection again.
pub(crate) struct Replay<IO> {
    prefix: Bytes,
    io: IO,
}

impl<IO> Replay<IO> {
    pub(crate) fn new(prefix: Bytes, io: IO) -> Self {
        Self { prefix, io }
    }
}

impl<IO: AsyncRead + Unpin> AsyncRead for Replay<IO> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if !self.prefix.is_empty() {
            let len = self.prefix.len().min(buf.remaining());
            let chunk = self.prefix.split_to(len);
            buf.put_slice(&chunk);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<IO: AsyncWrite + Unpin> AsyncWrite for Replay<IO> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// The Hyper service of a connection the loop gave up: it answers the first request with the response the handler
/// has already produced (if it has), and every later request through the connection's normal service.
pub(crate) struct Resume {
    service: ConnService,
    first: Mutex<Option<http::Response<HttpBody>>>,
    /// Cleared once `first` is used, so that the requests after it do not touch the lock.
    armed: AtomicBool,
}

impl Resume {
    pub(crate) fn new(service: ConnService, first: Option<http::Response<HttpBody>>) -> Self {
        Self {
            service,
            armed: AtomicBool::new(first.is_some()),
            first: Mutex::new(first),
        }
    }
}

pin_project! {
    #[project = ResumeProj]
    pub(crate) enum ResumeFuture {
        /// The response that was produced before Hyper took over.
        First { response: Option<http::Response<HttpBody>> },
        Next { #[pin] call: CallFuture },
    }
}

impl hyper::service::Service<http::Request<Incoming>> for Resume {
    type Response = http::Response<HttpBody>;
    type Error = Infallible;
    type Future = ResumeFuture;

    fn call(&self, request: http::Request<Incoming>) -> ResumeFuture {
        if self.armed.swap(false, Ordering::AcqRel) {
            let first = self
                .first
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(response) = first {
                // Hyper replays the request that was already answered; its body is drained and dropped.
                drop(request);
                return ResumeFuture::First {
                    response: Some(response),
                };
            }
        }
        ResumeFuture::Next {
            call: self.service.call(request),
        }
    }
}

impl Future for ResumeFuture {
    type Output = Result<http::Response<HttpBody>, Infallible>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        match self.project() {
            ResumeProj::First { response } => {
                Poll::Ready(Ok(response.take().unwrap_or_else(|| {
                    // Polled again after completing: a contract violation by the caller, answered rather than panicked.
                    let mut gone = http::Response::new(HttpBody::empty());
                    *gone.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
                    gone
                })))
            }
            ResumeProj::Next { call } => call.poll(cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body::Frame;
    use http_body_util::StreamBody;
    use tokio::io::AsyncReadExt;

    fn parse(request: &str) -> Head {
        parse_head(
            &Bytes::copy_from_slice(request.as_bytes()),
            &ServerConfig::default(),
        )
    }

    fn complete(request: &str) -> Parsed {
        match parse(request) {
            Head::Complete(parsed) => parsed,
            Head::Incomplete => panic!("incomplete: {request:?}"),
            Head::Unsupported => panic!("unsupported: {request:?}"),
        }
    }

    fn unsupported(request: &str) -> bool {
        matches!(parse(request), Head::Unsupported)
    }

    #[test]
    fn repeated_fields_do_not_reuse_the_target_method_or_body() {
        let config = ServerConfig::default();
        let mut cache = HeaderCache::default();
        for (verb, target, body) in [("POST", "/a", "abc"), ("PUT", "/b?q=2", "xyz")] {
            let wire = format!(
                "{verb} {target} HTTP/1.1\r\nHost: t\r\nContent-Length: 3\r\nContent-Type: application/json\r\n\r\n{body}"
            );
            let Head::Complete(parsed) = cache.parse(wire.as_bytes(), &config, None) else {
                panic!("complete framed request expected");
            };
            assert_eq!(parsed.method.as_str(), verb);
            assert_eq!(&wire[parsed.target], target);
            assert_eq!(
                &wire[parsed.head_len..parsed.head_len + parsed.body_len],
                body
            );
            assert!(parsed.json);
            assert!(!cache.fields.is_empty());
        }
        let incomplete = b"PUT /b HTTP/1.1\r\nHost: t\r\nContent-Length: 3\r\nContent-Type: application/json\r\n\r\nx";
        assert!(matches!(
            cache.parse(incomplete, &config, None),
            Head::Incomplete
        ));
        let changed = b"GET /fresh HTTP/1.1\r\nHost: t\r\nX-Request-Id: unique\r\n\r\n";
        let Head::Complete(parsed) = cache.parse(changed, &config, None) else {
            panic!("valid head")
        };
        assert_eq!(parsed.request_id.as_deref(), Some("unique"));
        assert_eq!(parsed.body_len, 0);
        assert!(!parsed.json);
    }

    #[test]
    fn content_length_accepts_plain_digits_only() {
        assert_eq!(content_length(b"0"), Some(0));
        assert_eq!(content_length(b"0042"), Some(42));
        assert_eq!(content_length(b"999999999"), Some(999_999_999));
        for bad in [
            &b""[..],
            b"+1",
            b"-1",
            b"1 ",
            b" 1",
            b"1,2",
            b"0x10",
            b"1e3",
            b"9999999999",
        ] {
            assert_eq!(
                content_length(bad),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn decimals_are_written_without_formatting_machinery() {
        for value in [0u64, 7, 10, 99, 100, 123_456_789, u64::MAX] {
            let mut out = Vec::new();
            write_decimal(&mut out, value);
            assert_eq!(out, value.to_string().as_bytes());
        }
    }

    #[test]
    fn the_date_line_is_a_complete_imf_fixdate_and_stable_within_a_second() {
        let mut first = Vec::new();
        write_date(&mut first);
        assert_eq!(first.len(), DATE_LINE_LEN);
        let text = std::str::from_utf8(&first).unwrap();
        assert!(
            text.starts_with("date: ") && text.ends_with(" GMT\r\n"),
            "{text:?}"
        );
        assert!(httpdate::parse_http_date(&text[6..35]).is_ok(), "{text:?}");
    }

    #[test]
    fn a_simple_request_is_taken_with_its_headers_and_body_length() {
        let request = "POST /items?x=1 HTTP/1.1\r\nHost: t\r\nX-Multi: a\r\nX-Multi: b\r\nContent-Length: 7\r\nConnection: Keep-Alive\r\n\r\npayload";
        let parsed = complete(request);
        assert_eq!(parsed.method, Method::POST);
        assert_eq!(&request[parsed.target], "/items?x=1");
        assert_eq!(parsed.body_len, 7);
        assert_eq!(parsed.content_length, Some(7));
        let head = Bytes::from_static(&request.as_bytes()[..parsed.head_len]);
        let headers = build_headers(&head);
        assert_eq!(headers.get_all("x-multi").iter().count(), 2);
        assert_eq!(headers.get("host").unwrap(), "t");
        assert_eq!(headers.len(), 5);
        let without = complete("GET / HTTP/1.1\r\n\r\n");
        assert_eq!((without.head_len, without.body_len), (18, 0));
    }

    #[test]
    fn requests_the_loop_does_not_understand_are_left_to_hyper() {
        for request in [
            "GET / HTTP/1.0\r\n\r\n",
            "GET http://example.test/ HTTP/1.1\r\n\r\n",
            "GET * HTTP/1.1\r\n\r\n",
            "CONNECT example.test:443 HTTP/1.1\r\n\r\n",
            "CONNECT /tunnel HTTP/1.1\r\n\r\n",
            "GET / HTTP/1.1\r\nConnection: close\r\n\r\n",
            "GET / HTTP/1.1\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n",
            "GET / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nExpect: 100-continue\r\nContent-Length: 1\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: +1\r\n\r\n",
            "POST / HTTP/1.1\r\nContent-Length: 40000\r\n\r\n",
            "GET / HTTP/1.1\r\nBad Header: x\r\n\r\n",
            "GET / HTTP/1.1\r\nX: \x01\r\n\r\n",
            "G\u{e9}T / HTTP/1.1\r\n\r\n",
            "\x16\x03\x01\x02\x00\x01\x00",
        ] {
            assert!(unsupported(request), "{request:?}");
        }
        // More headers than the loop keeps, and a head over the configured size.
        let many: String = (0..=MAX_HEADERS).map(|i| format!("X-{i}: v\r\n")).collect();
        assert!(unsupported(&format!("GET / HTTP/1.1\r\n{many}\r\n")));
        let small = ServerConfig {
            max_header_bytes: 8192,
            ..ServerConfig::default()
        };
        let huge = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(9000));
        assert!(matches!(
            parse_head(&Bytes::from(huge), &small),
            Head::Unsupported
        ));
    }

    #[test]
    fn a_head_that_is_not_complete_yet_is_waited_for() {
        for request in [
            "",
            "G",
            "GET / HTTP/1.1\r\nHost: t\r\n",
            "GET / HTTP/1.1\r\nHost: t\r\n\r",
            "POST / HTTP/1.1\r\nContent-Length: 7\r\n\r\nabc",
        ] {
            assert!(matches!(parse(request), Head::Incomplete), "{request:?}");
        }
    }

    fn response(status: u16, body: HttpBody) -> http::Response<HttpBody> {
        http::Response::builder().status(status).body(body).unwrap()
    }

    #[test]
    fn cached_response_fields_follow_the_current_body_and_headers() {
        let mut cache = CommonHead::default();
        for (status, mime, body, id) in [
            (200, "text/plain", "one", "first"),
            (200, "text/plain", "two", "second"),
            (201, "application/json", "12345", "third"),
            (200, "application/json", "0", "fourth"),
        ] {
            let mut reply = response(status, HttpBody::from(body));
            reply
                .headers_mut()
                .insert(http::header::CONTENT_TYPE, HeaderValue::from_static(mime));
            let mut out = Vec::new();
            let Encoded::Ready(actual) = cache.encode(&mut out, reply, false, false, id) else {
                panic!("expected buffered response");
            };
            assert_eq!(&*actual, body.as_bytes());
            let text = head_text(&out);
            assert!(text.starts_with(&format!("HTTP/1.1 {status} ")));
            assert!(text.contains(&format!("content-type: {mime}\r\n")));
            assert!(text.contains(&format!("content-length: {}\r\n", body.len())));
            assert!(text.contains(&format!("x-request-id: {id}\r\n")));
        }
    }

    #[test]
    fn an_unusual_status_keeps_the_deferred_content_type_on_handover() {
        let mut cache = CommonHead::default();
        let mut out = Vec::new();
        let response =
            crate::response::IntoResponse::into_response(crate::response::Json("custom"))
                .with_status(StatusCode::from_u16(599).unwrap());
        let Err(response) = response.into_standard() else {
            panic!("unusual status needs full HTTP encoding")
        };
        let Encoded::Hyper(reply) =
            cache.encode(&mut out, response.into_http(), false, false, "rid")
        else {
            panic!("unknown status reason goes to Hyper");
        };
        assert_eq!(
            reply.headers()[http::header::CONTENT_TYPE],
            "application/json"
        );
    }

    fn head_text(out: &[u8]) -> String {
        String::from_utf8(out.to_vec()).unwrap()
    }

    #[test]
    fn a_buffered_response_gets_a_length_a_date_and_its_headers_in_order() {
        let mut out = Vec::new();
        let mut reply = response(200, HttpBody::from("pong"));
        reply
            .headers_mut()
            .insert("x-one", HeaderValue::from_static("1"));
        reply
            .headers_mut()
            .append("x-two", HeaderValue::from_static("a"));
        reply
            .headers_mut()
            .append("x-two", HeaderValue::from_static("b"));
        let Encoded::Ready(body) = encode(&mut out, reply, false, false, "rid") else {
            panic!("a buffered response is written here");
        };
        assert_eq!(&*body, b"pong");
        let text = head_text(&out);
        assert!(text.starts_with(
            "HTTP/1.1 200 OK\r\nx-one: 1\r\nx-two: a\r\nx-two: b\r\nx-request-id: rid\r\ncontent-length: 4\r\ndate: "
        ));
        assert!(text.ends_with(" GMT\r\n\r\n"), "{text:?}");
        assert!(!text.contains("connection"));

        // The server wants the connection closed after this one.
        out.clear();
        let Encoded::Ready(_) = encode(
            &mut out,
            response(200, HttpBody::empty()),
            false,
            true,
            "rid",
        ) else {
            panic!("an empty response is written here");
        };
        let text = head_text(&out);
        assert!(text.contains("content-length: 0\r\n") && text.contains("connection: close\r\n"));
    }

    #[test]
    fn the_request_id_header_is_the_requests_and_replaces_the_handlers() {
        let mut out = Vec::new();
        let mut reply = response(200, HttpBody::from("x"));
        reply
            .headers_mut()
            .insert("x-request-id", HeaderValue::from_static("from-handler"));
        assert!(matches!(
            encode(&mut out, reply, false, false, "rid-1"),
            Encoded::Ready(_)
        ));
        let text = head_text(&out);
        assert_eq!(text.matches("x-request-id").count(), 1, "{text:?}");
        assert!(text.contains("x-request-id: rid-1\r\n"));
    }

    #[test]
    fn the_headers_a_request_gets_when_asked_for_are_the_ones_on_the_wire() {
        let request = "GET /a?b=1 HTTP/1.1\r\nHost: t\r\nX-Custom-Thing: 1\r\nAccept: */*\r\nContent-Type: Application/Vnd.Api+JSON; charset=utf-8\r\nX-Request-Id: client-7\r\nX-Empty:\r\n\r\n";
        let parsed = complete(request);
        assert!(
            parsed.json,
            "an `application/*+json` type, whatever its case, is JSON"
        );
        assert_eq!(parsed.request_id.as_deref(), Some("client-7"));
        let headers = build_headers(&Bytes::from_static(&request.as_bytes()[..parsed.head_len]));
        let seen: Vec<_> = headers
            .iter()
            .map(|(n, v)| (n.as_str().to_owned(), v.to_str().unwrap().to_owned()))
            .collect();
        assert_eq!(seen.len(), 6);
        assert!(seen.contains(&("x-custom-thing".into(), "1".into())));
        assert!(seen.contains(&("x-empty".into(), String::new())));
        // Not JSON, or not valid as an ID: no hint.
        let plain = complete(
            "GET / HTTP/1.1\r\nContent-Type: text/plain\r\nX-Request-Id: not valid!\r\n\r\n",
        );
        assert!(!plain.json && plain.request_id.is_none());
        // The first of two `Content-Type` headers decides, as `HeaderMap::get` does.
        let two = complete(
            "GET / HTTP/1.1\r\nContent-Type: text/plain\r\nContent-Type: application/json\r\n\r\n",
        );
        assert!(!two.json);
    }

    #[test]
    fn what_httparse_accepts_as_a_header_name_or_value_http_accepts_too() {
        // The header map is built after the request was accepted, so the two parsers must not disagree.
        for byte in 0u8..=255 {
            for line in [
                [b"GET / HTTP/1.1\r\nx".as_slice(), &[byte], b": v\r\n\r\n"].concat(),
                [b"GET / HTTP/1.1\r\nx: v".as_slice(), &[byte], b"w\r\n\r\n"].concat(),
            ] {
                let mut raw = [httparse::EMPTY_HEADER; 4];
                let mut request = httparse::Request::new(&mut raw);
                if request
                    .parse(&line)
                    .is_ok_and(|status| status.is_complete())
                {
                    for header in request.headers.iter() {
                        assert!(
                            HeaderName::from_bytes(header.name.as_bytes()).is_ok(),
                            "byte {byte:#x}"
                        );
                        assert!(
                            HeaderValue::from_bytes(header.value).is_ok(),
                            "byte {byte:#x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_length_or_date_the_handler_set_is_kept() {
        let mut out = Vec::new();
        let mut reply = response(200, HttpBody::from("abc"));
        reply
            .headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from_static("3"));
        reply.headers_mut().insert(
            DATE,
            HeaderValue::from_static("Thu, 01 Jan 1970 00:00:00 GMT"),
        );
        assert!(matches!(
            encode(&mut out, reply, false, false, "rid"),
            Encoded::Ready(_)
        ));
        let text = head_text(&out);
        assert_eq!(text.matches("content-length").count(), 1);
        assert_eq!(text.matches("date:").count(), 1);
    }

    #[test]
    fn responses_only_hyper_can_write_are_handed_back_whole() {
        let stream =
            futures_util::stream::iter([Ok::<_, io::Error>(Frame::data(Bytes::from("x")))]);
        let streamed = response(200, HttpBody::new(StreamBody::new(stream)));
        let mut out = Vec::new();
        assert!(matches!(
            encode(&mut out, streamed, false, false, "rid"),
            Encoded::Hyper(_)
        ));
        assert!(out.is_empty());

        for name in [TRANSFER_ENCODING, CONNECTION, UPGRADE] {
            let mut reply = response(200, HttpBody::from("body"));
            reply
                .headers_mut()
                .insert(name, HeaderValue::from_static("x"));
            let Encoded::Hyper(back) = encode(&mut out, reply, false, false, "rid") else {
                panic!("a handler-set framing header is Hyper's business");
            };
            assert!(out.is_empty(), "nothing is left in the buffer");
            assert_eq!(back.status(), 200);
            assert!(matches!(back.into_body().into_buffered(), Ok(bytes) if bytes == "body"));
        }
        for status in [100, 101, 299] {
            assert!(matches!(
                encode(
                    &mut out,
                    response(status, HttpBody::empty()),
                    false,
                    false,
                    "rid"
                ),
                Encoded::Hyper(_)
            ));
        }
    }

    #[test]
    fn a_length_that_is_not_the_body_s_length_is_left_to_hyper() {
        let mut out = Vec::new();
        for (declared, body, ready) in [
            ("10", "abcdefghij", true),
            ("3", "abcdefghij", false),
            ("20", "abc", false),
            ("x", "abc", false),
        ] {
            let mut reply = response(200, HttpBody::from(body));
            reply
                .headers_mut()
                .insert(CONTENT_LENGTH, HeaderValue::from_str(declared).unwrap());
            let encoded = encode(&mut out, reply, false, false, "rid");
            assert_eq!(
                matches!(encoded, Encoded::Ready(_)),
                ready,
                "{declared} vs {body}"
            );
            if !ready {
                assert!(out.is_empty());
            }
            out.clear();
        }
    }

    #[test]
    fn bodiless_statuses_and_head_follow_the_framing_rules() {
        let mut out = Vec::new();
        assert!(matches!(
            encode(
                &mut out,
                response(204, HttpBody::empty()),
                false,
                false,
                "rid"
            ),
            Encoded::Ready(_)
        ));
        assert!(!head_text(&out).contains("content-length"));
        // A 204 with a body, or with a length, is not something to write as it is.
        out.clear();
        assert!(matches!(
            encode(
                &mut out,
                response(204, HttpBody::from("x")),
                false,
                false,
                "rid"
            ),
            Encoded::Hyper(_)
        ));
        let mut sized = response(304, HttpBody::empty());
        sized
            .headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from_static("0"));
        assert!(matches!(
            encode(&mut out, sized, false, false, "rid"),
            Encoded::Hyper(_)
        ));

        // `HEAD`: the length of the representation and no body; without a length, Hyper decides.
        let mut head = response(200, HttpBody::empty());
        head.headers_mut()
            .insert(CONTENT_LENGTH, HeaderValue::from_static("12"));
        out.clear();
        let Encoded::Ready(body) = encode(&mut out, head, true, false, "rid") else {
            panic!("HEAD with a length is written here");
        };
        assert!(body.is_empty());
        assert_eq!(head_text(&out).matches("content-length: 12").count(), 1);
        assert!(matches!(
            encode(
                &mut out,
                response(200, HttpBody::empty()),
                true,
                false,
                "rid"
            ),
            Encoded::Hyper(_)
        ));
    }

    #[tokio::test]
    async fn replay_yields_the_prefix_before_the_connection_in_any_read_size() {
        let (mut peer, ours) = tokio::io::duplex(64);
        let mut replay = Replay::new(Bytes::from_static(b"GET / HTTP/1.1\r\n"), ours);
        tokio::io::AsyncWriteExt::write_all(&mut peer, b"rest")
            .await
            .unwrap();
        drop(peer);
        let mut all = Vec::new();
        let mut small = [0u8; 5];
        loop {
            let n = replay.read(&mut small).await.unwrap();
            if n == 0 {
                break;
            }
            all.extend_from_slice(&small[..n]);
        }
        assert_eq!(all, b"GET / HTTP/1.1\r\nrest");
    }

    #[tokio::test]
    async fn a_huge_header_timeout_does_not_overflow_the_clock() {
        tokio::time::pause();
        let mut deadline = HeaderDeadline::new(Duration::MAX);
        let waker = futures_util::task::noop_waker();
        let mut cx = TaskContext::from_waker(&waker);
        assert!(deadline.poll(&mut cx).is_pending());
    }

    #[tokio::test]
    async fn the_header_deadline_waits_for_its_target_and_survives_being_moved_on() {
        tokio::time::pause();
        let mut deadline = HeaderDeadline::new(Duration::from_millis(100));
        let waker = futures_util::task::noop_waker();
        let mut cx = TaskContext::from_waker(&waker);
        assert!(deadline.poll(&mut cx).is_pending());
        tokio::time::advance(Duration::from_millis(60)).await;
        assert!(deadline.poll(&mut cx).is_pending());
        // The request completes; the next wait gets a new, later deadline, and the timer is moved rather than fired.
        deadline.finish();
        tokio::time::advance(Duration::from_millis(60)).await;
        assert!(deadline.poll(&mut cx).is_pending(), "a new clock started");
        tokio::time::advance(Duration::from_millis(99)).await;
        assert!(deadline.poll(&mut cx).is_pending());
        tokio::time::advance(Duration::from_millis(2)).await;
        assert!(deadline.poll(&mut cx).is_ready());
    }
}
