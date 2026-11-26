//! The agent manifest (v1): a versioned, deterministic, secret-free description of a project.
//!
//! It is derived from the [`AppDescriptor`] (the declared registrations, never a scan and never a
//! running app) plus facts the CLI adds from the project directory (name, tests, a fingerprint of the
//! source files). Two runs over the same declarations and sources produce byte-identical output:
//! maps are sorted, there are no timestamps, and the `generated_revision` is a hash.
//!
//! The manifest only knows what was declared. It records what it cannot know as `null` fields and
//! as entries in `warnings`; it never invents hooks, routes added by other means, or module files.
//!
//! Compatibility rules (see `docs/schemas/manifest-v1.schema.json`): `schema_version` is
//! `MAJOR.MINOR`. A reader must reject another MAJOR; a MINOR bump only adds optional fields or
//! enum-like values, so a reader of `1.0` must ignore unknown fields of a `1.x` manifest.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::codes;
use crate::describe::{AppDescriptor, RouteInfo};

/// The manifest schema version emitted by this crate.
pub const SCHEMA_VERSION: &str = "1.0";
/// The framework version recorded in every manifest.
pub const FRAMEWORK_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Sections [`page`] can list, in manifest order.
pub const SECTIONS: [&str; 8] = [
    "modules",
    "routes",
    "providers",
    "plugins",
    "errors",
    "tests",
    "schemas",
    "warnings",
];
/// Default page size of [`page`].
pub const DEFAULT_LIMIT: usize = 50;
/// Largest page size of [`page`].
pub const MAX_LIMIT: usize = 200;
/// A page stops growing once its items serialise to more than this many bytes (at least one item is returned).
pub const MAX_PAGE_BYTES: usize = 256 * 1024;

/// The project the manifest describes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// Package name (empty until the CLI fills it in).
    pub name: String,
}

/// A module of the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestModule {
    /// Unique module ID (`root`, `users`, `users.admin`).
    pub id: String,
    /// The module's own name.
    pub name: String,
    /// Dotted module path; `null` for the root module.
    pub path: Option<String>,
    /// Full URL prefix.
    pub prefix: String,
    /// Parent module ID; `null` for the root.
    pub parent: Option<String>,
    /// Exported provider types.
    pub exports: Vec<String>,
}

/// A route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestRoute {
    /// `METHOD path`.
    pub id: String,
    /// HTTP method.
    pub method: String,
    /// Full path pattern.
    pub path: String,
    /// Owning module ID.
    pub module_id: String,
    /// Handler type name.
    pub handler: String,
    /// `path:line` relative to the Cargo workspace root, or `external:<file>:line`; `null` if unknown.
    pub source: Option<String>,
    /// Operation ID; `null` for an undocumented route.
    pub operation_id: Option<String>,
    /// Required security schemes; `null` when the route is undocumented (unknown, not "none").
    pub auth: Option<Vec<String>>,
    /// `{"parameters":[…],"body":schema|null}`; `null` when undocumented.
    pub input_schema: Option<Value>,
    /// Map of status → JSON Schema (or `null` for a body-less response); `null` when undocumented.
    pub output_schema: Option<Value>,
    /// Declared response and error statuses, ascending.
    pub statuses: Vec<u16>,
    /// Hooks applying to the route. Always `null` in v1: hooks are not part of the descriptor.
    pub hooks: Option<Vec<String>>,
}

/// A provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestProvider {
    /// `module_id::TypeName`.
    pub id: String,
    /// Rust type name.
    #[serde(rename = "type")]
    pub type_name: String,
    /// Owning module ID (the DI scope).
    pub scope: String,
    /// `value` or `factory`.
    pub kind: String,
    /// Dependency type names.
    pub dependencies: Vec<String>,
    /// `module` (visible to the module and its descendants) or `exported` (also to the parent).
    pub visibility: String,
    /// Declaring plugin, if any.
    pub plugin: Option<String>,
    /// Normalised declaration site; `null` if unknown.
    pub source: Option<String>,
}

