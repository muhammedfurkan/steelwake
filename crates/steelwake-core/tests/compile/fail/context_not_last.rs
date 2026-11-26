use steelwake_core::prelude::*;

async fn handler(_c: Context, _p: Path<u64>) {}

fn main() {
    let mut app = App::new();
    let _ = app.get("/{id}", handler);
}
