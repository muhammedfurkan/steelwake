use steelwake::{Patch, Schema};
#[derive(serde::Deserialize, Schema)]
struct S {
    a: Patch<String>,
}
fn main() {}