/// A plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestPlugin {
    /// Plugin name.
    pub id: String,
    /// Plugin version.
    pub version: String,
    /// Scoped module ID.
    pub module_id: String,
    /// Required capability types.
    pub requires: Vec<String>,
    /// Provided capability types.
    pub provides: Vec<String>,
}

/// A diagnostic code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestError {
    /// Stable code.
    pub code: String,
    /// Registered title.
    pub message: String,
    /// Documentation path; `null` when the code has no dedicated page.
    pub doc: Option<String>,
    /// Default HTTP status.
    pub status: u16,
    /// `startup`, `runtime` or `application` (declared by the app, not by the framework).
    pub phase: String,
}

/// A test found in the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestTest {
    /// `path::function`.
    pub id: String,
    /// File path relative to the project root.
    pub path: String,
    /// The module the test is named after, if its file name matches one; otherwise `null`.
    pub module_id: Option<String>,
}

/// Something the manifest cannot know or that the reader should not over-trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestWarning {
    /// Stable code (`MAN-W…`).
    pub code: String,
    /// Explanation.
    pub message: String,
    /// Related route/module/file, if any.
    pub location: Option<String>,
}

/// Fingerprints of one generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint {
    /// SHA-256 over the project's source files; `null` if no project directory was available.
    pub source: Option<String>,
    /// SHA-256 over the canonical manifest content (every field except `fingerprint`).
    pub descriptor: String,
    /// First 12 hex digits of SHA-256(descriptor, source); changes exactly when either changes.
    pub generated_revision: String,
}

/// The manifest document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// `MAJOR.MINOR`.
    pub schema_version: String,
    /// The framework version that produced it.
    pub framework_version: String,
    /// The project.
    pub project: ProjectInfo,
    /// Modules, root first.
    pub modules: Vec<ManifestModule>,
    /// Routes in registration order.
    pub routes: Vec<ManifestRoute>,
    /// Providers in registration order.
    pub providers: Vec<ManifestProvider>,
    /// Plugins in registration order.
    pub plugins: Vec<ManifestPlugin>,
    /// Diagnostic codes, sorted.
    pub errors: Vec<ManifestError>,
    /// Tests, sorted by ID.
    pub tests: Vec<ManifestTest>,
    /// Completeness warnings.
    pub warnings: Vec<ManifestWarning>,
    /// Component schemas referenced by documented routes, sorted by name.
    pub schemas: BTreeMap<String, Value>,
    /// `null` until sealed.
    pub fingerprint: Option<Fingerprint>,
}

/// Whether a stored manifest still describes the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Freshness {
    /// Matches the current sources, framework and its own fingerprint.
    Fresh,
    /// Does not; each entry says why.
    Stale(Vec<String>),
}

/// A failed [`page`] request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageError {
    /// The section name is not in [`SECTIONS`].
    UnknownSection(String),
    /// The cursor is not one this crate issued.
    BadCursor(String),
    /// The limit is zero.
    BadLimit,
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSection(s) => {
                write!(
                    f,
                    "unknown section `{s}`; expected one of {}",
                    SECTIONS.join(", ")
                )
            }
            Self::BadCursor(c) => write!(f, "`{c}` is not a valid cursor"),
            Self::BadLimit => write!(f, "limit must be at least 1"),
        }
    }
}

impl std::error::Error for PageError {}

/// Lower-case hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn canonicalize(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k, canonicalize(v)))
                    .collect::<Map<String, Value>>(),
            )
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize).collect()),
        other => other,
    }
}

/// Canonical JSON: object keys sorted at every depth, two-space indent, one trailing newline.
pub fn to_canonical_json<T: Serialize>(value: &T) -> String {
    let value = serde_json::to_value(value).unwrap_or(Value::Null);
    let mut text = serde_json::to_string_pretty(&canonicalize(value)).unwrap_or_default();
    text.push('\n');
    text
}

