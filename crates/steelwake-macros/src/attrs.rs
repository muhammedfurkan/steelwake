//! Attribute parsing shared by both derives.

use syn::meta::ParseNestedMeta;
use syn::{
    Attribute, Data, DeriveInput, Error, Expr, ExprLit, ExprUnary, Fields, Ident, Lit, LitStr,
    Path, Result, Type, UnOp,
};

#[derive(Clone, Copy)]
pub(crate) enum RenameRule {
    Lower,
    Upper,
    Pascal,
    Camel,
    Snake,
    ScreamingSnake,
    Kebab,
    ScreamingKebab,
}

impl RenameRule {
    fn parse(text: &str, span: proc_macro2::Span) -> Result<Self> {
        Ok(match text {
            "lowercase" => Self::Lower,
            "UPPERCASE" => Self::Upper,
            "PascalCase" => Self::Pascal,
            "camelCase" => Self::Camel,
            "snake_case" => Self::Snake,
            "SCREAMING_SNAKE_CASE" => Self::ScreamingSnake,
            "kebab-case" => Self::Kebab,
            "SCREAMING-KEBAB-CASE" => Self::ScreamingKebab,
            other => {
                return Err(Error::new(
                    span,
                    format!("unknown rename_all rule `{other}`"),
                ));
            }
        })
    }

    /// Applies the rule to a `snake_case` field name.
    pub(crate) fn field(self, name: &str) -> String {
        let name = name.strip_prefix("r#").unwrap_or(name);
        match self {
            Self::Lower | Self::Snake => name.to_owned(),
            Self::Upper | Self::ScreamingSnake => name.to_ascii_uppercase(),
            Self::Pascal => pascal(name),
            Self::Camel => {
                let p = pascal(name);
                let mut chars = p.chars();
                chars.next().map_or_else(String::new, |c| {
                    c.to_ascii_lowercase().to_string() + chars.as_str()
                })
            }
            Self::Kebab => name.replace('_', "-"),
            Self::ScreamingKebab => name.to_ascii_uppercase().replace('_', "-"),
        }
    }

    /// Applies the rule to a `PascalCase` variant name.
    pub(crate) fn variant(self, name: &str) -> String {
        match self {
            Self::Pascal => name.to_owned(),
            Self::Lower => name.to_ascii_lowercase(),
            Self::Upper => name.to_ascii_uppercase(),
            Self::Camel => {
                let mut chars = name.chars();
                chars.next().map_or_else(String::new, |c| {
                    c.to_ascii_lowercase().to_string() + chars.as_str()
                })
            }
            Self::Snake => snake(name),
            Self::ScreamingSnake => snake(name).to_ascii_uppercase(),
            Self::Kebab => snake(name).replace('_', "-"),
            Self::ScreamingKebab => snake(name).to_ascii_uppercase().replace('_', "-"),
        }
    }
}

fn pascal(name: &str) -> String {
    name.split('_')
        .map(|part| {
            let mut chars = part.chars();
            chars.next().map_or_else(String::new, |c| {
                c.to_ascii_uppercase().to_string() + chars.as_str()
            })
        })
        .collect()
}

fn snake(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Default)]
pub(crate) struct Container {
    pub(crate) rename_all: Option<RenameRule>,
    pub(crate) deny_unknown: bool,
    pub(crate) default_all: bool,
    pub(crate) schema_name: Option<String>,
}

pub(crate) enum Num {
    Int(i128),
    Float(f64),
}

pub(crate) enum Rule {
    Length { min: Option<u64>, max: Option<u64> },
    Range { min: Option<Num>, max: Option<Num> },
    Email,
    Pattern(String),
    Custom(Path),
    Nested,
}

pub(crate) struct FieldInfo {
    pub(crate) ident: Ident,
    pub(crate) ty: Type,
    pub(crate) name: String,
    pub(crate) optional: bool,
    /// A `Patch<T>` field: optional like `Option`, but its value is only validated when present.
    pub(crate) patch: bool,
    pub(crate) collection: bool,
    pub(crate) default: bool,
    pub(crate) skip: bool,
    pub(crate) skip_deserializing: bool,
    pub(crate) skip_serializing: bool,
    pub(crate) write_only: bool,
    pub(crate) read_only: bool,
    pub(crate) description: Option<String>,
    pub(crate) rules: Vec<Rule>,
}

pub(crate) struct Variant {
    pub(crate) name: String,
}

pub(crate) enum Shape {
    Struct(Vec<FieldInfo>),
    Enum(Vec<Variant>),
}

pub(crate) struct Parsed {
    pub(crate) ident: Ident,
    pub(crate) container: Container,
    pub(crate) shape: Shape,
}

fn unsupported(meta: &ParseNestedMeta<'_>, what: &str) -> Error {
    let name = meta
        .path
        .get_ident()
        .map_or_else(|| "?".to_owned(), ToString::to_string);
    meta.error(format!("`{what}({name})` is not supported by Steelwake schemas; it would make the generated schema disagree with serde"))
}

