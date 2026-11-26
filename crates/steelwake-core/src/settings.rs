//! Typed configuration: defaults < files < environment < explicit overrides.
//!
//! * Sources are merged into one tree, remembering *where each leaf came from* (never its value).
//! * Environment variables map `PREFIX_A__B_C` to `a.b_c`; the target type decides how the text is
//!   parsed (numbers, booleans, `A,B` lists), so a `String` field always gets the text as written.
//! * Strict mode (the default) turns unknown keys into diagnostics.
//! * Everything is loaded from values handed to the builder. `process_env()` takes a snapshot; the
//!   loader never reads or mutates the process environment on its own, so tests stay isolated.
//! * Diagnostics are stable, sorted and carry a source location only where one really exists:
//!   file line numbers come from the TOML parser's spans, never from guessing.
//! * Diagnostics never contain configuration *values*: parse failures say what was expected, and
//!   serde's echo of the offending text is stripped.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Deref;
use std::path::Path;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::codes;
use crate::error::{AppError, FieldIssue};
use crate::node::{DeError, Node};

/// Where a configuration value came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConfigSource {
    /// A [`ConfigBuilder::defaults`] layer.
    Default,
    /// A configuration file; `line` is present only when the parser reported a position.
    File {
        /// The name the file was registered under.
        name: String,
        /// 1-based line of the key, if known.
        line: Option<u32>,
    },
    /// An environment variable (or a `.env` entry when `dotenv` is true).
    Env {
        /// The variable name.
        var: String,
        /// Whether the value came from a `.env` file rather than the real environment.
        dotenv: bool,
    },
    /// An explicit [`ConfigBuilder::set`] override.
    Override,
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::File {
                name,
                line: Some(line),
            } => write!(f, "file {name}:{line}"),
            Self::File { name, line: None } => write!(f, "file {name}"),
            Self::Env { var, dotenv: false } => write!(f, "env {var}"),
            Self::Env { var, dotenv: true } => write!(f, ".env {var}"),
            Self::Override => f.write_str("override"),
        }
    }
}

/// One configuration problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigDiagnostic {
    /// Stable code (`SWK-E020`..`SWK-E024`).
    pub code: &'static str,
    /// Dotted key path (empty for the root or a whole file).
    pub key: String,
    /// Safe description; never contains configuration values.
    pub message: String,
    /// Where the offending value came from, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<ConfigSource>,
    /// How to fix it, when there is a concrete suggestion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl fmt::Display for ConfigDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)?;
        if !self.key.is_empty() {
            write!(f, " {}", self.key)?;
        }
        write!(f, ": {}", self.message)?;
        if let Some(source) = &self.source {
            write!(f, " (from {source})")?;
        }
        if let Some(hint) = &self.hint {
            write!(f, " — {hint}")?;
        }
        Ok(())
    }
}

/// All problems found while loading, sorted by key, then code, then message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigErrors {
    diagnostics: Vec<ConfigDiagnostic>,
}

impl ConfigErrors {
    fn new(mut diagnostics: Vec<ConfigDiagnostic>) -> Self {
        diagnostics.sort_by(|a, b| (&a.key, a.code, &a.message).cmp(&(&b.key, b.code, &b.message)));
        diagnostics.dedup();
        Self { diagnostics }
    }

    /// The diagnostics in stable order.
    pub fn diagnostics(&self) -> &[ConfigDiagnostic] {
        &self.diagnostics
    }

    /// The same diagnostics as deterministic JSON: `{"errors": [...]}`.
    pub fn to_json(&self) -> Value {
        serde_json::json!({ "errors": self.diagnostics })
    }

    /// One `SWK-E004` startup error whose issues are the diagnostics.
    pub fn into_app_error(self) -> AppError {
        let mut error = AppError::from_code(
            &codes::INVALID_CONFIG,
            format!(
                "The configuration has {} problem(s).",
                self.diagnostics.len()
            ),
        );
        for d in &self.diagnostics {
            let path = if d.key.is_empty() {
                "(root)"
            } else {
                d.key.as_str()
            };
            error = error.with_issue(FieldIssue::new(path, d.code, d.message.clone()));
        }
        error
    }
}

