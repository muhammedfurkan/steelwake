//! Attacks on HTTP/1.1 framing and on body/query parsing, over a real socket. The adapter is `hyper`; these tests do
//! not prove `hyper` correct, they pin the behaviour Steelwake relies on, so that a dependency update that changes it fails here.
//!
//! The central invariant for request smuggling: **a request body is never interpreted as a second request**, and an ambiguous
//! message (conflicting lengths, obfuscated `Transfer-Encoding`) is refused with a 4xx and the connection closed, or framed
//! exactly the way the RFC says (chunked wins). The `/smuggled` route counts how often it is reached.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde::Deserialize;
use steelwake_core::prelude::*;
use steelwake_testing::TestServer;

struct Hits(Arc<AtomicUsize>);

#[derive(Debug, Deserialize)]
struct Probe {
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Q {
    #[allow(dead_code)]
    a: Option<String>,
    #[allow(dead_code)]
    n: Option<u32>,
}

async fn len(mut ctx: Context) -> Result<String> {
    Ok(ctx.bytes().await?.len().to_string())
}

async fn smuggled(Service(hits): Service<Hits>) -> &'static str {
    hits.0.fetch_add(1, Ordering::SeqCst);
    "smuggled"
}

async fn json(Body(_): Body<Probe>) -> &'static str {
    "ok"
}

async fn query(Query(_): Query<Q>) -> &'static str {
    "ok"
}

async fn header_echo(ctx: Context) -> String {
    ctx.headers()
        .get("x-probe")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("none")
        .to_owned()
}

async fn start() -> (TestServer, Arc<AtomicUsize>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut app = App::new();
    app.provide(Hits(Arc::clone(&counter))).unwrap();
    app.post("/len", len).unwrap();
    app.get("/smuggled", smuggled).unwrap();
    app.get("/ok", || async { "fine" }).unwrap();
    app.post("/json", json).unwrap();
    app.get("/query", query).unwrap();
    app.get("/header", header_echo).unwrap();
    let server = TestServer::start(app).await.unwrap();
    (server, counter)
}

/// Sends `bytes`; a server that closes the connection while we are still writing (it refused the message early) is a valid
/// outcome and yields no output.
async fn send(server: &TestServer, bytes: &[u8]) -> Vec<u8> {
    server
        .raw(bytes, Duration::from_secs(2))
        .await
        .unwrap_or_default()
}

/// Status codes of every response on the connection, in order. (Scans for the status-line prefix instead of splitting on
/// CRLF: a response whose body has no trailing newline is directly followed by the next status line.)
fn statuses(out: &[u8]) -> Vec<u16> {
    let text = String::from_utf8_lossy(out);
    let mut codes = Vec::new();
    let mut rest: &str = &text;
    while let Some(at) = rest.find("HTTP/1.1 ") {
        let after = &rest[at + 9..];
        if let Some(code) = after.get(..3).and_then(|c| c.parse::<u16>().ok()) {
            codes.push(code);
        }
        rest = after;
    }
    codes
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

async fn still_serves(server: &TestServer) {
    let res = server.get("/ok").send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200, "the server survived the attack");
    assert_eq!(res.text(), "fine");
}

// ---- request smuggling --------------------------------------------------------------------------------------------------

