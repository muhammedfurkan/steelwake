#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use serde::{Deserialize, Serialize};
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
#[derive(Serialize)]
struct Item {
    id: u32,
    name: String,
    qty: u32,
}

async fn create(Body(input): Body<NewItem>) -> Result<(StatusCode, Json<Item>)> {
    if input.name.trim().is_empty() || !(1..=100).contains(&input.qty) {
        return Err(AppError::unprocessable("invalid item"));
    }
    Ok((StatusCode::CREATED, Json(Item { id: 1, name: input.name, qty: input.qty })))
}

fn main() -> Result<()> {
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let workers: usize = std::env::var("WORKERS").ok().and_then(|p| p.parse().ok()).unwrap_or(4);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(workers).enable_all().build().unwrap();
    runtime.block_on(async move {
        let mut app = App::new();
        app.get("/", || async { "Hello, World!" })?;
        app.get("/json", || async { Json(serde_json::json!({"message": "Hello, World!"})) })?;
        app.get("/users/{id}", |Path(id): Path<u64>, Query(q): Query<Verbose>| async move {
            Json(UserView { id, verbose: q.verbose.unwrap_or(false) })
        })?;
        app.post("/items", create)?;
        // `THREAD_PER_CORE=1`: one single-threaded runtime per worker instead of the work-stealing pool (the
        // listener-side choice only; the handlers are the same).
        if std::env::var_os("THREAD_PER_CORE").is_some() {
            app.listen_thread_per_core(port, workers).await
        } else {
            app.listen(port).await
        }
    })
}
