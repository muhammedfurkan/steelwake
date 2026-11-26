//! API compatibility check between two generated `OpenAPI` documents.
//!
//! Caveats, by design: the comparison is **direction-agnostic** because a schema can be used for
//! requests and responses at once, so it reports what *could* break a client or a server, not what
//! certainly will. It recognises: removed operations, removed success statuses, removed or retyped
//! properties, newly required properties/parameters/bodies, removed enum values (narrowing) and
//! tightened constraints. Added enum values are reported as compatible with a caveat (exhaustive
//! client `switch`es on a response enum can break). It does not understand `oneOf`/`allOf`.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

/// How serious a change is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// May break existing clients or servers.
    Breaking,
    /// Backwards compatible (possibly with a caveat in the detail).
    Compatible,
}

/// One difference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// Severity.
    pub severity: Severity,
    /// Stable kind, e.g. `operation_removed`.
    pub kind: &'static str,
    /// Where: `GET /users/{id}` or `GET /users/{id} response 200 .name`.
    pub location: String,
    /// Explanation.
    pub detail: String,
}

fn deref<'a>(doc: &'a Value, schema: &'a Value) -> &'a Value {
    match schema
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix("#/components/schemas/"))
    {
        Some(name) => doc["components"]["schemas"].get(name).unwrap_or(schema),
        None => schema,
    }
}

struct Ctx<'a> {
    old: &'a Value,
    new: &'a Value,
    changes: Vec<Change>,
    seen: BTreeSet<(String, String)>,
}

impl Ctx<'_> {
    fn push(&mut self, severity: Severity, kind: &'static str, location: &str, detail: String) {
        self.changes.push(Change {
            severity,
            kind,
            location: location.to_owned(),
            detail,
        });
    }

    fn schema(&mut self, old: &Value, new: &Value, at: &str) {
        // A schema pair is compared once, wherever it is reached: this also stops recursion
        // through self-referential `$ref`s (the location would otherwise keep growing).
        if !self.seen.insert((old.to_string(), new.to_string())) {
            return;
        }
        let (o, n) = (deref(self.old, old), deref(self.new, new));
        if o.get("type") != n.get("type") {
            self.push(
                Severity::Breaking,
                "type_changed",
                at,
                format!(
                    "type changed from {} to {}",
                    o.get("type").unwrap_or(&Value::Null),
                    n.get("type").unwrap_or(&Value::Null)
                ),
            );
            return;
        }
        self.properties(o, n, at);
        if let (Some(oi), Some(ni)) = (o.get("items"), n.get("items")) {
            self.schema(oi, ni, &format!("{at} []"));
        }
        self.enums(o, n, at);
        self.constraints(o, n, at);
        if o.get("pattern") != n.get("pattern") {
            self.push(
                Severity::Breaking,
                "pattern_changed",
                at,
                "`pattern` changed".to_owned(),
            );
        }
    }

    /// Property changes: removed, added (optional or required) and newly required properties.
    fn properties(&mut self, o: &Value, n: &Value, at: &str) {
        let (op, np) = (
            o.get("properties").and_then(Value::as_object),
            n.get("properties").and_then(Value::as_object),
        );
        if let (Some(op), Some(np)) = (op, np) {
            let old_required: BTreeSet<&str> = o["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let new_required: BTreeSet<&str> = n["required"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            for (name, schema) in op {
                match np.get(name) {
                    None => self.push(
                        Severity::Breaking,
                        "property_removed",
                        at,
                        format!("property `{name}` was removed"),
                    ),
                    Some(new_schema) => self.schema(schema, new_schema, &format!("{at} .{name}")),
                }
            }
            for name in np.keys().filter(|k| !op.contains_key(*k)) {
                if new_required.contains(name.as_str()) {
                    self.push(
                        Severity::Breaking,
                        "required_property_added",
                        at,
                        format!("new required property `{name}`"),
                    );
                } else {
                    self.push(
                        Severity::Compatible,
                        "property_added",
                        at,
                        format!("new optional property `{name}`"),
                    );
                }
            }
            for name in new_required
                .difference(&old_required)
                .filter(|n| op.contains_key(**n))
            {
                self.push(
                    Severity::Breaking,
                    "property_became_required",
                    at,
                    format!("property `{name}` became required"),
                );
            }
        }
    }

    /// Enum values removed (narrowing) or added (widening).
    fn enums(&mut self, o: &Value, n: &Value, at: &str) {
        if let (Some(oe), Some(ne)) = (
            o.get("enum").and_then(Value::as_array),
            n.get("enum").and_then(Value::as_array),
        ) {
            for v in oe.iter().filter(|v| !ne.contains(v)) {
                self.push(
                    Severity::Breaking,
                    "enum_narrowed",
                    at,
                    format!("enum value {v} was removed"),
                );
            }
            for v in ne.iter().filter(|v| !oe.contains(v)) {
                self.push(Severity::Compatible, "enum_widened", at, format!("enum value {v} was added (exhaustive client switches on responses may break)"));
            }
        }
    }

    /// Numeric constraints (tightened or loosened), checked per keyword.
    fn constraints(&mut self, o: &Value, n: &Value, at: &str) {
        // constraints: (key, tightening direction: true = larger is tighter)
        for (key, larger_is_tighter) in [
            ("minLength", true),
            ("maxLength", false),
            ("minItems", true),
            ("maxItems", false),
            ("minimum", true),
            ("maximum", false),
        ] {
            let (ov, nv) = (
                o.get(key).and_then(Value::as_f64),
                n.get(key).and_then(Value::as_f64),
            );
            match (ov, nv) {
                (Some(a), Some(b)) if (b > a) == larger_is_tighter && a != b => self.push(
                    Severity::Breaking,
                    "constraint_tightened",
                    at,
                    format!("`{key}` changed from {a} to {b}"),
                ),
                (None, Some(b)) => self.push(
                    Severity::Breaking,
                    "constraint_tightened",
                    at,
                    format!("`{key}` = {b} was added"),
                ),
                (Some(a), None) => self.push(
                    Severity::Compatible,
                    "constraint_loosened",
                    at,
                    format!("`{key}` = {a} was removed"),
                ),
                (Some(a), Some(b)) if a != b => self.push(
                    Severity::Compatible,
                    "constraint_loosened",
                    at,
                    format!("`{key}` changed from {a} to {b}"),
                ),
                _ => {}
            }
        }
    }

    /// Compares one operation that exists in both documents: success responses, request body, parameters.
    fn operation(&mut self, label: &str, old_op: &Value, new_op: &Value) {
        // success statuses
        for status in old_op["responses"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(s, _)| s)
            .filter(|s| s.starts_with('2'))
        {
            match new_op["responses"].get(status) {
                None => self.push(
                    Severity::Breaking,
                    "status_removed",
                    label,
                    format!("success status {status} is no longer documented"),
                ),
                Some(new_resp) => {
                    let old_schema =
                        &old_op["responses"][status]["content"]["application/json"]["schema"];
                    let new_schema = &new_resp["content"]["application/json"]["schema"];
                    match (old_schema.is_null(), new_schema.is_null()) {
                        (false, false) => self.schema(
                            old_schema,
                            new_schema,
                            &format!("{label} response {status}"),
                        ),
                        (false, true) => self.push(
                            Severity::Breaking,
                            "response_body_removed",
                            label,
                            format!("response {status} lost its body"),
                        ),
                        _ => {}
                    }
                }
            }
        }
        // request body
        let (ob, nb) = (&old_op["requestBody"], &new_op["requestBody"]);
        match (ob.is_null(), nb.is_null()) {
            (true, false) => self.push(
                Severity::Breaking,
                "request_body_added",
                label,
                "a request body is now required".into(),
            ),
            (false, true) => self.push(
                Severity::Compatible,
                "request_body_removed",
                label,
                "the request body is no longer declared".into(),
            ),
            (false, false) => self.schema(
                &ob["content"]["application/json"]["schema"],
                &nb["content"]["application/json"]["schema"],
                &format!("{label} request"),
            ),
            (true, true) => {}
        }
        // parameters
        let old_params: BTreeSet<(String, String)> = params(old_op);
        for (name, location) in params(new_op).difference(&old_params) {
            let required = new_op["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["name"] == *name && p["in"] == *location && p["required"] == true);
            if required {
                self.push(
                    Severity::Breaking,
                    "required_parameter_added",
                    label,
                    format!("new required {location} parameter `{name}`"),
                );
            } else {
                self.push(
                    Severity::Compatible,
                    "optional_parameter_added",
                    label,
                    format!("new optional {location} parameter `{name}`"),
                );
            }
        }
    }
}

