use steelwake_core::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct A { x: u8 }

// Wrong order: a body consumer must come last.
async fn handler(_b: Body<A>, _p: Path<u64>) {}

fn main() {
    let mut app = App::new();
    let _ = app.post("/{id}", handler);
}
