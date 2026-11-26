use steelwake_core::prelude::*;

struct NotAResponse;

async fn handler() -> NotAResponse { NotAResponse }

fn main() {
    let mut app = App::new();
    let _ = app.get("/", handler);
}