/// Compares two `OpenAPI` documents (old → new).
pub fn diff(old: &Value, new: &Value) -> Vec<Change> {
    let mut cx = Ctx {
        old,
        new,
        changes: Vec::new(),
        seen: BTreeSet::new(),
    };
    let empty = serde_json::Map::new();
    let old_paths = old["paths"].as_object().unwrap_or(&empty);
    let new_paths = new["paths"].as_object().unwrap_or(&empty);
    for (path, old_item) in old_paths {
        for (method, old_op) in old_item.as_object().into_iter().flatten() {
            let label = format!("{} {path}", method.to_ascii_uppercase());
            let Some(new_op) = new_paths.get(path).and_then(|i| i.get(method)) else {
                cx.push(
                    Severity::Breaking,
                    "operation_removed",
                    &label,
                    "the operation no longer exists".into(),
                );
                continue;
            };
            cx.operation(&label, old_op, new_op);
        }
    }
    for (path, item) in new_paths {
        for method in item.as_object().into_iter().flatten().map(|(m, _)| m) {
            if old_paths.get(path).and_then(|i| i.get(method)).is_none() {
                cx.push(
                    Severity::Compatible,
                    "operation_added",
                    &format!("{} {path}", method.to_ascii_uppercase()),
                    "new operation".into(),
                );
            }
        }
    }
    cx.changes
        .sort_by(|a, b| (&a.location, a.kind, &a.detail).cmp(&(&b.location, b.kind, &b.detail)));
    cx.changes
}

fn params(op: &Value) -> BTreeSet<(String, String)> {
    op["parameters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p["name"].as_str()?.to_owned(), p["in"].as_str()?.to_owned())))
        .collect()
}
