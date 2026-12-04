//! The canonical schema model, the [`Schema`] trait and the [`Validate`] trait.
//!
//! One model feeds everything: `#[derive(Schema)]` builds a [`SchemaNode`] from the type, serde
//! attributes and `#[validate(...)]` constraints; `#[derive(Validate)]` checks the *same* constraints
//! at runtime. OpenAPI/JSON Schema is rendered from the node ([`SchemaNode::to_json`]), so metadata
//! is never written twice.
//!
//! Semantics, stated once:
//! * `length` counts Unicode scalar values (`str::chars`), the same unit JSON Schema's `minLength` uses.
//!   For `Vec`/maps it counts elements (`minItems`/`maxItems`).
//! * `range` bounds are inclusive. Integer fields are compared exactly; floats as `f64`.
//! * `pattern` uses `regex-lite`: linear-time matching, no backtracking, unanchored like JSON Schema.
//! * `email` uses the `email_address` crate.
//! * Custom validators run at runtime only and are never advertised in the schema.
//! * Validation messages never contain the offending value, so a rejected password is not echoed.

use std::any::TypeId;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::error::FieldIssue;
pub use crate::patch::Patch;

/// Constraints that JSON Schema can express.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct Constraints {
    /// `minLength` (strings) in Unicode scalar values.
    pub min_length: Option<u64>,
    /// `maxLength` (strings) in Unicode scalar values.
    pub max_length: Option<u64>,
    /// `minItems` (arrays).
    pub min_items: Option<u64>,
    /// `maxItems` (arrays).
    pub max_items: Option<u64>,
    /// Inclusive `minimum` (numbers).
    pub minimum: Option<f64>,
    /// Inclusive `maximum` (numbers).
    pub maximum: Option<f64>,
    /// `pattern` (strings), unanchored.
    pub pattern: Option<String>,
    /// `format`, e.g. `email`, `int64`.
    pub format: Option<String>,
}

/// The shape of a value.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SchemaType {
    /// `true`/`false`.
    Boolean,
    /// An integer.
    Integer,
    /// A floating point number.
    Number,
    /// A string.
    String,
    /// Any JSON value (`serde_json::Value`); clients cannot be typed precisely from this.
    Any,
    /// A homogeneous array.
    Array(Box<SchemaNode>),
    /// A string-keyed map of one value type.
    Map(Box<SchemaNode>),
    /// An object with known properties.
    Object(ObjectSchema),
    /// A string enum.
    Enum(Vec<String>),
    /// A reference to a named component schema.
    Ref(String),
}

/// An object property.
#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    /// Serialised name (after serde renames).
    pub name: String,
    /// The property's schema.
    pub node: SchemaNode,
    /// Whether the property must be present in input.
    pub required: bool,
}

/// An object schema with deterministic (declaration) property order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ObjectSchema {
    /// Properties in declaration order.
    pub properties: Vec<Property>,
    /// `false` when the type has `deny_unknown_fields`.
    pub deny_unknown: bool,
}

impl ObjectSchema {
    /// An empty object schema.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a property.
    pub fn property(&mut self, name: &str, node: SchemaNode, required: bool) {
        self.properties.push(Property {
            name: name.to_owned(),
            node,
            required,
        });
    }
}

/// A schema plus the modifiers that apply at a use site.
#[derive(Debug, Clone, PartialEq)]
pub struct SchemaNode {
    /// The shape.
    pub ty: SchemaType,
    /// Whether `null` is accepted/produced.
    pub nullable: bool,
    /// Expressible constraints.
    pub constraints: Constraints,
    /// Accepted in requests, never returned (passwords).
    pub write_only: bool,
    /// Returned in responses, never accepted.
    pub read_only: bool,
    /// Human description.
    pub description: Option<String>,
}

impl SchemaNode {
    /// A plain node of `ty`.
    pub fn new(ty: SchemaType) -> Self {
        Self {
            ty,
            nullable: false,
            constraints: Constraints::default(),
            write_only: false,
            read_only: false,
            description: None,
        }
    }

    /// Marks the node nullable.
    #[must_use]
    pub fn nullable(mut self) -> Self {
        self.nullable = true;
        self
    }

    /// Mutable access to constraints (used by derives).
    #[must_use]
    pub fn with_constraints(mut self, f: impl FnOnce(&mut Constraints)) -> Self {
        f(&mut self.constraints);
        self
    }