fn type_last_ident(ty: &Type) -> Option<String> {
    match ty {
        Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

fn num(expr: &Expr) -> Result<Num> {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Int(i), ..
        }) => Ok(Num::Int(i.base10_parse::<i128>()?)),
        Expr::Lit(ExprLit {
            lit: Lit::Float(f), ..
        }) => {
            let value = f.base10_parse::<f64>()?;
            // `1e999` parses to infinity, which no schema bound can express (and `quote!` would panic on it).
            if value.is_finite() {
                Ok(Num::Float(value))
            } else {
                Err(Error::new_spanned(f, "the bound must be a finite number"))
            }
        }
        Expr::Unary(ExprUnary {
            op: UnOp::Neg(_),
            expr,
            ..
        }) => match num(expr)? {
            Num::Int(i) => Ok(Num::Int(-i)),
            Num::Float(f) => Ok(Num::Float(-f)),
        },
        other => Err(Error::new_spanned(other, "expected a numeric literal")),
    }
}

fn parse_validate(attr: &Attribute, rules: &mut Vec<Rule>) -> Result<()> {
    attr.parse_nested_meta(|meta| {
        let ident = meta
            .path
            .get_ident()
            .map(ToString::to_string)
            .unwrap_or_default();
        match ident.as_str() {
            "length" => {
                let (mut min, mut max) = (None, None);
                meta.parse_nested_meta(|m| {
                    let value: syn::LitInt = m.value()?.parse()?;
                    if m.path.is_ident("min") {
                        min = Some(value.base10_parse::<u64>()?);
                    } else if m.path.is_ident("max") {
                        max = Some(value.base10_parse::<u64>()?);
                    } else {
                        return Err(m.error("expected `min` or `max`"));
                    }
                    Ok(())
                })?;
                if let (Some(a), Some(b)) = (min, max) {
                    if a > b {
                        return Err(meta.error("`min` is greater than `max`"));
                    }
                }
                if min.is_none() && max.is_none() {
                    return Err(meta.error("`length` needs `min` and/or `max`"));
                }
                rules.push(Rule::Length { min, max });
            }
            "range" => {
                let (mut min, mut max) = (None, None);
                meta.parse_nested_meta(|m| {
                    let expr: Expr = m.value()?.parse()?;
                    if m.path.is_ident("min") {
                        min = Some(num(&expr)?);
                    } else if m.path.is_ident("max") {
                        max = Some(num(&expr)?);
                    } else {
                        return Err(m.error("expected `min` or `max`"));
                    }
                    Ok(())
                })?;
                if min.is_none() && max.is_none() {
                    return Err(meta.error("`range` needs `min` and/or `max`"));
                }
                rules.push(Rule::Range { min, max });
            }
            "email" => rules.push(Rule::Email),
            "nested" => rules.push(Rule::Nested),
            "pattern" => {
                let lit: LitStr = meta.value()?.parse()?;
                if let Err(e) = regex_lite::Regex::new(&lit.value()) {
                    return Err(Error::new(
                        lit.span(),
                        format!("invalid or unsupported regex for `regex-lite`: {e}"),
                    ));
                }
                rules.push(Rule::Pattern(lit.value()));
            }
            "custom" => {
                let lit: LitStr = meta.value()?.parse()?;
                rules.push(Rule::Custom(lit.parse()?));
            }
            _ => {
                return Err(meta.error(
                    "unknown validator; expected length, range, email, pattern, custom or nested",
                ));
            }
        }
        Ok(())
    })
}

pub(crate) fn parse(input: &DeriveInput) -> Result<Parsed> {
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.generics,
            "generic types are not supported by the Steelwake derives (a named schema needs one concrete type)",
        ));
    }
    let container = parse_container(&input.attrs)?;
    let shape = match &input.data {
        Data::Struct(data) => parse_struct_shape(input, data, &container)?,
        Data::Enum(data) => parse_enum_shape(data, &container)?,
        Data::Union(_) => return Err(Error::new_spanned(&input.ident, "unions are not supported")),
    };
    Ok(Parsed {
        ident: input.ident.clone(),
        container,
        shape,
    })
}

/// Reads the container-level `serde`, `schema` and `validate` attributes.
fn parse_container(attrs: &[syn::Attribute]) -> Result<Container> {
    let mut container = Container::default();
    for attr in attrs {
        if attr.path().is_ident("serde") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename_all") {
                    let lit: LitStr = meta.value()?.parse()?;
                    container.rename_all = Some(RenameRule::parse(&lit.value(), lit.span())?);
                } else if meta.path.is_ident("deny_unknown_fields") {
                    container.deny_unknown = true;
                } else if meta.path.is_ident("default") {
                    if meta.input.peek(syn::Token![=]) {
                        let _: LitStr = meta.value()?.parse()?;
                    }
                    container.default_all = true;
                } else if meta.path.is_ident("rename") {
                    let _: LitStr = meta.value()?.parse()?; // the Rust name is what `schema(name)` controls
                } else {
                    return Err(unsupported(&meta, "serde"));
                }
                Ok(())
            })?;
        } else if attr.path().is_ident("schema") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("name") {
                    let lit: LitStr = meta.value()?.parse()?;
                    container.schema_name = Some(lit.value());
                    Ok(())
                } else {
                    Err(meta.error("unknown container `schema` option; expected `name = \"...\"`"))
                }
            })?;
        } else if attr.path().is_ident("validate") {
            return Err(Error::new_spanned(
                attr,
                "`validate` applies to fields, not to the type",
            ));
        }
    }
    Ok(container)
}

