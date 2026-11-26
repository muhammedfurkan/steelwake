use steelwake_core::prelude::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct A { x: u8 }

// Two body consumers: the first is not parts-only, so it cannot precede another argument.
async fn handler(_a: Body<A>, _b: Body<A>) {}

fn main() {
    let mut app = App::new();
    let _ = app.post("/", handler);
}