/// Turns a `file:line` registration site into a path that is safe to publish.
///
/// Relative paths pass through (backslashes become `/`, a leading `./` is dropped). Absolute paths,
/// `..` escapes and Windows drives are reduced to `external:<file name>:line` so no private
/// directory (home, CI workspace) is ever recorded. Returns `None` for anything that is not `path:line`.
pub fn normalize_source(raw: &str) -> Option<String> {
    let (path, line) = raw.rsplit_once(':')?;
    if line.is_empty() || !line.bytes().all(|b| b.is_ascii_digit()) || path.is_empty() {
        return None;
    }
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    let bytes = path.as_bytes();
    let drive = bytes.len() > 1 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic();
    let escapes = path.starts_with('/')
        || path.starts_with('~')
        || drive
        || path.split('/').any(|part| part.is_empty() || part == "..");
    if escapes {
        let name = path
            .rsplit('/')
            .find(|part| !part.is_empty() && *part != "..")?;
        return Some(format!("external:{name}:{line}"));
    }
    Some(format!("{path}:{line}"))
}

fn warning(code: &str, message: impl Into<String>, location: Option<String>) -> ManifestWarning {
    ManifestWarning {
        code: code.to_owned(),
        message: message.into(),
        location,
    }
}

/// One manifest route. An undocumented route adds a warning; an error code a route documents that the
/// framework does not know is collected into `extra_errors` (keyed by code, so each appears once).
fn manifest_route(
    r: &RouteInfo,
    warnings: &mut Vec<ManifestWarning>,
    extra_errors: &mut BTreeMap<String, ManifestError>,
) -> ManifestRoute {
    let doc = r.doc.as_ref();
    if doc.is_none() {
        warnings.push(warning(
            "MAN-W003",
            "Route is undocumented: auth, schemas and statuses are unknown.",
            Some(r.id.clone()),
        ));
    }
    if let Some(doc) = doc {
        for e in &doc.errors {
            if !codes::ALL.iter().any(|c| c.id == e.code) {
                extra_errors.entry(e.code.clone()).or_insert(ManifestError {
                    code: e.code.clone(),
                    message: e.title.clone(),
                    doc: None,
                    status: e.status,
                    phase: "application".to_owned(),
                });
            }
        }
    }
    let mut statuses: Vec<u16> = doc
        .map(|d| {
            d.responses
                .iter()
                .map(|x| x.status)
                .chain(d.errors.iter().map(|x| x.status))
                .collect()
        })
        .unwrap_or_default();
    statuses.sort_unstable();
    statuses.dedup();
    ManifestRoute {
        id: r.id.clone(),
        method: r.method.clone(),
        path: r.path.clone(),
        module_id: r.module_id.clone(),
        handler: r.handler.clone(),
        source: normalize_source(&r.source),
        operation_id: doc.map(|d| d.operation_id.clone()),
        auth: doc.map(|d| d.security.clone()),
        input_schema: doc.map(|d| {
            json!({
                "parameters": d.parameters.iter().map(|p| json!({
                    "name": p.name,
                    "in": p.location,
                    "required": p.required,
                    "schema": p.schema,
                })).collect::<Vec<_>>(),
                "body": d.request_body,
            })
        }),
        output_schema: doc.map(|d| {
            Value::Object(
                d.responses
                    .iter()
                    .map(|x| {
                        (
                            x.status.to_string(),
                            x.schema.clone().unwrap_or(Value::Null),
                        )
                    })
                    .collect::<Map<String, Value>>(),
            )
        }),
        statuses,
        hooks: None,
    }
}

/// Every framework error code plus the application codes routes documented, sorted by code.
fn error_catalogue(extra_errors: BTreeMap<String, ManifestError>) -> Vec<ManifestError> {
    let mut errors: Vec<ManifestError> = codes::ALL
        .iter()
        .map(|c| ManifestError {
            code: c.id.to_owned(),
            message: c.title.to_owned(),
            doc: None,
            status: c.status.as_u16(),
            phase: match c.phase {
                codes::ErrorPhase::Startup => "startup",
                codes::ErrorPhase::Runtime => "runtime",
            }
            .to_owned(),
        })
        .collect();
    errors.extend(extra_errors.into_values());
    errors.sort_by(|a, b| a.code.cmp(&b.code));
    errors
}

