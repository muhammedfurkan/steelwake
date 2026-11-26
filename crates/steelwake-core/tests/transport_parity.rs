//! The network server answers common requests through a short path (`fast.rs`); the in-process client always uses the
//! general pipeline. Both must produce the same response: status, every header (except the ones that differ per
//! request) and body, including for errors, `HEAD`, `OPTIONS`, 404 and 405.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

mod common;

use std::collections::BTreeMap;

use http::Method;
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
