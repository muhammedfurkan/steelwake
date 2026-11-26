//! Run: `cargo run -p example-modular`, then e.g. `curl localhost:3002/users` and
//! `curl localhost:3002/admin/stats -H 'x-admin-token: dev-token'`.
//! Print the declared structure without starting anything: see `example_modular::app()?.describe()`.

use steelwake::prelude::*;

#[tokio::main]
async fn main() -> Result<()> {
    example_modular::app("dev-token")?.listen(3002).await
}
