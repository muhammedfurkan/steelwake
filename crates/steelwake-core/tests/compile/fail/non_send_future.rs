use std::rc::Rc;
use steelwake_core::prelude::*;

async fn yield_now() {}

// Holding an Rc across an await makes the future !Send, which handlers must not be.
async fn handler() -> &'static str {
    let rc = Rc::new(1);
    yield_now().await;
    let _ = rc;
    ""
}

fn main() {
    let mut app = App::new();
    let _ = app.get("/", handler);
}
