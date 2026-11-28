//! `Debug` output of request and response types must not carry credentials.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use http::{HeaderName, HeaderValue};
use steelwake_core::prelude::*;
use steelwake_testing::{TestClient, TestServer};

const BEARER: &str = "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig-s3cr3t";
const COOKIE: &str = "sid=c00kie-s3cr3t; theme=dark";
const PROXY: &str = "Basic cHJveHk6cHctcHJveHk=";

fn assert_clean(text: &str) {
    for secret in ["s3cr3t", "cHJveHk6", "payload", "dark"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

fn app() -> App {
    let mut app = App::new();
    // The Debug text of the context before anything asked for the headers, then after.
    app.get("/debug", |ctx: Context| async move {
        let before = format!("{ctx:?}");
        let _ = ctx.headers().len();
        format!("{before}\n{ctx:?}\n{:?}", *ctx)
    })
    .unwrap();
    app.get("/response", || async {
        let response = Response::new("body").with_header(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("sid=c00kie-s3cr3t; HttpOnly"),
        );
        format!("{response:?}")
    })
    .unwrap();
    app.get("/error", || async {
        let error = AppError::forbidden("no").with_header(
            HeaderName::from_static("set-cookie"),
            HeaderValue::from_static("sid=c00kie-s3cr3t"),
        );
        Ok::<_, AppError>(format!("{error:?}"))
    })
    .unwrap();
    app
}

fn secrets(request: steelwake_testing::RequestBuilder) -> steelwake_testing::RequestBuilder {
    request
        .header("authorization", BEARER)
        .header("proxy-authorization", PROXY)
        .header("cookie", COOKIE)
        .header("x-visible", "shown")
}

#[tokio::test]
async fn debug_of_a_context_hides_credentials_in_process() {
    let client = TestClient::new(&app().build().await.unwrap());
    let text = secrets(client.get("/debug")).send().await.unwrap().text();
    assert_clean(&text);
    assert!(text.contains("<redacted>"), "{text}");
    assert!(
        text.contains("x-visible") && text.contains("shown"),
        "{text}"
    );
}

#[tokio::test]
async fn debug_of_a_context_hides_credentials_over_a_socket_with_lazy_headers() {
    let server = TestServer::start(app()).await.unwrap();
    let text = secrets(server.get("/debug")).send().await.unwrap().text();
    assert_clean(&text);
    assert!(
        text.contains("Lazy"),
        "the short path keeps the head lazy: {text}"
    );
    assert!(text.contains("<redacted>"), "{text}");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn debug_of_a_response_and_an_error_hides_set_cookie() {
    let client = TestClient::new(&app().build().await.unwrap());
    for path in ["/response", "/error"] {
        let text = client.get(path).send().await.unwrap().text();
        assert_clean(&text);
        assert!(text.contains("<redacted>"), "{path}: {text}");
    }
}
