//! `OpenAPI` 3.1 generation from the frozen [`AppDescriptor`] (never from a running app).
//!
//! Deterministic: the same descriptor and options always produce byte-identical JSON (all maps are
//! sorted, operations are keyed by method). Undocumented routes are listed with
//! `x-steelwake-undocumented: true` and no schemas; wildcard routes (which `OpenAPI` cannot express)
//! are left out of `paths` and named in `x-steelwake-unrepresentable`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::describe::{AppDescriptor, RouteInfo};
use crate::doc::RouteDocInfo;

/// Options for [`generate`].
#[derive(Debug, Clone)]
pub struct OpenApiOptions {
    /// `info.title`.
    pub title: String,
    /// `info.version`.
    pub version: String,
    /// `info.description`.
    pub description: Option<String>,
    /// `servers[].url`.
    pub servers: Vec<String>,
    /// Security scheme definitions by name (see [`OpenApiOptions::bearer_jwt`]).
    pub security_schemes: BTreeMap<String, Value>,
}

impl OpenApiOptions {
    /// Options with a title and version.
    pub fn new(title: &str, version: &str) -> Self {
        Self {
            title: title.to_owned(),
            version: version.to_owned(),
            description: None,
            servers: Vec::new(),
            security_schemes: BTreeMap::new(),
        }
    }

    /// Adds a server URL.
    #[must_use]
    pub fn server(mut self, url: &str) -> Self {
        self.servers.push(url.to_owned());
        self
    }

    /// Sets the description.
    #[must_use]
    pub fn description(mut self, text: &str) -> Self {
        self.description = Some(text.to_owned());
        self
    }

    /// Declares an HTTP bearer (JWT) scheme called `name`.
    #[must_use]
    pub fn bearer_jwt(mut self, name: &str) -> Self {
        self.security_schemes.insert(
            name.to_owned(),
            json!({"type": "http", "scheme": "bearer", "bearerFormat": "JWT"}),
        );
        self
    }

    /// Declares an API key header scheme called `name`.
    #[must_use]
    pub fn api_key_header(mut self, name: &str, header: &str) -> Self {
        self.security_schemes.insert(
            name.to_owned(),
            json!({"type": "apiKey", "in": "header", "name": header}),
        );
        self
    }
}

/// The RFC 9457 problem document as rendered by Steelwake.
pub fn problem_schema() -> Value {
    json!({
        "type": "object",
        "required": ["type", "title", "status", "detail", "instance", "code", "request_id"],
        "properties": {
            "type": {"type": "string"},
            "title": {"type": "string"},
            "status": {"type": "integer"},
            "detail": {"type": "string"},
            "instance": {"type": "string"},
            "code": {"type": "string", "description": "Stable Steelwake diagnostic code, e.g. SWK-E130."},
            "request_id": {"type": "string"},
            "errors": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["path", "code", "message"],
                    "properties": {
                        "path": {"type": "string"},
                        "code": {"type": "string"},
                        "message": {"type": "string"}
                    }
                }
            }
        }
    })
}

fn fallback_operation_id(route: &RouteInfo) -> String {
    let mut id = route.method.to_ascii_lowercase();
    for segment in route.path.split('/').filter(|s| !s.is_empty()) {
        id.push('_');
        let name = segment.trim_start_matches('{').trim_end_matches('}');
        id.extend(
            name.chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }),
        );
    }
    id
}

fn is_wildcard(path: &str) -> bool {
    path.contains("{*")
}

/// What the operations referenced while they were built: the shared parts of the document follow from it.
#[derive(Default)]
struct Usage {
    tags: BTreeSet<String>,
    schemes: BTreeSet<String>,
    needs_problem: bool,
}

/// The operation object of a documented route.
fn documented_operation(doc: &RouteDocInfo, usage: &mut Usage) -> Map<String, Value> {
    let mut operation = Map::new();
    operation.insert("operationId".into(), json!(doc.operation_id));
    if let Some(s) = &doc.summary {
        operation.insert("summary".into(), json!(s));
    }
    if let Some(d) = &doc.description {
        operation.insert("description".into(), json!(d));
    }
    if !doc.tags.is_empty() {
        operation.insert("tags".into(), json!(doc.tags));
        usage.tags.extend(doc.tags.iter().cloned());
    }
    if doc.deprecated {
        operation.insert("deprecated".into(), json!(true));
    }
    let parameters: Vec<Value> = doc
        .parameters
        .iter()
        .map(|p| json!({"name": p.name, "in": p.location, "required": p.required, "schema": p.schema}))
        .collect();
    if !parameters.is_empty() {
        operation.insert("parameters".into(), Value::Array(parameters));
    }
    if let Some(body) = &doc.request_body {
        operation.insert(
            "requestBody".into(),
            json!({"required": true, "content": {"application/json": {"schema": body}}}),
        );
    }
    operation.insert("responses".into(), Value::Object(responses(doc, usage)));
    if !doc.security.is_empty() {
        let requirements: Vec<Value> = doc
            .security
            .iter()
            .map(|s| json!({ s.as_str(): [] }))
            .collect();
        usage.schemes.extend(doc.security.iter().cloned());
        operation.insert("security".into(), Value::Array(requirements));
    }
    operation
}