    /// Marks the node write-only.
    #[must_use]
    pub fn write_only(mut self) -> Self {
        self.write_only = true;
        self
    }

    /// Marks the node read-only.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Sets the description.
    #[must_use]
    pub fn described(mut self, text: &str) -> Self {
        self.description = Some(text.to_owned());
        self
    }

    /// Renders `OpenAPI` 3.1 / JSON Schema 2020-12. Keys are emitted in a fixed order via `Map`
    /// (sorted by `serde_json`), so output is deterministic.
    pub fn to_json(&self) -> Value {
        let mut object = Map::new();
        let type_name = self.render_type(&mut object);
        if let Some(t) = type_name {
            object.insert(
                "type".into(),
                if self.nullable {
                    json!([t, "null"])
                } else {
                    json!(t)
                },
            );
        }
        let c = &self.constraints;
        let mut put = |key: &str, value: Value| {
            object.insert(key.into(), value);
        };
        if let Some(v) = c.min_length {
            put("minLength", json!(v));
        }
        if let Some(v) = c.max_length {
            put("maxLength", json!(v));
        }
        if let Some(v) = c.min_items {
            put("minItems", json!(v));
        }
        if let Some(v) = c.max_items {
            put("maxItems", json!(v));
        }
        if let Some(v) = c.minimum {
            put("minimum", number(v));
        }
        if let Some(v) = c.maximum {
            put("maximum", number(v));
        }
        if let Some(v) = &c.pattern {
            put("pattern", json!(v));
        }
        if let Some(v) = &c.format {
            put("format", json!(v));
        }
        if self.write_only {
            put("writeOnly", json!(true));
        }
        if self.read_only {
            put("readOnly", json!(true));
        }
        if let Some(d) = &self.description {
            put("description", json!(d));
        }
        let rendered = Value::Object(object);
        // 3.1 has no `nullable`; a nullable `$ref`/any is `anyOf` with `null`.
        if self.nullable && type_name.is_none() {
            if matches!(self.ty, SchemaType::Any) {
                return rendered; // `{}` already accepts null
            }
            return json!({ "anyOf": [rendered, { "type": "null" }] });
        }
        rendered
    }

    /// Writes the keys that depend on the type into `object` and returns the JSON type name, if it has one.
    fn render_type(&self, object: &mut Map<String, Value>) -> Option<&'static str> {
        let mut type_name: Option<&'static str> = None;
        match &self.ty {
            SchemaType::Boolean => type_name = Some("boolean"),
            SchemaType::Integer => type_name = Some("integer"),
            SchemaType::Number => type_name = Some("number"),
            SchemaType::String => type_name = Some("string"),
            SchemaType::Any => {}
            SchemaType::Array(items) => {
                type_name = Some("array");
                object.insert("items".into(), items.to_json());
            }
            SchemaType::Map(values) => {
                type_name = Some("object");
                object.insert("additionalProperties".into(), values.to_json());
            }
            SchemaType::Object(obj) => {
                type_name = Some("object");
                let mut props = Map::new();
                let mut required = Vec::new();
                for p in &obj.properties {
                    props.insert(p.name.clone(), p.node.to_json());
                    if p.required {
                        required.push(Value::String(p.name.clone()));
                    }
                }
                object.insert("properties".into(), Value::Object(props));
                if !required.is_empty() {
                    object.insert("required".into(), Value::Array(required));
                }
                if obj.deny_unknown {
                    object.insert("additionalProperties".into(), Value::Bool(false));
                }
            }
            SchemaType::Enum(values) => {
                type_name = Some("string");
                object.insert(
                    "enum".into(),
                    values.iter().cloned().map(Value::String).collect(),
                );
            }
            SchemaType::Ref(name) => {
                object.insert(
                    "$ref".into(),
                    Value::String(format!("#/components/schemas/{name}")),
                );
            }
        }
        type_name
    }
}

