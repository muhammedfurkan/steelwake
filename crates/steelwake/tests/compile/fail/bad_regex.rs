use steelwake::Validate;
#[derive(Validate)]
struct S {
    #[validate(pattern = "(unclosed")]
    a: String,
}
fn main() {}
