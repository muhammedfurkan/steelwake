use steelwake::Schema;
#[derive(serde::Deserialize, Schema)]
struct S {
    elapsed: std::time::Duration,
}
fn main() {}