fn number(v: f64) -> Value {
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// Collects named component schemas while types describe themselves.
#[derive(Debug, Default)]
pub struct SchemaContext {
    components: BTreeMap<String, (TypeId, SchemaNode)>,
    collisions: Vec<String>,
}

impl SchemaContext {
    /// An empty context.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the named component for `T` (once) and returns a reference node. Recursive types
    /// terminate because the name is claimed before the body is built. Two *different* Rust types
    /// claiming one name is recorded as a collision (see [`SchemaContext::finish`]).
    pub fn define<T: 'static>(
        &mut self,
        name: &str,
        build: impl FnOnce(&mut Self) -> SchemaNode,
    ) -> SchemaNode {
        let id = TypeId::of::<T>();
        match self.components.get(name) {
            Some((existing, _)) if *existing == id => {
                return SchemaNode::new(SchemaType::Ref(name.to_owned()));
            }
            Some(_) => {
                let message = format!(
                    "two different types are both named `{name}`; give one a distinct `#[schema(name = \"...\")]`"
                );
                if !self.collisions.contains(&message) {
                    self.collisions.push(message);
                }
                return SchemaNode::new(SchemaType::Ref(name.to_owned()));
            }
            None => {}
        }
        self.components
            .insert(name.to_owned(), (id, SchemaNode::new(SchemaType::Any)));
        let node = build(self);
        self.components.insert(name.to_owned(), (id, node));
        SchemaNode::new(SchemaType::Ref(name.to_owned()))
    }

    /// A component defined so far (an in-progress recursive definition is a placeholder).
    pub fn component(&self, name: &str) -> Option<&SchemaNode> {
        self.components.get(name).map(|(_, node)| node)
    }

    /// Describes `T` in this context.
    pub fn describe<T: Schema>(&mut self) -> SchemaNode {
        T::schema(self)
    }

    /// Returns the component map (sorted by name) or the name collisions found.
    ///
    /// # Errors
    ///
    /// Returns the names of the schema components that collided: two different types that share one
    /// component name.
    pub fn finish(self) -> Result<BTreeMap<String, SchemaNode>, Vec<String>> {
        if self.collisions.is_empty() {
            Ok(self
                .components
                .into_iter()
                .map(|(k, (_, v))| (k, v))
                .collect())
        } else {
            Err(self.collisions)
        }
    }
}

/// A type with a schema. Derive it with `#[derive(Schema)]`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no Steelwake schema",
    label = "this type cannot appear in a schema",
    note = "derive `Schema` for it, or use a supported type (primitives, String, Option, Vec, maps with String keys)"
)]
pub trait Schema {
    /// Describes this type, registering named components in `cx`.
    fn schema(cx: &mut SchemaContext) -> SchemaNode;
}

macro_rules! integer_schema {
    ($($t:ty => $format:literal, $min:expr;)*) => {
        $(impl Schema for $t {
            fn schema(_: &mut SchemaContext) -> SchemaNode {
                SchemaNode::new(SchemaType::Integer).with_constraints(|c| {
                    c.format = Some($format.to_owned());
                    c.minimum = $min;
                })
            }
        })*
    };
}

integer_schema! {
    i8 => "int32", None; i16 => "int32", None; i32 => "int32", None; i64 => "int64", None; isize => "int64", None;
    u8 => "int32", Some(0.0); u16 => "int32", Some(0.0); u32 => "int64", Some(0.0); u64 => "int64", Some(0.0); usize => "int64", Some(0.0);
}

impl Schema for bool {
    fn schema(_: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Boolean)
    }
}

impl Schema for f32 {
    fn schema(_: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Number).with_constraints(|c| c.format = Some("float".into()))
    }
}

impl Schema for f64 {
    fn schema(_: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Number).with_constraints(|c| c.format = Some("double".into()))
    }
}

impl Schema for String {
    fn schema(_: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::String)
    }
}

impl Schema for Value {
    fn schema(_: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Any)
    }
}

impl<T: Schema> Schema for Option<T> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        T::schema(cx).nullable()
    }
}

impl<T: Schema> Schema for Patch<T> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        T::schema(cx).nullable()
    }
}

impl<T: Schema> Schema for Vec<T> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Array(Box::new(T::schema(cx))))
    }
}

impl<T: Schema> Schema for Box<T> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        T::schema(cx)
    }
}

impl<T: Schema> Schema for Arc<T> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        T::schema(cx)
    }
}

impl<V: Schema> Schema for BTreeMap<String, V> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Map(Box::new(V::schema(cx))))
    }
}

impl<V: Schema> Schema for HashMap<String, V> {
    fn schema(cx: &mut SchemaContext) -> SchemaNode {
        SchemaNode::new(SchemaType::Map(Box::new(V::schema(cx))))
    }
}

// ---------------------------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------------------------

/// Builds deterministic field paths such as `items[2].name`.
#[derive(Debug, Default)]
pub struct FieldPath {
    text: String,
    marks: Vec<usize>,
}

