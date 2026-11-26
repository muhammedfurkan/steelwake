//! Minimal Steelwake application.
//!
//! Run: `cargo run -p example-hello` then `curl http://127.0.0.1:3000/`.

use steelwake::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let mut app = App::new();
    app.get("/", || async { "Hello World" })?;
    app.get("/users/{id}", get_user)?;
    app.listen(3000).await
}

async fn get_user(ctx: Context) -> Result<Response> {
    let id = ctx.param::<u64>("id")?;
    Response::json(&serde_json::json!({ "id": id }))
}
