#[cfg(feature = "mimalloc")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use actix_web::{App, HttpResponse, HttpServer, web};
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

async fn create(input: web::Json<NewItem>) -> HttpResponse {
    let input = input.into_inner();
    if input.name.trim().is_empty() || !(1..=100).contains(&input.qty) {
        return HttpResponse::UnprocessableEntity().finish();
    }
    HttpResponse::Created().json(Item { id: 1, name: input.name, qty: input.qty })
}

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    let port: u16 = std::env::var("PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(8080);
    let workers: usize = std::env::var("WORKERS").ok().and_then(|p| p.parse().ok()).unwrap_or(4);
    HttpServer::new(|| {
        App::new()
            .route("/", web::get().to(|| async { "Hello, World!" }))
            .route("/json", web::get().to(|| async { HttpResponse::Ok().json(serde_json::json!({"message": "Hello, World!"})) }))
            .route(
                "/users/{id}",
                web::get().to(|id: web::Path<u64>, q: web::Query<Verbose>| async move {
                    HttpResponse::Ok().json(UserView { id: id.into_inner(), verbose: q.verbose.unwrap_or(false) })
                }),
            )
            .route("/items", web::post().to(create))
    })
    .workers(workers)
    .bind(("127.0.0.1", port))?
    .run()
    .await
}
