use steelwake::Validate;
#[derive(Validate)]
struct S {
    #[validate(length(min = 5, max = 2))]
    a: String,
}
fn main() {}
