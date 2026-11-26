use steelwake::Schema;
#[derive(serde::Deserialize, Schema)]
struct Inner { a: u8 }
#[derive(serde::Deserialize, Schema)]
struct Outer {
    #[serde(flatten)]
    inner: Inner,
}
fn main() {}
