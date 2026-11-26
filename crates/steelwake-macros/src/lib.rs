//! `#[derive(Schema)]` and `#[derive(Validate)]`.
//!
//! Both read the same `#[validate(...)]`, `#[schema(...)]` and supported `#[serde(...)]`
//! attributes, so constraints are written once and drive both the runtime check and the schema.
//! Anything the schema cannot represent faithfully is a **compile error**, never a silent
//! approximation. Generated code refers to the `steelwake` facade crate (`::steelwake::schema`).
//!
//! Supported: structs with named fields and enums whose variants are all unit variants.
//!
//! * serde: `rename`, `rename_all`, `default`, `skip`, `skip_serializing`, `skip_deserializing`,
//!   `deny_unknown_fields`, `skip_serializing_if` (only on `Option` fields).
//! * `#[validate(length(min, max), range(min, max), email, pattern = "...", custom = "path", nested)]`.
//! * `#[schema(write_only, read_only, description = "...")]` on fields, `#[schema(name = "...")]` on types.

mod attrs;
mod expand;

use proc_macro::TokenStream;
use syn::{DeriveInput, parse_macro_input};

/// Derives `steelwake::schema::Schema`.
#[proc_macro_derive(Schema, attributes(validate, schema, serde))]
pub fn derive_schema(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand::schema(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derives `steelwake::schema::Validate`.
#[proc_macro_derive(Validate, attributes(validate, schema, serde))]
pub fn derive_validate(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand::validate(&input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
