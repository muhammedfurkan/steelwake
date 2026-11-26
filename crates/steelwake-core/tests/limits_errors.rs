//! Body limits, content negotiation, error sanitisation and failure policies.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

mod common;

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use common::targets;
use serde_json::Value;
use steelwake_core::ServerConfig;
use steelwake_core::prelude::*;
use steelwake_testing::TestClient;
use tokio::sync::Notify;

fn code(res: &steelwake_testing::TestResponse) -> String {
    res.json::<Value>().unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn json_content_type_and_syntax_errors() {
    for (name, t) in targets(common::app).await {
        let res = t
            .post("/users")
            .body("{\"name\":\"x\"}")
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{name} (no content-type)"
        );
        assert_eq!(code(&res), "SWK-E141");

        let res = t
            .post("/users")
            .header("content-type", "text/plain")
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE, "{name}");

        let res = t
            .post("/users")
            .header("content-type", "application/json")
            .body("{not json")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(code(&res), "SWK-E102");

        let res = t
            .post("/users")
            .header("content-type", "application/json")
            .body("")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{name} (empty body)");
    }
}

#[tokio::test]
async fn json_shape_mismatch_is_422_and_never_echoes_input() {
    for (name, t) in targets(common::app).await {
        let res = t
            .post("/users")
            .header("content-type", "application/json")
            .body(r#"{"name": 12345, "password": "s3cr3t-value"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY, "{name}");
        assert_eq!(code(&res), "SWK-E150");
        assert!(!res.text().contains("s3cr3t-value"), "{name}");
        assert!(!res.text().contains("12345"), "{name}");

        // Domain-level 422 from the handler.
        let res = t
            .post("/users")
            .json(&serde_json::json!({"name": "  "}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY, "{name}");
    }
}

/// Tiny limits keep every over-limit payload inside the socket buffers, so the client always
/// finishes writing before the server closes and the response is observed deterministically.
fn small_limits_app() -> App {
    let mut config = ServerConfig::default();
    config.max_body_bytes = 4096;
    config.max_json_bytes = 1024;
    let mut app = App::with_config(config);
    app.post("/json", |Body(_): Body<serde_json::Value>| async { "ok" })
        .unwrap();
    app.post("/len", |mut ctx: Context| async move {
        Ok::<_, AppError>(ctx.bytes().await?.len().to_string())
    })
    .unwrap();
    app
}

#[tokio::test]
async fn oversized_json_is_413_by_declared_length_and_when_chunked() {
    for (name, t) in targets(small_limits_app).await {
        // JSON limit (1 KiB) is smaller than the body limit (4 KiB): 2 KiB of JSON is too large.
        let big = format!(r#"{{"k":"{}"}}"#, "a".repeat(2000));
        let res = t
            .post("/json")
            .header("content-type", "application/json")
            .body(big.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{name} (declared length)"
        );
        assert_eq!(code(&res), "SWK-E140");

        // Same payload without Content-Length (chunked).
        let chunks: Vec<Bytes> = big
            .as_bytes()
            .chunks(500)
            .map(Bytes::copy_from_slice)
            .collect();
        let res = t
            .post("/json")
            .header("content-type", "application/json")
            .chunked(chunks)
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{name} (chunked)"
        );

        // Under the limit still works.
        let ok = t
            .post("/json")
            .json(&serde_json::json!({"k": "v"}))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK, "{name}");
    }
}

#[tokio::test]
async fn raw_body_limit_applies_with_and_without_content_length() {
    for (name, t) in targets(small_limits_app).await {
        let ok = t.post("/len").body(vec![b'x'; 4096]).send().await.unwrap();
        assert_eq!(ok.text(), "4096", "{name} (exactly at the limit)");

        let res = t.post("/len").body(vec![b'x'; 4097]).send().await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{name} (declared, one byte over)"
        );

        let chunks: Vec<Bytes> = (0..5).map(|_| Bytes::from(vec![b'x'; 1000])).collect();
        let res = t.post("/len").chunked(chunks).send().await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::PAYLOAD_TOO_LARGE,
            "{name} (chunked, 5000 bytes)"
        );
        assert_eq!(code(&res), "SWK-E140");
    }
}

