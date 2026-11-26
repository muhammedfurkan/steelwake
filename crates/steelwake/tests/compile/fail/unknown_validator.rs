use steelwake::Validate;
#[derive(Validate)]
struct S {
    #[validate(frobnicate)]
    a: String,
}
fn main() {}
