//! Route documentation metadata: the single, explicit source for `OpenAPI` and SDK generation.
//!
//! Nothing here is inferred from handler bodies. A route is *documented* only when the application
//! attaches a [`RouteDoc`] to it with `App::document`/`Module::document`; every other route stays
//! in the descriptor and in generated specs as `x-steelwake-undocumented` with no schemas, so tools
//! never present it as typed.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;

use crate::codes::ErrorCode;
use crate::schema::{Schema, SchemaContext, SchemaNode, SchemaType};

pub(crate) type SchemaFn = Arc<dyn Fn(&mut SchemaContext) -> SchemaNode + Send + Sync>;

fn schema_fn<T: Schema>() -> SchemaFn {
    Arc::new(|cx| T::schema(cx))
}

/// Documentation for one operation. Build with [`RouteDoc::new`].
///
/// ```
/// use steelwake_core::{RouteDoc, codes};
/// let doc = RouteDoc::new("getUser").summary("Fetch a user").tag("users")
///     .path_param::<u64>("id")
///     .empty_response(204, "Gone")
///     .error(&codes::NOT_FOUND);
/// # let _ = doc;
/// ```
#[derive(Clone)]
pub struct RouteDoc {
    pub(crate) operation_id: String,
    pub(crate) summary: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) deprecated: bool,
    pub(crate) security: Vec<String>,
    pub(crate) path_params: Vec<(String, SchemaFn)>,
    pub(crate) query: Option<SchemaFn>,
    pub(crate) request: Option<SchemaFn>,
    pub(crate) responses: Vec<(u16, String, Option<SchemaFn>)>,
    pub(crate) errors: Vec<&'static ErrorCode>,
}

impl std::fmt::Debug for RouteDoc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteDoc")
            .field("operation_id", &self.operation_id)
            .finish_non_exhaustive()
    }
}

impl RouteDoc {
    /// Starts documentation with the operation ID (must be unique, `[A-Za-z][A-Za-z0-9_]*`).
    pub fn new(operation_id: &str) -> Self {
        Self {
            operation_id: operation_id.to_owned(),
            summary: None,
            description: None,
            tags: Vec::new(),
            deprecated: false,
            security: Vec::new(),
            path_params: Vec::new(),
            query: None,
            request: None,
            responses: Vec::new(),
            errors: Vec::new(),
        }
    }

    /// One-line summary.
    #[must_use]
    pub fn summary(mut self, text: &str) -> Self {
        self.summary = Some(text.to_owned());
        self
    }

    /// Longer description.
    #[must_use]
    pub fn description(mut self, text: &str) -> Self {
        self.description = Some(text.to_owned());
        self
    }

    /// Adds a tag.
    #[must_use]
    pub fn tag(mut self, tag: &str) -> Self {
        self.tags.push(tag.to_owned());
        self
    }

    /// Marks the operation deprecated.
    #[must_use]
    pub fn deprecated(mut self) -> Self {
        self.deprecated = true;
        self
    }

    /// Requires the named security scheme (declared in the `OpenAPI` options).
    #[must_use]
    pub fn secured(mut self, scheme: &str) -> Self {
        self.security.push(scheme.to_owned());
        self
    }

    /// Gives path parameter `name` a type. Undeclared template parameters default to strings.
    #[must_use]
    pub fn path_param<T: Schema>(mut self, name: &str) -> Self {
        self.path_params.push((name.to_owned(), schema_fn::<T>()));
        self
    }

    /// Declares the query string as a struct; each field becomes a query parameter.
    #[must_use]
    pub fn query<T: Schema>(mut self) -> Self {
        self.query = Some(schema_fn::<T>());
        self
    }

    /// Declares a JSON request body.
    #[must_use]
    pub fn body<T: Schema>(mut self) -> Self {
        self.request = Some(schema_fn::<T>());
        self
    }

    /// Declares a JSON response for `status`.
    #[must_use]
    pub fn response<T: Schema>(mut self, status: u16, description: &str) -> Self {
        self.responses
            .push((status, description.to_owned(), Some(schema_fn::<T>())));
        self
    }

    /// Declares a response without a body (`204`, redirects...).
    #[must_use]
    pub fn empty_response(mut self, status: u16, description: &str) -> Self {
        self.responses.push((status, description.to_owned(), None));
        self
    }

    /// Declares an error this operation can return, by its registered code.
    #[must_use]
    pub fn error(mut self, code: &'static ErrorCode) -> Self {
        self.errors.push(code);
        self
    }
}

/// A parameter in the descriptor.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ParameterInfo {
    /// Parameter name.
    pub name: String,
    /// `path` or `query`.
    pub location: String,
    /// Whether it must be present.
    pub required: bool,
    /// JSON Schema of the value.
    pub schema: Value,
}

/// A documented response.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResponseInfo {
    /// HTTP status.
    pub status: u16,
    /// Description.
    pub description: String,
    /// JSON body schema, if any.
    pub schema: Option<Value>,
}

/// A documented error.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ErrorInfo {
    /// HTTP status.
    pub status: u16,
    /// Stable code such as `SWK-E130`.
    pub code: String,
    /// Registered title.
    pub title: String,
}

