use steelwake::Validate;
#[derive(Validate)]
#[validate(email)]
struct S {
    a: String,
}
fn main() {}
