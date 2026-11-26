use steelwake::Schema;
#[derive(serde::Deserialize, Schema)]
#[serde(tag = "kind")]
enum E {
    A,
}
fn main() {}