impl fmt::Display for ConfigErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, d) in self.diagnostics.iter().enumerate() {
            if i > 0 {
                f.write_str("\n")?;
            }
            write!(f, "{d}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigErrors {}

impl From<ConfigErrors> for AppError {
    fn from(errors: ConfigErrors) -> Self {
        errors.into_app_error()
    }
}

/// A loaded configuration plus the origin of each leaf value.
pub struct Loaded<T> {
    value: T,
    provenance: BTreeMap<String, ConfigSource>,
}

impl<T> Loaded<T> {
    /// Unwraps the configuration value.
    pub fn into_inner(self) -> T {
        self.value
    }

    /// Where `key` (a dotted leaf path such as `server.max_body_bytes`) was set, if any layer set it.
    pub fn source_of(&self, key: &str) -> Option<&ConfigSource> {
        self.provenance.get(key)
    }

    /// Origin of every leaf any layer set, sorted by key. Never contains values.
    pub fn sources(&self) -> &BTreeMap<String, ConfigSource> {
        &self.provenance
    }
}

impl<T> Deref for Loaded<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for Loaded<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loaded")
            .field("value", &self.value)
            .field("keys_set", &self.provenance.len())
            .finish()
    }
}

enum Layer {
    Defaults(Value),
    File { name: String, text: String },
}

/// Collects configuration sources and loads them into a typed value.
///
/// ```
/// use steelwake_core::ConfigBuilder;
/// #[derive(serde::Deserialize)]
/// struct App { port: u16 }
/// let loaded = ConfigBuilder::new()
///     .file_str("steelwake.toml", "port = 8080")
///     .env_prefix("STEELWAKE")
///     .env_vars([("STEELWAKE_PORT".to_owned(), "9090".to_owned())])
///     .load::<App>()
///     .unwrap();
/// assert_eq!(loaded.port, 9090); // environment beats the file
/// ```
pub struct ConfigBuilder {
    layers: Vec<Layer>,
    env_prefix: Option<String>,
    env: BTreeMap<String, String>,
    dotenv: BTreeMap<String, String>,
    overrides: Vec<(String, Value)>,
    strict: bool,
    problems: Vec<ConfigDiagnostic>,
}

impl Default for ConfigBuilder {
    fn default() -> Self {
        Self::new()
    }
}

fn problem(
    code: &codes::ErrorCode,
    key: impl Into<String>,
    message: impl Into<String>,
) -> ConfigDiagnostic {
    ConfigDiagnostic {
        code: code.id,
        key: key.into(),
        message: message.into(),
        source: None,
        hint: None,
    }
}

impl ConfigBuilder {
    /// An empty builder: strict mode, no sources.
    pub fn new() -> Self {
        Self {
            layers: Vec::new(),
            env_prefix: None,
            env: BTreeMap::new(),
            dotenv: BTreeMap::new(),
            overrides: Vec::new(),
            strict: true,
            problems: Vec::new(),
        }
    }

    /// A lowest-priority layer of default values (a JSON object). Do not build it by serialising a
    /// type that contains [`crate::Secret`] fields: those serialise as `[REDACTED]`.
    #[must_use]
    pub fn defaults(mut self, defaults: Value) -> Self {
        self.layers.push(Layer::Defaults(defaults));
        self
    }

    /// A TOML file that must exist and parse. Later files win over earlier ones.
    #[must_use]
    pub fn file(self, path: impl AsRef<Path>) -> Self {
        self.file_inner(path.as_ref(), true)
    }

    /// Like [`ConfigBuilder::file`], but a missing file is not an error (other read errors still are).
    #[must_use]
    pub fn optional_file(self, path: impl AsRef<Path>) -> Self {
        self.file_inner(path.as_ref(), false)
    }

