//! Run: `cargo run -p example-crud`, then e.g.
//! `curl -X POST localhost:3001/users -H 'content-type: application/json' -d '{"name":"Ada","email":"ada@example.com"}'`.

use steelwake::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    example_crud::app()?.listen(3001).await
}