impl FieldPath {
    /// An empty (root) path.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enters a named field.
    pub fn field(&mut self, name: &str) {
        self.marks.push(self.text.len());
        if !self.text.is_empty() {
            self.text.push('.');
        }
        self.text.push_str(name);
    }

    /// Enters a sequence element.
    pub fn index(&mut self, index: usize) {
        self.marks.push(self.text.len());
        self.text.push_str(&format!("[{index}]"));
    }

    /// Enters a map entry. Keys are user data, so only a placeholder is used, never the key.
    pub fn entry(&mut self) {
        self.marks.push(self.text.len());
        self.text.push_str("[*]");
    }

    /// Leaves the most recently entered segment.
    pub fn pop(&mut self) {
        if let Some(mark) = self.marks.pop() {
            self.text.truncate(mark);
        }
    }

    /// The current path.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Records an issue at the current path. `message` must not contain input values.
    pub fn issue(&self, issues: &mut Vec<FieldIssue>, code: &'static str, message: String) {
        issues.push(FieldIssue::new(self.text.clone(), code, message));
    }
}

/// Runtime validation. Derive it with `#[derive(Validate)]`.
pub trait Validate {
    /// Appends issues found at `path`.
    fn validate_at(&self, path: &mut FieldPath, issues: &mut Vec<FieldIssue>);

    /// Validates from the root. `Err` carries every issue in deterministic (declaration) order.
    ///
    /// # Errors
    ///
    /// Returns every [`FieldIssue`] found, in declaration order, when at least one check fails.
    fn validate(&self) -> Result<(), Vec<FieldIssue>> {
        let mut issues = Vec::new();
        self.validate_at(&mut FieldPath::new(), &mut issues);
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues)
        }
    }
}

impl<T: Validate> Validate for Option<T> {
    fn validate_at(&self, path: &mut FieldPath, issues: &mut Vec<FieldIssue>) {
        if let Some(v) = self {
            v.validate_at(path, issues);
        }
    }
}

impl<T: Validate> Validate for Box<T> {
    fn validate_at(&self, path: &mut FieldPath, issues: &mut Vec<FieldIssue>) {
        (**self).validate_at(path, issues);
    }
}

impl<T: Validate> Validate for Arc<T> {
    fn validate_at(&self, path: &mut FieldPath, issues: &mut Vec<FieldIssue>) {
        (**self).validate_at(path, issues);
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn validate_at(&self, path: &mut FieldPath, issues: &mut Vec<FieldIssue>) {
        for (i, item) in self.iter().enumerate() {
            path.index(i);
            item.validate_at(path, issues);
            path.pop();
        }
    }
}

impl<V: Validate> Validate for BTreeMap<String, V> {
    fn validate_at(&self, path: &mut FieldPath, issues: &mut Vec<FieldIssue>) {
        for value in self.values() {
            path.entry();
            value.validate_at(path, issues);
            path.pop();
        }
    }
}

/// Helpers the derive macro calls. Not a stable API for hand-written code.
#[doc(hidden)]
pub mod validators {
    use std::sync::OnceLock;

    /// How many "units" a value has: Unicode scalar values for strings, elements for collections.
    pub trait Measure {
        /// The measured length.
        fn measure(&self) -> u64;
    }

    impl Measure for str {
        fn measure(&self) -> u64 {
            self.chars().count() as u64
        }
    }

    impl Measure for String {
        fn measure(&self) -> u64 {
            self.chars().count() as u64
        }
    }

    impl<T> Measure for Vec<T> {
        fn measure(&self) -> u64 {
            self.len() as u64
        }
    }

    impl<K, V> Measure for std::collections::BTreeMap<K, V> {
        fn measure(&self) -> u64 {
            self.len() as u64
        }
    }

    impl<K, V> Measure for std::collections::HashMap<K, V> {
        fn measure(&self) -> u64 {
            self.len() as u64
        }
    }

    /// A numeric bound written in an attribute.
    #[derive(Clone, Copy)]
    pub enum Bound {
        /// An integer literal.
        Int(i128),
        /// A float literal.
        Float(f64),
    }

    /// Numbers that can be range-checked. Integers are compared exactly.
    pub trait Number: Copy {
        /// `Some(ordering)` of `self` against `bound` (`None` for NaN).
        fn cmp_bound(self, bound: Bound) -> Option<std::cmp::Ordering>;
    }