/// The serialisable documentation of one route, resolved against the shared schema context.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RouteDocInfo {
    /// Operation ID.
    pub operation_id: String,
    /// Summary.
    pub summary: Option<String>,
    /// Description.
    pub description: Option<String>,
    /// Tags.
    pub tags: Vec<String>,
    /// Deprecated flag.
    pub deprecated: bool,
    /// Required security scheme names.
    pub security: Vec<String>,
    /// Path then query parameters.
    pub parameters: Vec<ParameterInfo>,
    /// JSON request body schema.
    pub request_body: Option<Value>,
    /// Responses sorted by status.
    pub responses: Vec<ResponseInfo>,
    /// Errors sorted by code.
    pub errors: Vec<ErrorInfo>,
}

/// `{name}` and `{*name}` segments of a route template, in order, with the wildcard flag.
pub(crate) fn template_params(path: &str) -> Vec<(String, bool)> {
    path.split('/')
        .filter_map(|segment| {
            let inner = segment.strip_prefix('{')?.strip_suffix('}')?;
            Some(match inner.strip_prefix('*') {
                Some(name) => (name.to_owned(), true),
                None => (inner.to_owned(), false),
            })
        })
        .collect()
}

fn valid_operation_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Resolves `doc` for the route template `path`. `Err` is a human-readable reason.
pub(crate) fn resolve(
    doc: &RouteDoc,
    path: &str,
    cx: &mut SchemaContext,
) -> Result<RouteDocInfo, String> {
    if !valid_operation_id(&doc.operation_id) {
        return Err(format!(
            "operation id `{}` must match [A-Za-z][A-Za-z0-9_]*",
            doc.operation_id
        ));
    }
    let params = template_params(path);
    for (declared, _) in &doc.path_params {
        if !params.iter().any(|(name, _)| name == declared) {
            return Err(format!(
                "path parameter `{declared}` is documented but `{path}` has no `{{{declared}}}`"
            ));
        }
    }
    let mut parameters = Vec::new();
    for (name, _wildcard) in &params {
        let node = match doc
            .path_params
            .iter()
            .find(|(declared, _)| declared == name)
        {
            Some((_, f)) => f(cx),
            None => SchemaNode::new(SchemaType::String),
        };
        parameters.push(ParameterInfo {
            name: name.clone(),
            location: "path".into(),
            required: true,
            schema: node.to_json(),
        });
    }
    if let Some(query) = &doc.query {
        let node = query(cx);
        let object = match &node.ty {
            SchemaType::Ref(name) => match cx.component(name).map(|n| &n.ty) {
                Some(SchemaType::Object(object)) => object.clone(),
                _ => return Err("the query type must be a struct".into()),
            },
            SchemaType::Object(object) => object.clone(),
            _ => return Err("the query type must be a struct".into()),
        };
        for property in object.properties {
            if params.iter().any(|(name, _)| *name == property.name) {
                return Err(format!(
                    "query field `{}` has the same name as a path parameter",
                    property.name
                ));
            }
            parameters.push(ParameterInfo {
                name: property.name,
                location: "query".into(),
                required: property.required,
                schema: property.node.to_json(),
            });
        }
    }
    let request_body = doc.request.as_ref().map(|f| f(cx).to_json());
    let mut responses: Vec<ResponseInfo> = doc
        .responses
        .iter()
        .map(|(status, description, schema)| ResponseInfo {
            status: *status,
            description: description.clone(),
            schema: schema.as_ref().map(|f| f(cx).to_json()),
        })
        .collect();
    responses.sort_by_key(|r| r.status);
    if let Some(pair) = responses.windows(2).find(|w| w[0].status == w[1].status) {
        return Err(format!("status {} is documented twice", pair[0].status));
    }
    if responses.iter().all(|r| !(200..300).contains(&r.status)) {
        return Err("at least one 2xx response must be documented".into());
    }
    let mut errors: Vec<ErrorInfo> = doc
        .errors
        .iter()
        .map(|c| ErrorInfo {
            status: c.status.as_u16(),
            code: c.id.to_owned(),
            title: c.title.to_owned(),
        })
        .collect();
    errors.sort_by(|a, b| a.code.cmp(&b.code));
    errors.dedup_by(|a, b| a.code == b.code);
    let mut tags = doc.tags.clone();
    tags.sort();
    tags.dedup();
    Ok(RouteDocInfo {
        operation_id: doc.operation_id.clone(),
        summary: doc.summary.clone(),
        description: doc.description.clone(),
        tags,
        deprecated: doc.deprecated,
        security: doc.security.clone(),
        parameters,
        request_body,
        responses,
        errors,
    })
}

/// Names of components referenced from `value` through `$ref`.
pub(crate) fn collect_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if key == "$ref" {
                    if let Some(name) = v
                        .as_str()
                        .and_then(|s| s.strip_prefix("#/components/schemas/"))
                    {
                        out.push(name.to_owned());
                    }
                } else {
                    collect_refs(v, out);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_refs(v, out)),
        _ => {}
    }
}

/// Keeps only components reachable from `roots`.
pub(crate) fn prune(
    components: BTreeMap<String, Value>,
    roots: &[&Value],
) -> BTreeMap<String, Value> {
    let mut wanted: Vec<String> = Vec::new();
    for root in roots {
        collect_refs(root, &mut wanted);
    }
    let mut keep = std::collections::BTreeSet::new();
    while let Some(name) = wanted.pop() {
        if keep.insert(name.clone()) {
            if let Some(component) = components.get(&name) {
                collect_refs(component, &mut wanted);
            }
        }
    }
    components
        .into_iter()
        .filter(|(name, _)| keep.contains(name))
        .collect()
}