/// The fields of a struct with named fields.
fn parse_struct_shape(
    input: &DeriveInput,
    data: &syn::DataStruct,
    container: &Container,
) -> Result<Shape> {
    let Fields::Named(named) = &data.fields else {
        return Err(Error::new_spanned(
            &input.ident,
            "only structs with named fields are supported",
        ));
    };
    let mut fields = Vec::new();
    for field in &named.named {
        fields.push(parse_field(field, container)?);
    }
    Ok(Shape::Struct(fields))
}

/// The wire names of an enum with unit variants.
fn parse_enum_shape(data: &syn::DataEnum, container: &Container) -> Result<Shape> {
    let mut variants = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(Error::new_spanned(
                variant,
                "only enums with unit variants are supported (data-carrying variants have no faithful single schema)",
            ));
        }
        let mut name = None;
        for attr in &variant.attrs {
            if attr.path().is_ident("serde") {
                attr.parse_nested_meta(|meta| {
                    if meta.path.is_ident("rename") {
                        let lit: LitStr = meta.value()?.parse()?;
                        name = Some(lit.value());
                        Ok(())
                    } else {
                        Err(unsupported(&meta, "serde"))
                    }
                })?;
            } else if attr.path().is_ident("validate") || attr.path().is_ident("schema") {
                return Err(Error::new_spanned(
                    attr,
                    "variants take only `#[serde(rename = \"...\")]`",
                ));
            }
        }
        let ident = variant.ident.to_string();
        let name = name.unwrap_or_else(|| {
            container
                .rename_all
                .map_or_else(|| ident.clone(), |r| r.variant(&ident))
        });
        variants.push(Variant { name });
    }
    Ok(Shape::Enum(variants))
}

fn parse_field(field: &syn::Field, container: &Container) -> Result<FieldInfo> {
    let Some(ident) = field.ident.clone() else {
        return Err(Error::new_spanned(field, "unnamed field"));
    };
    let last = type_last_ident(&field.ty);
    let patch = last.as_deref() == Some("Patch");
    let optional = patch || last.as_deref() == Some("Option");
    let collection = matches!(last.as_deref(), Some("Vec" | "BTreeMap" | "HashMap"));
    let mut info = FieldInfo {
        name: container.rename_all.map_or_else(
            || ident.to_string().trim_start_matches("r#").to_owned(),
            |r| r.field(&ident.to_string()),
        ),
        ident,
        ty: field.ty.clone(),
        optional,
        patch,
        collection,
        default: false,
        skip: false,
        skip_deserializing: false,
        skip_serializing: false,
        write_only: false,
        read_only: false,
        description: None,
        rules: Vec::new(),
    };
    for attr in &field.attrs {
        if attr.path().is_ident("serde") {
            attr.parse_nested_meta(|meta| {
                let id = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
                match id.as_str() {
                    "rename" => {
                        if meta.input.peek(syn::token::Paren) {
                            return Err(unsupported(&meta, "serde"));
                        }
                        let lit: LitStr = meta.value()?.parse()?;
                        info.name = lit.value();
                    }
                    "default" => {
                        if meta.input.peek(syn::Token![=]) {
                            let _: LitStr = meta.value()?.parse()?;
                        }
                        info.default = true;
                    }
                    "skip" => info.skip = true,
                    "skip_serializing" => info.skip_serializing = true,
                    "skip_deserializing" => info.skip_deserializing = true,
                    "skip_serializing_if" => {
                        let _: LitStr = meta.value()?.parse()?;
                        if !optional {
                            return Err(meta.error("`skip_serializing_if` is only supported on `Option` fields (elsewhere it makes a required response property optional)"));
                        }
                    }
                    _ => return Err(unsupported(&meta, "serde")),
                }
                Ok(())
            })?;
        } else if attr.path().is_ident("validate") {
            parse_validate(attr, &mut info.rules)?;
        } else if attr.path().is_ident("schema") {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("write_only") {
                    info.write_only = true;
                } else if meta.path.is_ident("read_only") {
                    info.read_only = true;
                } else if meta.path.is_ident("description") {
                    let lit: LitStr = meta.value()?.parse()?;
                    info.description = Some(lit.value());
                } else {
                    return Err(meta.error("unknown field `schema` option; expected write_only, read_only or description"));
                }
                Ok(())
            })?;
        }
    }
    if info.write_only && info.read_only {
        return Err(Error::new_spanned(
            field,
            "a field cannot be both write_only and read_only",
        ));
    }
    if container.default_all {
        info.default = true;
    }
    if info.patch && !info.default && !info.skip_deserializing && !info.skip {
        return Err(Error::new_spanned(
            field,
            "a `Patch` field needs `#[serde(default)]`: without it serde rejects a body that leaves the key out, while the schema calls the property optional",
        ));
    }
    Ok(info)
}
