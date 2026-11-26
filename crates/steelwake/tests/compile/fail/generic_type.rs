use steelwake::Schema;
#[derive(serde::Deserialize, Schema)]
struct Wrapper<T> {
    inner: T,
}
fn main() {}