impl Manifest {
    /// Derives the unsealed manifest from the descriptor. Nothing is initialised or executed.
    pub fn from_descriptor(descriptor: &AppDescriptor) -> Self {
        let modules = descriptor
            .modules
            .iter()
            .map(|m| ManifestModule {
                id: m.id.clone(),
                name: m.name.clone(),
                path: (m.id != "root").then(|| m.id.clone()),
                prefix: m.prefix.clone(),
                parent: m.parent.clone(),
                exports: m.exports.clone(),
            })
            .collect();

        let mut warnings = vec![
            warning(
                "MAN-W001",
                "Hooks are not part of the descriptor, so `hooks` is null for every route.",
                None,
            ),
            warning(
                "MAN-W002",
                "Module source locations are not recorded; use the route and provider `source` fields.",
                None,
            ),
        ];
        let mut extra_errors: BTreeMap<String, ManifestError> = BTreeMap::new();

        let routes = descriptor
            .routes
            .iter()
            .map(|r| manifest_route(r, &mut warnings, &mut extra_errors))
            .collect();

        let providers = descriptor
            .providers
            .iter()
            .map(|p| ManifestProvider {
                id: p.id.clone(),
                type_name: p.type_name.clone(),
                scope: p.module_id.clone(),
                kind: p.kind.clone(),
                dependencies: p.dependencies.clone(),
                visibility: if p.exported { "exported" } else { "module" }.to_owned(),
                plugin: p.plugin.clone(),
                source: normalize_source(&p.source),
            })
            .collect();

        let plugins = descriptor
            .plugins
            .iter()
            .map(|p| ManifestPlugin {
                id: p.id.clone(),
                version: p.version.clone(),
                module_id: p.module_id.clone(),
                requires: p.requires.clone(),
                provides: p.provides.clone(),
            })
            .collect();

        Self {
            schema_version: SCHEMA_VERSION.to_owned(),
            framework_version: FRAMEWORK_VERSION.to_owned(),
            project: ProjectInfo {
                name: String::new(),
            },
            modules,
            routes,
            providers,
            plugins,
            errors: error_catalogue(extra_errors),
            tests: Vec::new(),
            warnings,
            schemas: descriptor.schemas.clone(),
            fingerprint: None,
        }
    }

    /// Adds a warning (kept sorted by code, then location, then message).
    pub fn push_warning(
        &mut self,
        code: &str,
        message: impl Into<String>,
        location: Option<String>,
    ) {
        self.warnings.push(warning(code, message, location));
    }

    /// Computes the fingerprints. `source` is the project source fingerprint, if there is a project directory.
    #[must_use]
    pub fn seal(mut self, source: Option<String>) -> Self {
        self.fingerprint = None;
        self.tests.sort_by(|a, b| a.id.cmp(&b.id));
        self.warnings.sort_by(|a, b| {
            (&a.code, &a.location, &a.message).cmp(&(&b.code, &b.location, &b.message))
        });
        let descriptor = sha256_hex(to_canonical_json(&self).as_bytes());
        let combined = format!("{descriptor}\n{}", source.as_deref().unwrap_or(""));
        let revision = sha256_hex(combined.as_bytes())[..12].to_owned();
        self.fingerprint = Some(Fingerprint {
            source,
            descriptor,
            generated_revision: revision,
        });
        self
    }

    /// Canonical JSON of the whole document.
    pub fn to_json(&self) -> String {
        to_canonical_json(self)
    }

    /// Recomputes the descriptor fingerprint: `Err` if the content was edited after sealing.
    ///
    /// # Errors
    ///
    /// Returns a description of the mismatch if the manifest carries no fingerprint (it was never
    /// sealed) or if its content no longer hashes to the stored descriptor fingerprint.
    pub fn verify(&self) -> Result<(), String> {
        let Some(stored) = &self.fingerprint else {
            return Err("the manifest is not sealed (no fingerprint)".to_owned());
        };
        let mut unsealed = self.clone();
        unsealed.fingerprint = None;
        let actual = sha256_hex(to_canonical_json(&unsealed).as_bytes());
        if actual == stored.descriptor {
            Ok(())
        } else {
            Err("the manifest content does not match its descriptor fingerprint (edited after generation?)".to_owned())
        }
    }

