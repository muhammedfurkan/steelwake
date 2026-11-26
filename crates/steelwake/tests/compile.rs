//! Compile-time contract of the derives: supported shapes build, unsupported ones are diagnostics.

#![allow(missing_docs)]

#[test]
fn derive_contract() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile/pass/*.rs");
    t.compile_fail("tests/compile/fail/*.rs");
}