/// The declared responses of a route, then one problem response per documented error status that no
/// declared response already covers.
fn responses(doc: &RouteDocInfo, usage: &mut Usage) -> Map<String, Value> {
    let mut responses = Map::new();
    for r in &doc.responses {
        let mut response = Map::new();
        response.insert("description".into(), json!(r.description));
        if let Some(schema) = &r.schema {
            response.insert(
                "content".into(),
                json!({"application/json": {"schema": schema}}),
            );
        }
        responses.insert(r.status.to_string(), Value::Object(response));
    }
    let mut by_status: BTreeMap<u16, Vec<String>> = BTreeMap::new();
    for e in &doc.errors {
        by_status
            .entry(e.status)
            .or_default()
            .push(format!("{} ({})", e.title, e.code));
    }
    for (status, titles) in by_status {
        usage.needs_problem = true;
        responses.entry(status.to_string()).or_insert_with(|| {
            json!({
                "description": titles.join("; "),
                "content": {"application/problem+json": {"schema": {"$ref": "#/components/schemas/Problem"}}}
            })
        });
    }
    responses
}

/// The operation object of an undocumented route, with a unique generated operation ID.
fn undocumented_operation(
    route: &RouteInfo,
    used_ids: &mut BTreeSet<String>,
) -> Map<String, Value> {
    let mut operation = Map::new();
    let base = fallback_operation_id(route);
    let mut id = base.clone();
    let mut n = 2;
    while !used_ids.insert(id.clone()) {
        id = format!("{base}_{n}");
        n += 1;
    }
    operation.insert("operationId".into(), json!(id));
    operation.insert("x-steelwake-undocumented".into(), json!(true));
    let parameters: Vec<Value> = crate::doc::template_params(&route.path)
        .into_iter()
        .map(|(name, _)| json!({"name": name, "in": "path", "required": true, "schema": {"type": "string"}}))
        .collect();
    if !parameters.is_empty() {
        operation.insert("parameters".into(), Value::Array(parameters));
    }
    operation.insert(
        "responses".into(),
        json!({"default": {"description": "Undocumented: the response shape is not declared."}}),
    );
    operation
}

/// The `components` object: the descriptor's schemas, the shared `Problem` schema when some route
/// documents an error, and the security schemes that routes actually use.
fn components(
    descriptor: &AppDescriptor,
    options: &OpenApiOptions,
    usage: &Usage,
) -> Map<String, Value> {
    let mut schemas: Map<String, Value> = descriptor
        .schemas
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if usage.needs_problem {
        schemas.insert("Problem".into(), problem_schema());
    }
    let mut components = Map::new();
    components.insert("schemas".into(), Value::Object(schemas));
    let schemes: Map<String, Value> = options
        .security_schemes
        .iter()
        .filter(|(name, _)| usage.schemes.contains(*name))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if !schemes.is_empty() {
        components.insert("securitySchemes".into(), Value::Object(schemes));
    }
    components
}

/// Builds the `OpenAPI` 3.1 document.
pub fn generate(descriptor: &AppDescriptor, options: &OpenApiOptions) -> Value {
    let mut paths: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut unrepresentable = Vec::new();
    let mut used_ids: BTreeSet<String> = descriptor
        .routes
        .iter()
        .filter_map(|r| r.doc.as_ref().map(|d| d.operation_id.clone()))
        .collect();
    let mut usage = Usage::default();

    for route in &descriptor.routes {
        if is_wildcard(&route.path) {
            unrepresentable.push(route.id.clone());
            continue;
        }
        let operation = match &route.doc {
            Some(doc) => documented_operation(doc, &mut usage),
            None => undocumented_operation(route, &mut used_ids),
        };
        paths
            .entry(route.path.clone())
            .or_default()
            .insert(route.method.to_ascii_lowercase(), Value::Object(operation));
    }

    let components = components(descriptor, options, &usage);

    let mut info = Map::new();
    info.insert("title".into(), json!(options.title));
    info.insert("version".into(), json!(options.version));
    if let Some(d) = &options.description {
        info.insert("description".into(), json!(d));
    }
    let mut doc = Map::new();
    doc.insert("openapi".into(), json!("3.1.0"));
    doc.insert("x-steelwake-generated".into(), json!(true));
    doc.insert("info".into(), Value::Object(info));
    if !options.servers.is_empty() {
        doc.insert(
            "servers".into(),
            Value::Array(options.servers.iter().map(|u| json!({"url": u})).collect()),
        );
    }
    if !usage.tags.is_empty() {
        doc.insert(
            "tags".into(),
            Value::Array(usage.tags.iter().map(|t| json!({"name": t})).collect()),
        );
    }
    doc.insert(
        "paths".into(),
        Value::Object(
            paths
                .into_iter()
                .map(|(k, v)| (k, Value::Object(v)))
                .collect(),
        ),
    );
    doc.insert("components".into(), Value::Object(components));
    if !unrepresentable.is_empty() {
        doc.insert("x-steelwake-unrepresentable".into(), json!(unrepresentable));
    }
    Value::Object(doc)
}

/// The document as stable pretty-printed JSON with a trailing newline.
pub fn to_pretty_json(document: &Value) -> String {
    let mut text = serde_json::to_string_pretty(document).unwrap_or_default();
    text.push('\n');
    text
}