#[tokio::test]
async fn default_limits_accept_large_bodies_and_reject_huge_declared_ones_early() {
    for (name, t) in targets(common::app).await {
        let ok = t
            .post("/len")
            .body(vec![b'x'; 1_000_000])
            .send()
            .await
            .unwrap();
        assert_eq!(ok.text(), "1000000", "{name}");
    }
    // A declared 50 MiB body is refused from the headers alone, without the client sending it.
    let server = steelwake_testing::TestServer::start(common::app())
        .await
        .unwrap();
    let out = server
        .raw(
            b"POST /len HTTP/1.1\r\nHost: x\r\nContent-Length: 52428800\r\nConnection: close\r\n\r\n",
            Duration::from_millis(500),
        )
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&out).into_owned();
    assert!(text.starts_with("HTTP/1.1 413"), "{text}");
    assert!(text.contains("SWK-E140"));
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn internal_errors_and_panics_are_sanitised() {
    for (name, t) in targets(common::app).await {
        let res = t.get("/boom").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR, "{name}");
        assert_eq!(code(&res), "SWK-E170");
        let text = res.text();
        assert!(
            !text.contains("hunter2") && !text.contains("/srv/secret"),
            "{name}: {text}"
        );
        assert!(!text.contains("debug_cause"), "{name}");

        let res = t.get("/panic").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR, "{name}");
        assert!(!res.text().contains("secret-token-123"), "{name}");

        let res = t.get("/conflict").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::CONFLICT, "{name}");
        let body: Value = res.json().unwrap();
        assert_eq!(body["detail"], "email already exists");
        assert_eq!(body["code"], "SWK-E130");
    }
}

#[tokio::test]
async fn cause_exposure_is_an_explicit_opt_in() {
    let mut config = ServerConfig::default();
    config.expose_error_causes = true;
    let mut app = App::with_config(config);
    app.get("/boom", || async {
        Err::<String, _>(AppError::internal("db down"))
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.get("/boom").send().await.unwrap();
    assert_eq!(res.json::<Value>().unwrap()["debug_cause"], "db down");
}

#[tokio::test]
async fn serialization_failure_is_a_sanitised_500() {
    use std::collections::BTreeMap;
    // A map with non-string keys cannot be serialised to JSON.
    async fn bad_json() -> Json<BTreeMap<(u8, u8), u8>> {
        Json(BTreeMap::from([((1, 2), 3)]))
    }
    let mut app = App::new();
    app.get("/bad", bad_json).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.get("/bad").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(code(&res), "SWK-E170");
    assert_eq!(
        res.json::<Value>().unwrap()["detail"],
        "The response could not be serialised."
    );
}

#[tokio::test]
async fn body_can_only_be_read_once() {
    async fn twice(mut ctx: Context) -> Result<String> {
        let first = ctx.bytes().await?;
        let _second = ctx.bytes().await?;
        Ok(first.len().to_string())
    }
    let mut app = App::new();
    app.post("/twice", twice).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.post("/twice").body("abc").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(code(&res), "SWK-E171");
}

#[tokio::test(start_paused = true)]
async fn handler_deadline_yields_504_using_a_paused_clock() {
    let mut config = ServerConfig::default();
    config.handler_deadline = Duration::from_secs(1);
    let mut app = App::with_config(config);
    app.get("/slow", || async {
        tokio::time::sleep(Duration::from_secs(3600)).await;
        "never"
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.get("/slow").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(code(&res), "SWK-E181");
}

struct Gate {
    entered: Notify,
    release: Notify,
}

#[tokio::test]
async fn overload_is_shed_with_503_and_recovers() {
    async fn hold(Service(gate): Service<Gate>) -> &'static str {
        gate.entered.notify_one();
        gate.release.notified().await;
        "done"
    }
    let gate = Arc::new(Gate {
        entered: Notify::new(),
        release: Notify::new(),
    });
    let mut config = ServerConfig::default();
    config.max_in_flight = 1;
    let mut app = App::with_config(config);
    app.provide_arc(Arc::clone(&gate)).unwrap();
    app.get("/hold", hold).unwrap();
    app.get("/fast", || async { "fast" }).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());

    let first = {
        let client = client.clone();
        tokio::spawn(async move { client.get("/hold").send().await.unwrap() })
    };
    gate.entered.notified().await;

    let shed = client.get("/fast").send().await.unwrap();
    assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(code(&shed), "SWK-E180");
    assert_eq!(shed.header("retry-after"), Some("1"));

    gate.release.notify_one();
    assert_eq!(first.await.unwrap().text(), "done");
    assert_eq!(
        client.get("/fast").send().await.unwrap().text(),
        "fast",
        "capacity returns after release"
    );
}