    fn file_inner(mut self, path: &Path, required: bool) -> Self {
        let name = path.display().to_string();
        match std::fs::read_to_string(path) {
            Ok(text) => self.layers.push(Layer::File { name, text }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !required => {}
            Err(e) => self.problems.push(problem(
                &codes::CONFIG_SOURCE,
                "",
                format!("cannot read file `{name}`: {}", e.kind()),
            )),
        }
        self
    }

    /// A TOML document supplied as text, labelled `name` in diagnostics.
    #[must_use]
    pub fn file_str(mut self, name: &str, text: &str) -> Self {
        self.layers.push(Layer::File {
            name: name.to_owned(),
            text: text.to_owned(),
        });
        self
    }

    /// Reads variables named `PREFIX_...` (see the module docs for the key mapping).
    #[must_use]
    pub fn env_prefix(mut self, prefix: &str) -> Self {
        self.env_prefix = Some(prefix.to_owned());
        self
    }

    /// Supplies environment variables explicitly (used instead of, or on top of, `process_env`).
    #[must_use]
    pub fn env_vars(mut self, vars: impl IntoIterator<Item = (String, String)>) -> Self {
        self.env.extend(vars);
        self
    }

    /// Snapshots the real process environment (non-UTF-8 entries are skipped). Reads only.
    #[must_use]
    pub fn process_env(mut self) -> Self {
        self.env.extend(std::env::vars());
        self
    }

    /// Opt-in, development-only `.env` text; real environment variables win over it.
    #[must_use]
    pub fn dotenv_str(mut self, text: &str) -> Self {
        for (n, entry) in parse_dotenv(text) {
            match entry {
                Ok((key, value)) => {
                    self.dotenv.insert(key, value);
                }
                Err(msg) => self.problems.push(problem(
                    &codes::CONFIG_BAD_NAME,
                    "",
                    format!(".env line {n}: {msg}"),
                )),
            }
        }
        self
    }

    /// Opt-in `.env` file; a missing file is ignored, an unreadable one is an error.
    #[must_use]
    pub fn dotenv_file(mut self, path: impl AsRef<Path>) -> Self {
        match std::fs::read_to_string(path.as_ref()) {
            Ok(text) => self.dotenv_str(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self,
            Err(e) => {
                self.problems.push(problem(
                    &codes::CONFIG_SOURCE,
                    "",
                    format!("cannot read `.env` file: {}", e.kind()),
                ));
                self
            }
        }
    }

    /// Highest-priority explicit override of a dotted key, e.g. `set("server.max_in_flight", 64)`.
    #[must_use]
    pub fn set(mut self, key: &str, value: impl Serialize) -> Self {
        match serde_json::to_value(value) {
            Ok(v) => self.overrides.push((key.to_owned(), v)),
            Err(_) => self.problems.push(problem(
                &codes::CONFIG_INVALID_VALUE,
                key,
                "override value is not serialisable",
            )),
        }
        self
    }

    /// Strict mode (default `true`): unknown keys are diagnostics. When `false` they are ignored.
    #[must_use]
    pub fn strict(mut self, strict: bool) -> Self {
        self.strict = strict;
        self
    }

    /// Merges every source and deserialises the result into `T`.
    ///
    /// Reports *all* unknown keys and source problems, plus the first value problem (serde stops at
    /// the first type error).
    ///
    /// # Errors
    ///
    /// Returns every problem found as [`ConfigErrors`]: unreadable or missing required files, malformed
    /// environment variables, unknown keys in strict mode, and the first value that does not fit `T`
    /// (missing field, wrong type).
    pub fn load<T: DeserializeOwned>(self) -> Result<Loaded<T>, ConfigErrors> {
        let Self {
            layers,
            env_prefix,
            env,
            dotenv,
            overrides,
            strict,
            mut problems,
        } = self;
        let mut root = Node::empty_map();
        let mut provenance = BTreeMap::new();

        for layer in layers {
            match layer {
                Layer::Defaults(value) => {
                    let ctx = LayerCtx {
                        locations: BTreeMap::new(),
                        fallback: ConfigSource::Default,
                    };
                    merge_layer(&mut root, Node::from_json(value), &ctx, &mut provenance);
                }
                Layer::File { name, text } => {
                    if let Some((node, ctx)) = parse_file(&name, &text, &mut problems) {
                        merge_layer(&mut root, node, &ctx, &mut provenance);
                    }
                }
            }
        }
        if let Some(prefix) = &env_prefix {
            if let Some((node, ctx)) = env_layer(prefix, &dotenv, &env, &mut problems) {
                merge_layer(&mut root, node, &ctx, &mut provenance);
            }
        }
        for (key, value) in overrides {
            match path_node(&key, Node::from_json(value)) {
                Some(node) => {
                    let ctx = LayerCtx {
                        locations: BTreeMap::new(),
                        fallback: ConfigSource::Override,
                    };
                    merge_layer(&mut root, node, &ctx, &mut provenance);
                }
                None => problems.push(problem(
                    &codes::CONFIG_BAD_NAME,
                    key,
                    "override key must be dotted non-empty segments",
                )),
            }
        }
        if !problems.is_empty() {
            return Err(ConfigErrors::new(problems));
        }

        let mut track = serde_path_to_error::Track::new();
        let mut unknown = Vec::new();
        let result: Result<T, DeError> = {
            let de = serde_path_to_error::Deserializer::new(root, &mut track);
            serde_ignored::deserialize(de, |path| unknown.push(path.to_string()))
        };

        let mut diagnostics = Vec::new();
        if strict {
            for key in unknown {
                diagnostics.push(ConfigDiagnostic {
                    source: lookup_source(&provenance, &key),
                    ..problem(
                        &codes::CONFIG_UNKNOWN_KEY,
                        key.clone(),
                        format!("unknown configuration key `{key}`"),
                    )
                });
            }
        }
        match result {
            Ok(value) if diagnostics.is_empty() => Ok(Loaded { value, provenance }),
            Ok(_) => Err(ConfigErrors::new(diagnostics)),
            Err(error) => {
                diagnostics.push(value_diagnostic(
                    &error.0,
                    &track.path().to_string(),
                    &provenance,
                    env_prefix.as_deref(),
                ));
                Err(ConfigErrors::new(diagnostics))
            }
        }
    }
}

struct LayerCtx {
    locations: BTreeMap<String, ConfigSource>,
    fallback: ConfigSource,
}

impl LayerCtx {
    fn source_for(&self, path: &str) -> ConfigSource {
        self.locations
            .get(path)
            .cloned()
            .unwrap_or_else(|| self.fallback.clone())
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn merge_layer(
    root: &mut Node,
    layer: Node,
    ctx: &LayerCtx,
    provenance: &mut BTreeMap<String, ConfigSource>,
) {
    merge(root, layer, "", ctx, provenance);
}

fn merge(
    dst: &mut Node,
    src: Node,
    path: &str,
    ctx: &LayerCtx,
    provenance: &mut BTreeMap<String, ConfigSource>,
) {
    match (&mut *dst, src) {
        (Node::Map(d), Node::Map(s)) => {
            for (key, value) in s {
                let child = join(path, &key);
                match d.get_mut(&key) {
                    Some(slot) => merge(slot, value, &child, ctx, provenance),
                    None => {
                        record(&child, &value, ctx, provenance);
                        d.insert(key, value);
                    }
                }
            }
        }
        (_, src) => {
            let prefix = format!("{path}.");
            provenance.retain(|k, _| k != path && !k.starts_with(&prefix));
            record(path, &src, ctx, provenance);
            *dst = src;
        }
    }
}

fn record(
    path: &str,
    node: &Node,
    ctx: &LayerCtx,
    provenance: &mut BTreeMap<String, ConfigSource>,
) {
    match node {
        Node::Map(map) => {
            for (key, value) in map {
                record(&join(path, key), value, ctx, provenance);
            }
        }
        _ if path.is_empty() => {}
        _ => {
            provenance.insert(path.to_owned(), ctx.source_for(path));
        }
    }
}

/// Builds `a.b.c = leaf` as a nested map; `None` for an empty key or empty segment.
fn path_node(key: &str, leaf: Node) -> Option<Node> {
    let segments: Vec<&str> = key.split('.').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return None;
    }
    Some(segments.iter().rev().fold(leaf, |inner, seg| {
        Node::Map(BTreeMap::from([((*seg).to_owned(), inner)]))
    }))
}

fn line_of(text: &str, offset: usize) -> u32 {
    let end = offset.min(text.len());
    let newlines = text.as_bytes()[..end]
        .iter()
        .filter(|b| **b == b'\n')
        .count();
    u32::try_from(newlines + 1).unwrap_or(u32::MAX)
}

fn parse_file(
    name: &str,
    text: &str,
    problems: &mut Vec<ConfigDiagnostic>,
) -> Option<(Node, LayerCtx)> {
    let value: Value = match toml::from_str(text) {
        Ok(v) => v,
        Err(error) => {
            let location = error.span().map(|span| line_of(text, span.start));
            let message = match location {
                Some(line) => format!(
                    "`{name}` is not valid TOML (line {line}): {}",
                    error.message()
                ),
                None => format!("`{name}` is not valid TOML: {}", error.message()),
            };
            problems.push(ConfigDiagnostic {
                source: Some(ConfigSource::File {
                    name: name.to_owned(),
                    line: location,
                }),
                ..problem(&codes::CONFIG_SOURCE, "", message)
            });
            return None;
        }
    };
    let mut locations = BTreeMap::new();
    if let Ok(document) = toml::de::DeTable::parse(text) {
        collect_lines(document.get_ref(), text, name, "", &mut locations);
    }
    Some((
        Node::from_json(value),
        LayerCtx {
            locations,
            fallback: ConfigSource::File {
                name: name.to_owned(),
                line: None,
            },
        },
    ))
}

fn collect_lines(
    table: &toml::de::DeTable<'_>,
    text: &str,
    name: &str,
    path: &str,
    out: &mut BTreeMap<String, ConfigSource>,
) {
    for (key, value) in table {
        let child = join(path, key.get_ref());
        match value.get_ref() {
            toml::de::DeValue::Table(inner) => collect_lines(inner, text, name, &child, out),
            _ => {
                let line = line_of(text, key.span().start);
                out.insert(
                    child,
                    ConfigSource::File {
                        name: name.to_owned(),
                        line: Some(line),
                    },
                );
            }
        }
    }
}

fn env_layer(
    prefix: &str,
    dotenv: &BTreeMap<String, String>,
    env: &BTreeMap<String, String>,
    problems: &mut Vec<ConfigDiagnostic>,
) -> Option<(Node, LayerCtx)> {
    let marker = format!("{prefix}_");
    let mut vars: BTreeMap<&String, (&String, bool)> = BTreeMap::new();
    for (k, v) in dotenv {
        vars.insert(k, (v, true));
    }
    for (k, v) in env {
        vars.insert(k, (v, false)); // the real environment wins over `.env`
    }

    let mut root = Node::empty_map();
    let mut locations = BTreeMap::new();
    let mut leaves: Vec<(String, String)> = Vec::new(); // (dotted path, var)
    for (var, (value, is_dotenv)) in vars {
        let Some(rest) = var.strip_prefix(&marker) else {
            continue;
        };
        let segments: Vec<String> = rest.split("__").map(str::to_ascii_lowercase).collect();
        let valid = segments
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
        if !valid {
            problems.push(problem(
                &codes::CONFIG_BAD_NAME,
                "",
                format!("environment variable `{var}` has an empty or invalid key segment"),
            ));
            continue;
        }
        let path = segments.join(".");
        if let Some((other_path, other_var)) = leaves
            .iter()
            .find(|(p, _)| p.starts_with(&format!("{path}.")) || path.starts_with(&format!("{p}.")))
        {
            problems.push(problem(
                &codes::CONFIG_BAD_NAME,
                path.clone(),
                format!("environment variable `{var}` conflicts with `{other_var}` (`{other_path}` is both a value and a table)"),
            ));
            continue;
        }
        if let Some(node) = path_node(
            &path,
            Node::Str {
                text: value.clone(),
                env: true,
            },
        ) {
            let mut layer = LayerCtx {
                locations: BTreeMap::new(),
                fallback: ConfigSource::Override,
            };
            layer.locations.insert(
                path.clone(),
                ConfigSource::Env {
                    var: var.clone(),
                    dotenv: is_dotenv,
                },
            );
            locations.insert(
                path.clone(),
                ConfigSource::Env {
                    var: var.clone(),
                    dotenv: is_dotenv,
                },
            );
            let mut scratch = BTreeMap::new();
            merge(&mut root, node, "", &layer, &mut scratch);
            leaves.push((path, var.clone()));
        }
    }
    Some((
        root,
        LayerCtx {
            locations,
            fallback: ConfigSource::Override,
        },
    ))
}

/// Parses `.env` text into `(line, Ok((key, value)) | Err(message))`. Error messages never echo values.
/// One `.env` line: its number and either `(key, value)` or a value-free error message.
type DotenvLine = (usize, Result<(String, String), String>);

fn parse_dotenv(text: &str) -> Vec<DotenvLine> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let n = index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, value)) = line.split_once('=') else {
            out.push((n, Err("expected KEY=VALUE".to_owned())));
            continue;
        };
        let key = key.trim();
        let key_ok = !key.is_empty()
            && !key.as_bytes()[0].is_ascii_digit()
            && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !key_ok {
            out.push((n, Err("invalid variable name".to_owned())));
            continue;
        }
        let value = value.trim();
        let value = match value.chars().next() {
            Some(q @ ('"' | '\'')) => match value[1..].find(q) {
                Some(end) => value[1..=end].to_owned(),
                None => {
                    out.push((n, Err("unterminated quote".to_owned())));
                    continue;
                }
            },
            _ => value.split(" #").next().unwrap_or("").trim_end().to_owned(),
        };
        out.push((n, Ok((key.to_owned(), value))));
    }
    out
}

