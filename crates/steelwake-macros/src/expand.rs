//! Code generation.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{DeriveInput, Result};

use crate::attrs::{FieldInfo, Num, Parsed, Rule, Shape, parse};

fn num_bound(n: &Num) -> TokenStream {
    match n {
        Num::Int(i) => quote!(::steelwake::schema::validators::Bound::Int(#i)),
        Num::Float(f) => quote!(::steelwake::schema::validators::Bound::Float(#f)),
    }
}

fn opt<T: quote::ToTokens>(v: &Option<T>) -> TokenStream {
    match v {
        Some(v) => quote!(::core::option::Option::Some(#v)),
        None => quote!(::core::option::Option::None),
    }
}

fn opt_bound(v: &Option<Num>) -> TokenStream {
    match v {
        Some(n) => {
            let b = num_bound(n);
            quote!(::core::option::Option::Some(#b))
        }
        None => quote!(::core::option::Option::None),
    }
}

fn num_f64(n: &Num) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    match n {
        Num::Int(i) => *i as f64,
        Num::Float(f) => *f,
    }
}

fn describe_range(min: &Option<Num>, max: &Option<Num>) -> String {
    let show = |n: &Num| match n {
        Num::Int(i) => i.to_string(),
        Num::Float(f) => f.to_string(),
    };
    match (min, max) {
        (Some(a), Some(b)) => format!("must be between {} and {}", show(a), show(b)),
        (Some(a), None) => format!("must be at least {}", show(a)),
        (None, Some(b)) => format!("must be at most {}", show(b)),
        (None, None) => String::new(),
    }
}

fn describe_length(min: Option<u64>, max: Option<u64>, unit: &str) -> String {
    match (min, max) {
        (Some(a), Some(b)) => format!("must be between {a} and {b} {unit}"),
        (Some(a), None) => format!("must be at least {a} {unit}"),
        (None, Some(b)) => format!("must be at most {b} {unit}"),
        (None, None) => String::new(),
    }
}

fn rule_checks(field: &FieldInfo) -> Vec<TokenStream> {
    field
        .rules
        .iter()
        .map(|rule| match rule {
            Rule::Length { min, max } => {
                let unit = if field.collection { "items" } else { "characters" };
                let message = describe_length(*min, *max, unit);
                let (min, max) = (opt(min), opt(max));
                quote! {
                    if !::steelwake::schema::validators::length_ok(value, #min, #max) {
                        path.issue(issues, "length", ::std::string::String::from(#message));
                    }
                }
            }
            Rule::Range { min, max } => {
                let message = describe_range(min, max);
                let (min, max) = (opt_bound(min), opt_bound(max));
                quote! {
                    if !::steelwake::schema::validators::in_range(*value, #min, #max) {
                        path.issue(issues, "range", ::std::string::String::from(#message));
                    }
                }
            }
            Rule::Email => quote! {
                if !::steelwake::schema::validators::email(value) {
                    path.issue(issues, "email", ::std::string::String::from("must be a valid email address"));
                }
            },
            Rule::Pattern(source) => quote! {
                {
                    static RE: ::std::sync::OnceLock<::steelwake::schema::validators::Pattern> = ::std::sync::OnceLock::new();
                    if !::steelwake::schema::validators::pattern_ok(&RE, #source, value) {
                        path.issue(issues, "pattern", ::std::string::String::from("has an invalid format"));
                    }
                }
            },
            Rule::Custom(function) => quote! {
                if let ::core::result::Result::Err(message) = #function(value) {
                    path.issue(issues, "custom", ::std::string::ToString::to_string(&message));
                }
            },
            Rule::Nested => quote! {
                ::steelwake::schema::Validate::validate_at(value, path, issues);
            },
        })
        .collect()
}

pub(crate) fn validate(input: &DeriveInput) -> Result<TokenStream> {
    let Parsed { ident, shape, .. } = parse(input)?;
    let body = match shape {
        Shape::Enum(_) => quote!(),
        Shape::Struct(fields) => {
            let blocks = fields
                .iter()
                .filter(|f| !f.skip && !f.skip_deserializing && !f.rules.is_empty())
                .map(|f| {
                    let (name, ident) = (&f.name, &f.ident);
                    let checks = rule_checks(f);
                    if f.patch {
                        quote! {
                            if let ::steelwake::schema::Patch::Value(value) = &self.#ident {
                                path.field(#name);
                                #(#checks)*
                                path.pop();
                            }
                        }
                    } else if f.optional {
                        quote! {
                            if let ::core::option::Option::Some(value) = &self.#ident {
                                path.field(#name);
                                #(#checks)*
                                path.pop();
                            }
                        }
                    } else {
                        quote! {
                            {
                                let value = &self.#ident;
                                path.field(#name);
                                #(#checks)*
                                path.pop();
                            }
                        }
                    }
                });
            quote!(#(#blocks)*)
        }
    };
    Ok(quote! {
        impl ::steelwake::schema::Validate for #ident {
            #[allow(unused_variables, unused_mut)]
            fn validate_at(&self, path: &mut ::steelwake::schema::FieldPath, issues: &mut ::std::vec::Vec<::steelwake::FieldIssue>) {
                #body
            }
        }
    })
}

pub(crate) fn schema(input: &DeriveInput) -> Result<TokenStream> {
    let Parsed {
        ident,
        container,
        shape,
    } = parse(input)?;
    let name = container
        .schema_name
        .clone()
        .unwrap_or_else(|| ident.to_string());
    let body = match shape {
        Shape::Enum(variants) => {
            let names = variants.iter().map(|v| &v.name);
            quote!(::steelwake::schema::SchemaNode::new(
                ::steelwake::schema::SchemaType::Enum(
                    ::std::vec![#(::std::string::String::from(#names)),*]
                )
            ))
        }
        Shape::Struct(fields) => {
            let deny = container.deny_unknown;
            let props = fields.iter().filter(|f| !f.skip).map(|f| {
                let (fname, ty) = (&f.name, &f.ty);
                let required = !f.default && !f.optional && !f.skip_deserializing;
                let mut mods = Vec::new();
                for rule in &f.rules {
                    match rule {
                        Rule::Length { min, max } => {
                            let (min, max) = (opt(min), opt(max));
                            if f.collection {
                                mods.push(quote!(if let ::core::option::Option::Some(v) = #min { c.min_items = ::core::option::Option::Some(v); } if let ::core::option::Option::Some(v) = #max { c.max_items = ::core::option::Option::Some(v); }));
                            } else {
                                mods.push(quote!(if let ::core::option::Option::Some(v) = #min { c.min_length = ::core::option::Option::Some(v); } if let ::core::option::Option::Some(v) = #max { c.max_length = ::core::option::Option::Some(v); }));
                            }
                        }
                        Rule::Range { min, max } => {
                            let min = min.as_ref().map(num_f64).map(|v| quote!(c.minimum = ::core::option::Option::Some(#v);));
                            let max = max.as_ref().map(num_f64).map(|v| quote!(c.maximum = ::core::option::Option::Some(#v);));
                            mods.push(quote!(#min #max));
                        }
                        Rule::Email => mods.push(quote!(c.format = ::core::option::Option::Some(::std::string::String::from("email"));)),
                        Rule::Pattern(source) => mods.push(quote!(c.pattern = ::core::option::Option::Some(::std::string::String::from(#source));)),
                        Rule::Custom(_) | Rule::Nested => {}
                    }
                }
                let write_only = (f.write_only || f.skip_serializing).then(|| quote!(node = node.write_only();));
                let read_only = (f.read_only || f.skip_deserializing).then(|| quote!(node = node.read_only();));
                let description = f.description.as_ref().map(|d| quote!(node = node.described(#d);));
                quote! {
                    {
                        let mut node = <#ty as ::steelwake::schema::Schema>::schema(cx);
                        node = node.with_constraints(|c| { #(#mods)* });
                        #write_only
                        #read_only
                        #description
                        object.property(#fname, node, #required);
                    }
                }
            });
            quote! {
                let mut object = ::steelwake::schema::ObjectSchema::new();
                object.deny_unknown = #deny;
                #(#props)*
                ::steelwake::schema::SchemaNode::new(::steelwake::schema::SchemaType::Object(object))
            }
        }
    };
    Ok(quote! {
        impl ::steelwake::schema::Schema for #ident {
            #[allow(unused_mut)]
            fn schema(cx: &mut ::steelwake::schema::SchemaContext) -> ::steelwake::schema::SchemaNode {
                cx.define::<Self>(#name, |cx| { #body })
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use syn::DeriveInput;

    use super::{schema, validate};

    fn derive_input(range: &str) -> DeriveInput {
        let text = format!("struct S {{ #[validate(range({range}))] n: f64 }}");
        syn::parse_str(&text).unwrap()
    }

    #[test]
    fn non_finite_range_bounds_are_compile_errors_not_panics() {
        // Regression: `1e999` parses to infinity and `quote!` panics on a non-finite literal.
        for range in ["max = 1e999", "min = -1e999", "min = 1.5, max = 1e400"] {
            let input = derive_input(range);
            for error in [schema(&input).unwrap_err(), validate(&input).unwrap_err()] {
                assert!(error.to_string().contains("finite"), "{range}: {error}");
            }
        }
    }

    #[test]
    fn finite_range_bounds_still_expand() {
        let input = derive_input("min = -1.5e3, max = 1e300");
        assert!(schema(&input).is_ok());
        assert!(validate(&input).is_ok());
    }
}
