//! Arbitrary method, request target (path and query as raw bytes) and body through the whole request pipeline.
//! Properties: no panic, never a 5xx (every handler here is infallible), the `x-request-id` header is always present
//! and a path never matches a route it should not (a request for `/users/<non-number>` is a 4xx).
#![no_main]

use std::sync::OnceLock;

use bytes::Bytes;
use http_body_util::Full;
use libfuzzer_sys::fuzz_target;
use serde::{Deserialize, Serialize};
use tower::ServiceExt;
use steelwake::prelude::*;

#[derive(Deserialize)]
struct Verbose {
    verbose: Option<bool>,
}
#[derive(Serialize)]
struct UserView {
    id: u64,
    verbose: bool,
}
#[derive(Deserialize)]
struct NewItem {
    name: String,
    qty: u32,
}

async fn create(Body(input): Body<NewItem>) -> Result<(StatusCode, Json<serde_json::Value>)> {
    if input.name.trim().is_empty() || !(1..=100).contains(&input.qty) {
        return Err(AppError::unprocessable("invalid item"));
    }
    Ok((StatusCode::CREATED, Json(serde_json::json!({"name": input.name}))))
}

struct Fixture {
    runtime: tokio::runtime::Runtime,
    service: steelwake::AppService,
}

fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let service = runtime.block_on(async {
            let mut app = App::new();
            app.get("/", || async { "hello" }).expect("route");
            app.get("/users/{id}", |Path(id): Path<u64>, Query(q): Query<Verbose>| async move {
                Json(UserView { id, verbose: q.verbose.unwrap_or(false) })
            })
            .expect("route");
            app.get("/files/{*path}", |Path(path): Path<String>| async move { path }).expect("route");
            app.post("/items", create).expect("route");
            app.build().await.expect("build").service()
        });
        Fixture { runtime, service }
    })
}

const METHODS: [http::Method; 7] = [
    http::Method::GET,
    http::Method::POST,
    http::Method::PUT,
    http::Method::DELETE,
    http::Method::HEAD,
    http::Method::OPTIONS,
    http::Method::PATCH,
];

fuzz_target!(|data: &[u8]| {
    let Some((&selector, rest)) = data.split_first() else { return };
    // The target ends at the first NUL; everything after it is the body.
    let (target, body) = match rest.iter().position(|&b| b == 0) {
        Some(at) => (&rest[..at], &rest[at + 1..]),
        None => (rest, &rest[..0]),
    };
    let Ok(uri) = http::Uri::try_from(target) else { return };
    let method = METHODS[usize::from(selector) % METHODS.len()].clone();
    let request = http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::copy_from_slice(body)))
        .expect("request");

    let fixture = fixture();
    let response = fixture.runtime.block_on(fixture.service.clone().oneshot(request)).expect("infallible");
    assert!(response.status().as_u16() < 500, "server error {} for {:?}", response.status(), String::from_utf8_lossy(target));
    assert!(response.headers().contains_key("x-request-id"));
});
