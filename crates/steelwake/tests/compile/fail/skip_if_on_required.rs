use steelwake::Schema;
#[derive(serde::Deserialize, Schema)]
struct S {
    #[serde(skip_serializing_if = "String::is_empty")]
    a: String,
}
fn main() {}