    /// Implements [`Number`] for an integer type. `$to_i128` and `$to_f64` convert `self`: through
    /// `From` where that exists, with a cast where it does not (64-bit values lose precision as a
    /// float, and the pointer-sized types have no `From` conversion at all).
    macro_rules! int_number {
        ($t:ty, |$v:ident| $to_i128:expr, |$w:ident| $to_f64:expr) => {
            impl Number for $t {
                fn cmp_bound(self, bound: Bound) -> Option<std::cmp::Ordering> {
                    match bound {
                        Bound::Int(b) => {
                            let $v = self;
                            Some(($to_i128).cmp(&b))
                        }
                        Bound::Float(b) => {
                            let $w = self;
                            ($to_f64).partial_cmp(&b)
                        }
                    }
                }
            }
        };
        (exact: $($t:ty),*) => {$(
            int_number!($t, |v| i128::from(v), |w| f64::from(w));
        )*};
        (wide: $($t:ty),*) => {$(
            int_number!(
                $t,
                |v| i128::from(v),
                // A 64-bit integer does not always fit a float exactly; the compare is then approximate.
                |w| {
                    #[allow(clippy::cast_precision_loss)]
                    let float = w as f64;
                    float
                }
            );
        )*};
        (pointer: $($t:ty),*) => {$(
            int_number!(
                $t,
                |v| v as i128,
                |w| {
                    #[allow(clippy::cast_precision_loss)]
                    let float = w as f64;
                    float
                }
            );
        )*};
    }
    int_number!(exact: i8, i16, i32, u8, u16, u32);
    int_number!(wide: i64, u64);
    int_number!(pointer: isize, usize);

    macro_rules! float_number {
        ($($t:ty),*) => {$(
            impl Number for $t {
                fn cmp_bound(self, bound: Bound) -> Option<std::cmp::Ordering> {
                    let b = match bound {
                        #[allow(clippy::cast_precision_loss)]
                        Bound::Int(i) => i as f64,
                        Bound::Float(f) => f,
                    };
                    f64::from(self).partial_cmp(&b)
                }
            }
        )*};
    }
    float_number!(f32, f64);

    /// `true` when `value` is within the inclusive bounds (a NaN is never in range).
    pub fn in_range<N: Number>(value: N, min: Option<Bound>, max: Option<Bound>) -> bool {
        use std::cmp::Ordering::{Greater, Less};
        if let Some(min) = min {
            if !matches!(value.cmp_bound(min), Some(o) if o != Less) {
                return false;
            }
        }
        if let Some(max) = max {
            if !matches!(value.cmp_bound(max), Some(o) if o != Greater) {
                return false;
            }
        }
        true
    }

    /// `true` when the measured length is within the inclusive bounds.
    pub fn length_ok<M: Measure + ?Sized>(value: &M, min: Option<u64>, max: Option<u64>) -> bool {
        let n = value.measure();
        min.is_none_or(|m| n >= m) && max.is_none_or(|m| n <= m)
    }

    /// Strings that can be email-checked.
    pub trait AsStr {
        /// The text.
        fn as_text(&self) -> &str;
    }

    impl AsStr for String {
        fn as_text(&self) -> &str {
            self
        }
    }

    impl AsStr for str {
        fn as_text(&self) -> &str {
            self
        }
    }

    /// Email check via the `email_address` crate.
    pub fn email<S: AsStr + ?Sized>(value: &S) -> bool {
        email_address::EmailAddress::is_valid(value.as_text())
    }

    /// A compiled, size-limited, linear-time pattern.
    pub struct Pattern(Option<regex_lite::Regex>);

    impl Pattern {
        /// Compiles `source`; the derive checks it at build time, so a failure here is not expected.
        pub fn new(source: &str) -> Self {
            Self(
                regex_lite::RegexBuilder::new(source)
                    .size_limit(1 << 20)
                    .build()
                    .ok(),
            )
        }

        /// Whether `text` matches. A pattern that failed to compile matches nothing.
        pub fn is_match(&self, text: &str) -> bool {
            self.0.as_ref().is_some_and(|re| re.is_match(text))
        }
    }

    /// Lazily compiles a pattern once.
    pub fn pattern<'a>(cell: &'a OnceLock<Pattern>, source: &str) -> &'a Pattern {
        cell.get_or_init(|| Pattern::new(source))
    }

    /// Strings that can be pattern-checked.
    pub fn pattern_ok<S: AsStr + ?Sized>(
        cell: &OnceLock<Pattern>,
        source: &str,
        value: &S,
    ) -> bool {
        pattern(cell, source).is_match(value.as_text())
    }
}
