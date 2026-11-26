use steelwake::Schema;
#[derive(serde::Deserialize, Schema)]
enum Shape {
    Circle { radius: f64 },
}
fn main() {}