    /// Compares the manifest with the current project sources and this framework version.
    pub fn freshness(&self, current_source: Option<&str>) -> Freshness {
        let mut reasons = Vec::new();
        let major = |v: &str| v.split('.').next().map(str::to_owned);
        if major(&self.schema_version) != major(SCHEMA_VERSION) {
            reasons.push(format!(
                "schema_version {} is not supported (expected {SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if let Err(reason) = self.verify() {
            reasons.push(reason);
        }
        if self.framework_version != FRAMEWORK_VERSION {
            reasons.push(format!(
                "generated by framework {}, current is {FRAMEWORK_VERSION}",
                self.framework_version
            ));
        }
        match (
            self.fingerprint.as_ref().and_then(|f| f.source.as_deref()),
            current_source,
        ) {
            (Some(stored), Some(current)) if stored != current => {
                reasons.push("project sources changed since the manifest was generated".to_owned());
            }
            (None, Some(_)) => reasons.push("the manifest has no source fingerprint".to_owned()),
            _ => {}
        }
        if reasons.is_empty() {
            Freshness::Fresh
        } else {
            Freshness::Stale(reasons)
        }
    }

    fn section(&self, name: &str) -> Option<Vec<Value>> {
        fn list<T: Serialize>(items: &[T]) -> Vec<Value> {
            items
                .iter()
                .map(|i| serde_json::to_value(i).unwrap_or(Value::Null))
                .collect()
        }
        Some(match name {
            "modules" => list(&self.modules),
            "routes" => list(&self.routes),
            "providers" => list(&self.providers),
            "plugins" => list(&self.plugins),
            "errors" => list(&self.errors),
            "tests" => list(&self.tests),
            "warnings" => list(&self.warnings),
            "schemas" => self
                .schemas
                .iter()
                .map(|(name, schema)| json!({"name": name, "schema": schema}))
                .collect(),
            _ => return None,
        })
    }
}

/// One bounded page of a manifest section.
///
/// `limit` defaults to [`DEFAULT_LIMIT`] and is clamped to [`MAX_LIMIT`]; the page also stops once its
/// items exceed [`MAX_PAGE_BYTES`] (always returning at least one item). `cursor` is the
/// `next_cursor` of the previous page.
///
/// # Errors
///
/// Returns [`PageError::UnknownSection`] for a section that is not in [`SECTIONS`], [`PageError::BadLimit`]
/// for a limit of zero and [`PageError::BadCursor`] for a cursor that is malformed or past the end.
pub fn page(
    manifest: &Manifest,
    section: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<Value, PageError> {
    page_within(manifest, section, limit, cursor, MAX_PAGE_BYTES)
}

/// [`page`] with a caller-chosen byte bound (used by the MCP server, whose responses are smaller).
///
/// # Errors
///
/// As [`page`]: an unknown section, a zero limit or an invalid cursor.
pub fn page_within(
    manifest: &Manifest,
    section: &str,
    limit: Option<usize>,
    cursor: Option<&str>,
    max_bytes: usize,
) -> Result<Value, PageError> {
    let items = manifest
        .section(section)
        .ok_or_else(|| PageError::UnknownSection(section.to_owned()))?;
    page_values(section, items, limit, cursor, max_bytes)
}

/// Pages an arbitrary list with the same cursor, limit and byte rules as [`page`].
///
/// # Errors
///
/// [`PageError::BadLimit`] for a limit of zero and [`PageError::BadCursor`] for a cursor that is
/// malformed or past the end of `items`.
pub fn page_values(
    section: &str,
    items: Vec<Value>,
    limit: Option<usize>,
    cursor: Option<&str>,
    max_bytes: usize,
) -> Result<Value, PageError> {
    let limit = match limit {
        None => DEFAULT_LIMIT,
        Some(0) => return Err(PageError::BadLimit),
        Some(n) => n.min(MAX_LIMIT),
    };
    let offset = match cursor {
        None => 0,
        Some(c) => c
            .strip_prefix('o')
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| *n <= items.len())
            .ok_or_else(|| PageError::BadCursor(c.chars().take(32).collect()))?,
    };
    let total = items.len();
    let mut taken = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    for item in items.into_iter().skip(offset).take(limit) {
        let size = serde_json::to_string(&item).map_or(0, |s| s.len());
        if !taken.is_empty() && bytes + size > max_bytes {
            truncated = true;
            break;
        }
        bytes += size;
        taken.push(item);
    }
    let end = offset + taken.len();
    Ok(json!({
        "section": section,
        "total": total,
        "offset": offset,
        "limit": limit,
        "returned": taken.len(),
        "truncated": truncated,
        "items": taken,
        "next_cursor": (end < total).then(|| format!("o{end}")),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_never_carry_private_directories() {
        let cases = [
            ("src/lib.rs:12", Some("src/lib.rs:12")),
            ("./src/lib.rs:3", Some("src/lib.rs:3")),
            ("src\\modules\\users.rs:7", Some("src/modules/users.rs:7")),
            (
                "/Users/alice/work/app/src/lib.rs:9",
                Some("external:lib.rs:9"),
            ),
            ("../../elsewhere/x.rs:4", Some("external:x.rs:4")),
            (
                "C:\\Users\\bob\\app\\src\\main.rs:1",
                Some("external:main.rs:1"),
            ),
            ("~/secret/dir/a.rs:2", Some("external:a.rs:2")),
            ("a//b.rs:5", Some("external:b.rs:5")),
            ("no-line", None),
            ("src/lib.rs:x", None),
            (":5", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(normalize_source(raw).as_deref(), expected, "{raw}");
        }
    }

    #[test]
    fn canonical_json_sorts_keys_at_every_depth() {
        let text = to_canonical_json(&json!({"b": {"z": 1, "a": [{"y": 1, "x": 2}]}, "a": null}));
        assert_eq!(
            text,
            "{\n  \"a\": null,\n  \"b\": {\n    \"a\": [\n      {\n        \"x\": 2,\n        \"y\": 1\n      }\n    ],\n    \"z\": 1\n  }\n}\n"
        );
    }

    #[test]
    fn sha256_matches_the_published_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn paging_rejects_bad_input_and_walks_to_the_end() {
        let mut m = Manifest::from_descriptor(&AppDescriptor::default());
        for i in 0..5 {
            m.tests.push(ManifestTest {
                id: format!("t{i}"),
                path: "tests/x.rs".into(),
                module_id: None,
            });
        }
        assert_eq!(
            page(&m, "nope", None, None),
            Err(PageError::UnknownSection("nope".into()))
        );
        assert_eq!(page(&m, "tests", Some(0), None), Err(PageError::BadLimit));
        assert!(matches!(
            page(&m, "tests", None, Some("x1")),
            Err(PageError::BadCursor(_))
        ));
        assert!(matches!(
            page(&m, "tests", None, Some("o99")),
            Err(PageError::BadCursor(_))
        ));
        let first = page(&m, "tests", Some(2), None).unwrap_or_default();
        assert_eq!(first["returned"], 2);
        assert_eq!(first["next_cursor"], "o2");
        let last = page(&m, "tests", Some(2), Some("o4")).unwrap_or_default();
        assert_eq!(last["returned"], 1);
        assert_eq!(last["next_cursor"], Value::Null);
        let clamped = page(&m, "tests", Some(10_000), None).unwrap_or_default();
        assert_eq!(clamped["limit"], MAX_LIMIT);
    }

    #[test]
    fn sealing_is_deterministic_and_detects_edits() {
        let m = Manifest::from_descriptor(&AppDescriptor::default());
        let (a, b) = (m.clone().seal(Some("s".into())), m.seal(Some("s".into())));
        assert_eq!(a.to_json(), b.to_json());
        assert!(a.verify().is_ok());
        let mut edited = a.clone();
        edited.project.name = "tampered".into();
        assert!(edited.verify().is_err());
        assert_eq!(a.freshness(Some("s")), Freshness::Fresh);
        assert!(matches!(a.freshness(Some("other")), Freshness::Stale(_)));
    }
}
