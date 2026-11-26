//! Run: `DATABASE_URL=postgres://… cargo run -p example-postgres`, after `example-postgres-migrate up`.

use steelwake::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3004);
    example_postgres::app(example_postgres::config_from_env()?)?
        .listen(port)
        .await
}
