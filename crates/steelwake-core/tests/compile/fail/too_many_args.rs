use steelwake_core::prelude::*;

async fn handler(_1: Headers, _2: Headers, _3: Headers, _4: Headers, _5: Headers, _6: Headers, _7: Headers, _8: Headers, _9: Context) {}

fn main() {
    let mut app = App::new();
    let _ = app.get("/", handler);
}