#[tokio::test]
async fn conflicting_content_lengths_are_refused() {
    let (server, hits) = start().await;
    for (name, request) in [
        (
            "two different values",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nContent-Length: 5\r\n\r\nabcde",
        ),
        (
            "list of different values",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 3, 5\r\n\r\nabcde",
        ),
        (
            "plus sign",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: +3\r\n\r\nabc",
        ),
        (
            "negative",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: -1\r\n\r\nabc",
        ),
        (
            "hexadecimal",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 0x3\r\n\r\nabc",
        ),
        (
            "trailing text",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 3abc\r\n\r\nabc",
        ),
        (
            "empty",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length:\r\n\r\nabc",
        ),
        (
            "overflow",
            "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 99999999999999999999999\r\n\r\nabc",
        ),
    ] {
        let out = send(&server, request.as_bytes()).await;
        let codes = statuses(&out);
        assert!(
            codes.first().is_some_and(|c| (400..500).contains(c)),
            "{name}: expected a 4xx, got {codes:?}\n{}",
            text(&out)
        );
        assert!(
            !text(&out).contains("\r\n\r\n3") && !text(&out).contains("\r\n\r\n5"),
            "{name}: the body was not measured"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    still_serves(&server).await;
}

#[tokio::test]
async fn content_length_with_transfer_encoding_never_uses_the_content_length() {
    let (server, hits) = start().await;
    // Under chunked framing the body is `abc` (3 bytes). A server that trusted Content-Length: 5 would report 5 and treat the
    // remainder as the start of a new request.
    let request = "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n";
    let out = send(&server, request.as_bytes()).await;
    let body = text(&out);
    let codes = statuses(&out);
    let refused = codes.first().is_some_and(|c| (400..500).contains(c));
    let chunked_won = codes.first() == Some(&200) && body.contains("\r\n\r\n3");
    assert!(
        refused || chunked_won,
        "framing must be refused or chunked: {codes:?}\n{body}"
    );
    assert!(!body.contains("\r\n\r\n5"), "Content-Length must not win");

    // The classic CL.TE probe: the "second request" sits after the terminating chunk. With chunked framing it IS a second,
    // pipelined request (legitimate); with CL framing (the attack) it would be swallowed or mis-parsed. Either the server refuses
    // the message, or it answers exactly two requests in order.
    let before = hits.load(Ordering::SeqCst);
    let request = "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 6\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\nGET /smuggled HTTP/1.1\r\nHost: x\r\n\r\n";
    let out = send(&server, request.as_bytes()).await;
    let codes = statuses(&out);
    let refused = codes.first().is_some_and(|c| (400..500).contains(c));
    // Observed: chunked framing wins (empty body, answer "0"), the response says `connection: close`, and the bytes after the
    // message are NOT served as a second request. Refusing, or serving exactly two requests, would also be consistent.
    let closed_after_first = codes == vec![200]
        && text(&out)
            .to_ascii_lowercase()
            .contains("connection: close");
    assert!(
        refused || closed_after_first || codes == vec![200, 200],
        "got {codes:?}\n{}",
        text(&out)
    );
    if refused || closed_after_first {
        assert_eq!(
            hits.load(Ordering::SeqCst),
            before,
            "a message with both lengths must not leak a second request"
        );
    }
    still_serves(&server).await;
}

#[tokio::test]
async fn obfuscated_or_unknown_transfer_encodings_are_refused_or_framed_as_chunked() {
    let (server, hits) = start().await;
    // (name, header, framed as chunked?) Observed behaviour of the pinned `hyper`: when `chunked` is the final coding the
    // message is framed as chunked (RFC 9112 §6.1) even if the list is odd (`chunked, chunked`, `identity, chunked`); every
    // other irregularity is a 400. The odd-but-chunked cases are NOT a smuggling vector in Steelwake itself (the framing is
    // unambiguous), but a front proxy that frames them differently would disagree with Steelwake: normalise `Transfer-Encoding` at
    // the proxy (documented in SECURITY.md).
    let cases = [
        (
            "space before the colon",
            "Transfer-Encoding : chunked",
            false,
        ),
        (
            "tab before the colon",
            "Transfer-Encoding\t: chunked",
            false,
        ),
        ("chunked twice", "Transfer-Encoding: chunked, chunked", true),
        (
            "identity then chunked",
            "Transfer-Encoding: identity, chunked",
            true,
        ),
        (
            "chunked then gzip",
            "Transfer-Encoding: chunked, gzip",
            false,
        ),
        ("prefixed token", "Transfer-Encoding: xchunked", false),
        ("unknown coding", "Transfer-Encoding: gzip", false),
        ("vertical tab", "Transfer-Encoding: \x0bchunked", false),
        (
            "obs-fold obfuscation",
            "Transfer-Encoding:\r\n chunked",
            false,
        ),
    ];
    let mut chunked_cases = 0;
    for (name, header, framed_as_chunked) in cases {
        let request = format!(
            "POST /len HTTP/1.1\r\nHost: x\r\n{header}\r\n\r\n0\r\n\r\nGET /smuggled HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"
        );
        let out = send(&server, request.as_bytes()).await;
        let codes = statuses(&out);
        if framed_as_chunked {
            // Chunked framing: an empty POST body, then a genuine second request.
            assert_eq!(codes, vec![200, 200], "{name}\n{}", text(&out));
            chunked_cases += 1;
        } else {
            assert_eq!(
                codes,
                vec![400],
                "{name}: refused with one 400 and the connection closed\n{}",
                text(&out)
            );
        }
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        chunked_cases,
        "only the chunked-framed messages reached the second request"
    );
    still_serves(&server).await;
}

#[tokio::test]
async fn chunked_bodies_are_framed_strictly() {
    let (server, hits) = start().await;
    let ok = send(
        &server,
        b"POST /len HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3;ext=1\r\nabc\r\n4\r\ndefg\r\n0\r\nTrailer-X: y\r\n\r\n",
    )
    .await;
    assert_eq!(statuses(&ok), vec![200]);
    assert!(
        text(&ok).contains("\r\n\r\n7"),
        "chunk extensions and trailers are tolerated, the body is 7 bytes"
    );

    for (name, body) in [
        ("size not hex", "zz\r\nabc\r\n0\r\n\r\n"),
        ("size overflow", "FFFFFFFFFFFFFFFFFF\r\nabc\r\n0\r\n\r\n"),
        ("negative size", "-3\r\nabc\r\n0\r\n\r\n"),
        ("chunk longer than its size", "2\r\nabcdef\r\n0\r\n\r\n"),
        ("missing CRLF after data", "3\r\nabcX0\r\n\r\n"),
        ("bare LF as chunk terminator", "3\nabc\n0\n\n"),
    ] {
        let request = format!(
            "POST /len HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{body}"
        );
        let out = send(&server, request.as_bytes()).await;
        let codes = statuses(&out);
        assert!(
            codes.is_empty() || codes.iter().all(|c| (400..500).contains(c)),
            "{name}: a malformed chunked body must not be a success: {codes:?}\n{}",
            text(&out)
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    still_serves(&server).await;
}

#[tokio::test]
async fn a_body_is_never_parsed_as_the_next_request_but_real_pipelining_works() {
    let (server, hits) = start().await;
    // The body of the first request *looks* like a request. It must stay body.
    let hidden = "GET /smuggled HTTP/1.1\r\nHost: x\r\n\r\n";
    let request = format!(
        "POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n{hidden}GET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        hidden.len()
    );
    let out = send(&server, request.as_bytes()).await;
    assert_eq!(
        statuses(&out),
        vec![200, 200],
        "the POST, then the genuine pipelined GET"
    );
    assert!(
        text(&out).contains(&hidden.len().to_string()),
        "the POST saw its whole body"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "the request-shaped body was never routed"
    );

    // Genuine pipelining keeps order.
    let out = send(
        &server,
        b"GET /ok HTTP/1.1\r\nHost: x\r\n\r\nGET /smuggled HTTP/1.1\r\nHost: x\r\n\r\nGET /ok HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(statuses(&out), vec![200, 200, 200]);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    still_serves(&server).await;
}

// ---- request line and header syntax -------------------------------------------------------------------------------------

#[tokio::test]
async fn malformed_request_lines_and_headers_are_client_errors_never_server_errors() {
    let (server, hits) = start().await;
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("HTTP/0.9 style", b"GET /smuggled\r\n\r\n".to_vec()),
        (
            "unknown version",
            b"GET /smuggled HTTP/9.9\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "lowercase method",
            b"get /smuggled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "space in the target",
            b"GET /smug gled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "double space",
            b"GET  /smuggled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "NUL in the target",
            b"GET /smug\x00gled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "control byte in the target",
            b"GET /smug\x01gled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "raw non-ASCII target",
            b"GET /sm\xff\xfegled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "obs-fold continuation",
            b"GET /ok HTTP/1.1\r\nHost: x\r\nX-A: 1\r\n  folded\r\n\r\n".to_vec(),
        ),
        (
            "header without a colon",
            b"GET /ok HTTP/1.1\r\nHost: x\r\nNoColon\r\n\r\n".to_vec(),
        ),
        (
            "space in a header name",
            b"GET /ok HTTP/1.1\r\nHost: x\r\nX A: 1\r\n\r\n".to_vec(),
        ),
        (
            "NUL in a header value",
            b"GET /ok HTTP/1.1\r\nHost: x\r\nX-A: a\x00b\r\n\r\n".to_vec(),
        ),
        (
            "bare CR in a header value",
            b"GET /ok HTTP/1.1\r\nHost: x\r\nX-A: a\rb\r\n\r\n".to_vec(),
        ),
        (
            "empty header name",
            b"GET /ok HTTP/1.1\r\nHost: x\r\n: v\r\n\r\n".to_vec(),
        ),
        (
            "CONNECT",
            b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test:443\r\n\r\n".to_vec(),
        ),
        ("TRACE", b"TRACE /ok HTTP/1.1\r\nHost: x\r\n\r\n".to_vec()),
        (
            "absolute-form to another host",
            b"GET http://evil.example.test/smuggled HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        (
            "asterisk form",
            b"GET * HTTP/1.1\r\nHost: x\r\n\r\n".to_vec(),
        ),
        ("only a method", b"GET\r\n\r\n".to_vec()),
        (
            "garbage",
            vec![0xde, 0xad, 0xbe, 0xef, 0x0d, 0x0a, 0x0d, 0x0a],
        ),
        (
            "TLS ClientHello on a plain port",
            vec![0x16, 0x03, 0x01, 0x00, 0x05, 0x01, 0x00, 0x00, 0x01, 0x03],
        ),
    ];
    for (name, request) in cases {
        let out = send(&server, &request).await;
        let codes = statuses(&out);
        assert!(
            codes.iter().all(|c| *c < 500 || *c == 501 || *c == 505),
            "{name}: the server must not answer 5xx (other than 501/505): {codes:?}\n{}",
            text(&out)
        );
    }
    // Whatever each case did, none of them reached the guarded route through a mis-parse. (`/smuggled` itself is a legitimate
    // route; the only case that targets it with valid syntax is absolute-form, which is routed by *path*, never by host.)
    assert!(
        hits.load(Ordering::SeqCst) <= 1,
        "at most the absolute-form request may reach the route"
    );
    still_serves(&server).await;
}

#[tokio::test]
async fn header_flooding_and_giant_lines_are_bounded() {
    let (server, _) = start().await;
    // 20 000 small headers.
    let mut request = String::from("GET /ok HTTP/1.1\r\nHost: x\r\n");
    for i in 0..20_000 {
        request.push_str(&format!("X-{i}: v\r\n"));
    }
    request.push_str("\r\n");
    let out = send(&server, request.as_bytes()).await;
    let codes = statuses(&out);
    assert!(
        codes.first().is_none_or(|c| (400..500).contains(c)),
        "{codes:?}"
    );
    // A 1 MiB request target.
    let request = format!(
        "GET /{} HTTP/1.1\r\nHost: x\r\n\r\n",
        "a".repeat(1024 * 1024)
    );
    let out = send(&server, request.as_bytes()).await;
    let codes = statuses(&out);
    assert!(
        codes.first().is_none_or(|c| (400..500).contains(c)),
        "{codes:?}"
    );
    // Header injection through a *response* header cannot happen: the handler echoes a request header, and CR/LF cannot be in one.
    let out = send(&server, b"GET /header HTTP/1.1\r\nHost: x\r\nX-Probe: a%0d%0aSet-Cookie: pwned=1\r\nConnection: close\r\n\r\n").await;
    assert!(
        !text(&out)
            .to_ascii_lowercase()
            .contains("\r\nset-cookie: pwned"),
        "no header was injected"
    );
    still_serves(&server).await;
}

// ---- body and query parsing -----------------------------------------------------------------------------------------------

#[tokio::test]
async fn hostile_json_bodies_are_rejected_without_a_panic_or_a_5xx() {
    let (server, _) = start().await;
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let deep_object = format!("{}1{}", "{\"a\":".repeat(50_000), "}".repeat(50_000));
    let long_string = format!("{{\"name\":\"{}\"}}", "x".repeat(200_000));
    let many_keys = format!(
        "{{{}}}",
        (0..20_000)
            .map(|i| format!("\"k{i}\":{i}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let bodies: Vec<(&str, Vec<u8>)> = vec![
        ("100k nested arrays", deep.into_bytes()),
        ("50k nested objects", deep_object.into_bytes()),
        (
            "huge number",
            b"{\"name\":\"a\",\"n\":1e999999999}".to_vec(),
        ),
        (
            "invalid UTF-8 in a string",
            b"{\"name\":\"\xff\xfe\"}".to_vec(),
        ),
        ("lone surrogate escape", b"{\"name\":\"\\ud800\"}".to_vec()),
        ("BOM", b"\xef\xbb\xbf{\"name\":\"a\"}".to_vec()),
        (
            "duplicate keys",
            b"{\"name\":\"a\",\"name\":\"b\"}".to_vec(),
        ),
        ("trailing garbage", b"{\"name\":\"a\"} xyz".to_vec()),
        ("NUL byte", b"{\"name\":\"a\x00\"}".to_vec()),
        ("200 KB string", long_string.into_bytes()),
        ("20k keys", many_keys.into_bytes()),
        ("empty", Vec::new()),
        ("only whitespace", b"   \n\t ".to_vec()),
        ("null", b"null".to_vec()),
        ("array instead of object", b"[1,2,3]".to_vec()),
        ("wrong types", b"{\"name\":123,\"tags\":\"x\"}".to_vec()),
    ];
    for (name, body) in bodies {
        let mut request = format!(
            "POST /json HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(&body);
        let out = server.raw(&request, Duration::from_secs(5)).await.unwrap();
        let codes = statuses(&out);
        let ok_duplicates = matches!(name, "duplicate keys" | "huge number" | "200 KB string"); // unknown field / ignored value
        assert!(
            codes.len() == 1 && (codes[0] < 500) && (codes[0] != 200 || ok_duplicates),
            "{name}: expected one non-success, non-5xx answer, got {codes:?}\n{}",
            text(&out).chars().take(300).collect::<String>()
        );
    }
    still_serves(&server).await;
}

#[tokio::test]
async fn hostile_query_strings_and_headers_are_handled_without_a_5xx() {
    let (server, _) = start().await;
    let long = "a".repeat(60_000);
    let queries = [
        "a=%".to_owned(),
        "a=%zz".to_owned(),
        "a=%ff%fe".to_owned(),
        "n=-1".to_owned(),
        "n=99999999999999999999".to_owned(),
        "n=1&n=2".to_owned(),
        "a&a&a&a".to_owned(),
        "=&=&=".to_owned(),
        "a[]=1&a[b]=2".to_owned(),
        format!("a={long}"),
        "a=%00".to_owned(),
        "a=\u{202e}".to_owned().replace('\u{202e}', "%E2%80%AE"),
        "&&&&&".to_owned(),
        "n=1.5".to_owned(),
        "n=%2B1".to_owned(),
    ];
    for q in queries {
        let request = format!("GET /query?{q} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let out = send(&server, request.as_bytes()).await;
        let codes = statuses(&out);
        assert!(
            codes.len() == 1 && codes[0] < 500,
            "{:?}: {codes:?}\n{}",
            q.chars().take(40).collect::<String>(),
            text(&out).chars().take(200).collect::<String>()
        );
    }
    // Hostile header values reach the handler only after the transport accepted them; the handler never panics on them.
    for value in [
        "",
        " ",
        "\u{e9}".to_owned().as_str(),
        &"v".repeat(8_000),
        "a,b,c",
        "\"quoted\"",
        "a=b; c=d",
    ] {
        let request = format!(
            "GET /header HTTP/1.1\r\nHost: x\r\nX-Probe: {value}\r\nConnection: close\r\n\r\n"
        );
        let out = send(&server, request.as_bytes()).await;
        let codes = statuses(&out);
        assert!(codes.len() == 1 && codes[0] < 500, "{codes:?}");
    }
    still_serves(&server).await;
}

#[tokio::test]
async fn many_connections_with_junk_do_not_exhaust_the_server() {
    let (server, _) = start().await;
    let server = Arc::new(server);
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..200u32 {
        let server = Arc::clone(&server);
        tasks.spawn(async move {
            let junk: Vec<u8> = (0..64u32)
                .map(|j| ((i * 31 + j * 17) % 251) as u8)
                .collect();
            let _ = server.raw(&junk, Duration::from_millis(300)).await;
        });
    }
    while tasks.join_next().await.is_some() {}
    still_serves(&server).await;
}