/// Exact source, else the nearest ancestor's, else any descendant's (for a container key).
fn lookup_source(provenance: &BTreeMap<String, ConfigSource>, key: &str) -> Option<ConfigSource> {
    // Sources are tracked per leaf key; an array element (`ids[1]`) belongs to its array's key.
    let key = key.split('[').next().unwrap_or(key);
    if key.is_empty() || key == "." {
        return None;
    }
    if let Some(source) = provenance.get(key) {
        return Some(source.clone());
    }
    let mut ancestor = key;
    while let Some((parent, _)) = ancestor.rsplit_once('.') {
        if let Some(source) = provenance.get(parent) {
            return Some(source.clone());
        }
        ancestor = parent;
    }
    let prefix = format!("{key}.");
    provenance
        .iter()
        .find(|(k, _)| k.starts_with(&prefix))
        .map(|(_, source)| source.clone())
}

fn value_diagnostic(
    message: &str,
    path: &str,
    provenance: &BTreeMap<String, ConfigSource>,
    env_prefix: Option<&str>,
) -> ConfigDiagnostic {
    let path = if path == "." { "" } else { path };
    if let Some(field) = message
        .strip_prefix("missing field `")
        .and_then(|rest| rest.split('`').next())
    {
        let key = join(path, field);
        let env_part = env_prefix.map_or(String::new(), |prefix| {
            format!(
                " or the environment variable `{prefix}_{}`",
                key.replace('.', "__").to_ascii_uppercase()
            )
        });
        return ConfigDiagnostic {
            hint: Some(format!("set `{key}` in a configuration file{env_part}")),
            source: lookup_source(provenance, &key),
            ..problem(
                &codes::CONFIG_MISSING,
                key.clone(),
                format!("required configuration key `{key}` is missing"),
            )
        };
    }
    ConfigDiagnostic {
        source: lookup_source(provenance, path),
        ..problem(&codes::CONFIG_INVALID_VALUE, path, sanitize(message))
    }
}

