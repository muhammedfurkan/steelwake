#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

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
#[derive(Serialize)]
struct Item {
    id: u32,
    name: String,
    qty: u32,
}

async fn create(Json(input): Json<NewItem>) -> Result<(StatusCode, Json<Item>), StatusCode> {
    if input.name.trim().is_empty() || !(1..=100).contains(&input.qty) {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok((StatusCode::CREATED, Json(Item { id: 1, name: input.name, qty: input.qty })))
}

fn main() {
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let workers: usize = std::env::var("WORKERS").ok().and_then(|p| p.parse().ok()).unwrap_or(4);
    tokio::runtime::Builder::new_multi_thread().worker_threads(workers).enable_all().build().unwrap().block_on(async move {
        let app = Router::new()
            .route("/", get(|| async { "Hello, World!" }))
            .route("/json", get(|| async { Json(serde_json::json!({"message": "Hello, World!"})) }))
            .route(
                "/users/{id}",
                get(|Path(id): Path<u64>, Query(q): Query<Verbose>| async move { Json(UserView { id, verbose: q.verbose.unwrap_or(false) }) }),
            )
            .route("/items", post(create));
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        axum::serve(listener, app).await.unwrap();
    });
}