/// Removes the offending *value* from serde messages such as `invalid type: string "hunter2", expected u16`.
fn sanitize(message: &str) -> String {
    let mut out = message.to_owned();
    for marker in ["string \"", "byte array b\""] {
        if let Some(start) = out.find(marker) {
            let value_start = start + marker.len();
            let end = out[value_start..]
                .rfind("\", expected")
                .map_or(out.len(), |i| value_start + i + 1);
            let label = marker.trim_end_matches('"').trim_end();
            out.replace_range(start..end, label);
        }
    }
    // `unknown variant `x`` echoes a value; keep the list of valid names, drop the value.
    if let Some(start) = out.find("unknown variant `") {
        let value_start = start + "unknown variant `".len();
        if let Some(rel_end) = out[value_start..].find("`, expected") {
            out.replace_range(start..value_start + rel_end + 1, "unknown variant");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{parse_dotenv, sanitize};

    #[test]
    fn sanitize_strips_string_values_even_with_quotes_inside() {
        assert_eq!(
            sanitize("invalid type: string \"hun\"ter2\", expected u16"),
            "invalid type: string, expected u16"
        );
        assert_eq!(
            sanitize("invalid type: string \"x\""),
            "invalid type: string"
        );
        assert_eq!(
            sanitize("unknown variant `secret`, expected `a` or `b`"),
            "unknown variant, expected `a` or `b`"
        );
        assert_eq!(sanitize("missing something"), "missing something");
    }

    #[test]
    fn dotenv_parsing_handles_comments_quotes_export_and_reports_bad_lines_without_values() {
        let parsed = parse_dotenv(
            "# c\n\nA=1\nexport B = two # note\nC=\"x # y\"\nD='q'\nbad line\n1X=1\nE=\"open\n",
        );
        let ok: Vec<_> = parsed
            .iter()
            .filter_map(|(_, r)| r.as_ref().ok())
            .cloned()
            .collect();
        assert_eq!(
            ok,
            [
                ("A".into(), "1".into()),
                ("B".into(), "two".into()),
                ("C".into(), "x # y".into()),
                ("D".into(), "q".into())
            ]
        );
        let bad: Vec<_> = parsed
            .iter()
            .filter(|(_, r)| r.is_err())
            .map(|(n, _)| *n)
            .collect();
        assert_eq!(bad, [7, 8, 9]);
    }
}
