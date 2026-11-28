//! The MCP tools: definitions, permission gates and handlers.
//!
//! Read-only tools only read `.steelwake/manifest.json` and file metadata; they never run project code.
//! `generate_module` (write) and `run_tests`/`validate_project` (exec) exist only when the server was
//! started with `--allow-write` / `--allow-exec`. No tool takes a command line, a program name or a path
//! from the caller: the only strings that reach `cargo` are a validated test filter and fixed arguments.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};
use steelwake::manifest::{Freshness, Manifest, page_values};
use tokio::sync::Semaphore;
use tokio::time::timeout;

use super::docs;
use super::sandbox::{self, Redactor};
use crate::agent;
use crate::make;
use crate::output::CliError;

/// Upper bound on one tool result (serialised). Larger results are refused, not truncated mid-structure.
pub(crate) const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Byte bound handed to the pager so a full page stays well below [`MAX_OUTPUT_BYTES`].
const PAGE_BYTES: usize = 40 * 1024;
/// Tail kept per output stream of a command.
const EXEC_STREAM_CAP: usize = 12 * 1024;
const LIST_CAP: usize = 100;
/// Read tools (and `generate_module`) that may occupy the blocking pool at once.
pub(crate) const READ_SLOTS: usize = 4;

/// Everything a tool needs, shared by all requests.
pub(crate) struct Ctx {
    pub(crate) root: PathBuf,
    pub(crate) project_name: String,
    pub(crate) allow_write: bool,
    pub(crate) allow_exec: bool,
    pub(crate) exec_timeout: Duration,
    pub(crate) redactor: Redactor,
    pub(crate) exec_lock: Semaphore,
    /// Serialises the tools that change files, so two `generate_module` calls cannot interleave their read-modify-write.
    pub(crate) write_lock: Mutex<()>,
    /// Bounds the blocking threads read tools can hold. A permit travels into the blocking closure and is released only
    /// when that work really ends, so calls that timed out cannot pile up threads.
    pub(crate) read_slots: Arc<Semaphore>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gate {
    Always,
    Write,
    Exec,
}

pub(crate) struct ToolDef {
    pub(crate) name: &'static str,
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
    pub(crate) schema: Value,
    pub(crate) gate: Gate,
}

impl ToolDef {
    pub(crate) fn enabled(&self, ctx: &Ctx) -> bool {
        match self.gate {
            Gate::Always => true,
            Gate::Write => ctx.allow_write,
            Gate::Exec => ctx.allow_exec,
        }
    }

    pub(crate) fn listing(&self) -> Value {
        let read_only = self.gate == Gate::Always;
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": self.schema,
            "annotations": {
                "readOnlyHint": read_only,
                "destructiveHint": false,
                "idempotentHint": read_only,
                "openWorldHint": false,
            },
        })
    }
}

/// The result of one tool call. `is_error` marks a *tool execution error* (the model may correct and retry).
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) value: Value,
    pub(crate) is_error: bool,
}

impl Outcome {
    pub(crate) fn ok(value: Value) -> Self {
        Self {
            value,
            is_error: false,
        }
    }

    pub(crate) fn err(code: &str, message: impl Into<String>) -> Self {
        Self {
            value: json!({"error": {"code": code, "message": message.into()}}),
            is_error: true,
        }
    }

    /// The text block: the JSON itself, or a one-line summary for errors.
    pub(crate) fn text(&self) -> String {
        if self.is_error {
            let code = self.value["error"]["code"].as_str().unwrap_or("error");
            let message = self.value["error"]["message"].as_str().unwrap_or("");
            format!("error[{code}]: {message}")
        } else {
            self.value.to_string()
        }
    }
}

type Handled = Result<Value, Outcome>;

fn cli_err(error: CliError) -> Outcome {
    Outcome::err(error.code, error.message)
}

fn limit_cursor(args: &Value) -> (Option<usize>, Option<String>) {
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let cursor = args
        .get("cursor")
        .and_then(Value::as_str)
        .map(str::to_owned);
    (limit, cursor)
}

fn paged(section: &str, items: Vec<Value>, args: &Value) -> Handled {
    let (limit, cursor) = limit_cursor(args);
    page_values(section, items, limit, cursor.as_deref(), PAGE_BYTES)
        .map_err(|e| Outcome::err("SWKM-002", e.to_string()))
}

fn manifest(ctx: &Ctx) -> Result<Manifest, Outcome> {
    agent::read_stored(&ctx.root).map_err(cli_err)
}

fn to_values<T: serde::Serialize>(items: &[T]) -> Vec<Value> {
    items
        .iter()
        .map(|i| serde_json::to_value(i).unwrap_or(Value::Null))
        .collect()
}

fn paging_properties() -> Value {
    json!({
        "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Items per page (default 50)."},
        "cursor": {"type": "string", "pattern": "^o[0-9]{1,9}$", "description": "The next_cursor of the previous page."},
    })
}

fn schema_with(extra: Value, required: &[&str], paging: bool) -> Value {
    let mut properties = Map::new();
    if let Value::Object(extra) = extra {
        properties.extend(extra);
    }
    if paging && let Value::Object(p) = paging_properties() {
        properties.extend(p);
    }
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false,
    });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

/// All tools, sorted by name (deterministic `tools/list`).
pub(crate) fn registry() -> Vec<ToolDef> {
    let mut tools = read_tools();
    tools.extend(action_tools());
    tools.sort_by(|a, b| a.name.cmp(b.name));
    tools
}

/// The tools that only read the stored manifest and bundled documentation.
fn read_tools() -> Vec<ToolDef> {
    let id = json!({"type": "string", "minLength": 1, "maxLength": 128});
    vec![
        ToolDef {
            name: "get_project_context",
            title: "Project context",
            description: "Start here. Project name, framework version, manifest freshness, counts per section, conventions and which tools are enabled. Reads .steelwake/manifest.json only.",
            schema: schema_with(json!({}), &[], false),
            gate: Gate::Always,
        },
        ToolDef {
            name: "list_modules",
            title: "List modules",
            description: "Modules with prefix, parent and exported types (paginated).",
            schema: schema_with(json!({}), &[], true),
            gate: Gate::Always,
        },
        ToolDef {
            name: "inspect_module",
            title: "Inspect a module",
            description: "One module with its routes, providers, plugins, tests, child modules, dependencies and relevant files. Bounded; not the whole repository.",
            schema: schema_with(json!({"id": id}), &["id"], false),
            gate: Gate::Always,
        },
        ToolDef {
            name: "list_routes",
            title: "List routes",
            description: "Declared routes (paginated), optionally filtered by module id or HTTP method.",
            schema: schema_with(
                json!({
                    "module": {"type": "string", "minLength": 1, "maxLength": 128},
                    "method": {"enum": ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"]},
                }),
                &[],
                true,
            ),
            gate: Gate::Always,
        },
        ToolDef {
            name: "get_schema",
            title: "Get schema",
            description: "A component schema by `name`, or the input/output schemas of a route by `route` (e.g. \"POST /users\"). With neither, lists schema names (paginated).",
            schema: schema_with(
                json!({
                    "name": {"type": "string", "minLength": 1, "maxLength": 128},
                    "route": {"type": "string", "minLength": 1, "maxLength": 256},
                }),
                &[],
                true,
            ),
            gate: Gate::Always,
        },
        ToolDef {
            name: "get_dependencies",
            title: "Get dependencies",
            description: "Provider dependency graph: for each provider the types it needs and which providers supply them, plus plugin requires/provides. Optionally for one module scope.",
            schema: schema_with(
                json!({"module": {"type": "string", "minLength": 1, "maxLength": 128}}),
                &[],
                true,
            ),
            gate: Gate::Always,
        },
        ToolDef {
            name: "get_diagnostics",
            title: "Get diagnostics",
            description: "Problems and caveats: missing or stale manifest, undocumented routes, unknown facts. Each has code, severity, message, location, evidence and a suggested_fix (never executed).",
            schema: schema_with(
                json!({"severity": {"enum": ["error", "warning", "info"]}}),
                &[],
                true,
            ),
            gate: Gate::Always,
        },
        ToolDef {
            name: "get_documentation",
            title: "Get documentation",
            description: "Short bundled documentation by `topic`, or the title/status/phase of an error `code` such as SWK-E150.",
            schema: schema_with(
                json!({
                    "topic": {"enum": docs::TOPICS},
                    "code": {"type": "string", "pattern": "^[A-Za-z0-9-]{1,32}$"},
                }),
                &[],
                false,
            ),
            gate: Gate::Always,
        },
    ]
}

/// The tools gated behind `--allow-write` / `--allow-exec`.
fn action_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "generate_module",
            title: "Generate a module",
            description: "Adds src/modules/NAME.rs and registers it in the marked block of src/modules/mod.rs. Dry run unless dry_run is false. Requires --allow-write.",
            schema: schema_with(
                json!({
                    "name": {"type": "string", "pattern": "^[a-z][a-z0-9_]{0,40}$"},
                    "dry_run": {"type": "boolean", "default": true},
                }),
                &["name"],
                false,
            ),
            gate: Gate::Write,
        },
        ToolDef {
            name: "run_tests",
            title: "Run tests",
            description: "Runs `cargo test` offline in the project with a scrubbed environment, a deadline and capped output. Executes project code. Requires --allow-exec.",
            schema: schema_with(
                json!({"filter": {"type": "string", "pattern": "^[A-Za-z0-9_][A-Za-z0-9_:]{0,127}$", "description": "Test name filter."}}),
                &[],
                false,
            ),
            gate: Gate::Exec,
        },
        ToolDef {
            name: "validate_project",
            title: "Validate project",
            description: "Builds the project and runs its `check` (declaration validation) offline. Executes project code. Requires --allow-exec.",
            schema: schema_with(json!({}), &[], false),
            gate: Gate::Exec,
        },
    ]
}

/// Runs a (permitted, validated) tool. Read tools run on the blocking pool under a deadline.
pub(crate) async fn call(ctx: &Arc<Ctx>, name: &'static str, args: Value) -> Outcome {
    match name {
        "run_tests" => return finish(run_tests(ctx, &args).await),
        "validate_project" => return finish(validate_project(ctx).await),
        _ => {}
    }
    let ctx = Arc::clone(ctx);
    let slots = Arc::clone(&ctx.read_slots);
    // Set when this call ends for any reason (deadline, cancellation, shutdown) so the blocking work stops early.
    let cancel = Arc::new(AtomicBool::new(false));
    let _cancel_on_drop = CancelOnDrop(Arc::clone(&cancel));
    let work_cancel = Arc::clone(&cancel);
    let work = async move {
        let Ok(permit) = slots.acquire_owned().await else {
            return Outcome::err("SWKM-001", "the tool pool is closed");
        };
        let task = tokio::task::spawn_blocking(move || -> Handled {
            let _permit = permit;
            let cancel = work_cancel.as_ref();
            match name {
                "get_project_context" => get_project_context(&ctx, cancel),
                "list_modules" => paged("modules", to_values(&manifest(&ctx)?.modules), &args),
                "inspect_module" => inspect_module(&ctx, &args),
                "list_routes" => list_routes(&ctx, &args),
                "get_schema" => get_schema(&ctx, &args),
                "get_dependencies" => get_dependencies(&ctx, &args),
                "get_diagnostics" => get_diagnostics(&ctx, &args, cancel),
                "get_documentation" => get_documentation(&ctx, &args),
                "generate_module" => generate_module(&ctx, &args),
                _ => Err(Outcome::err("SWKM-001", "tool has no handler")),
            }
        });
        match task.await {
            Ok(result) => finish(result),
            Err(_) => Outcome::err("SWKM-003", "the tool panicked"),
        }
    };
    timeout(Duration::from_secs(20), work)
        .await
        .unwrap_or_else(|_| Outcome::err("SWKM-004", "the tool exceeded its 20 second deadline"))
}

/// Raises the flag when dropped.
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn finish(result: Handled) -> Outcome {
    match result {
        Ok(value) => Outcome::ok(value),
        Err(outcome) => outcome,
    }
}

fn get_project_context(ctx: &Ctx, cancel: &AtomicBool) -> Handled {
    let permissions = json!({"write": ctx.allow_write, "exec": ctx.allow_exec});
    let conventions = json!([
        "Declare the app in src/lib.rs (app()); src/main.rs only calls steelwake::cli::run.",
        "Add features as modules: generate_module (needs --allow-write) or `steelwake make module NAME`.",
        "Document routes with RouteDoc so auth, schemas and statuses are known.",
        "Errors are problem+json with stable SWK-E codes; never put secrets in error details."
    ]);
    let tools: Vec<&str> = registry()
        .iter()
        .filter(|t| t.enabled(ctx))
        .map(|t| t.name)
        .collect();
    match agent::show(&ctx.root, None, None, None, cancel) {
        Ok(Value::Object(mut summary)) => {
            summary.insert("permissions".into(), permissions);
            summary.insert("conventions".into(), conventions);
            summary.insert("enabled_tools".into(), json!(tools));
            Ok(Value::Object(summary))
        }
        Ok(other) => Ok(other),
        Err(e) if e.code == "SWKC-211" => Ok(json!({
            "project": ctx.project_name,
            "manifest": "missing",
            "hint": "Generate it once with `steelwake manifest generate --trust` (this runs the project's code); read-only tools need .steelwake/manifest.json.",
            "permissions": permissions,
            "conventions": conventions,
            "enabled_tools": tools,
        })),
        Err(e) => Err(cli_err(e)),
    }
}

fn source_file(source: Option<&str>) -> Option<String> {
    let (path, _) = source?.rsplit_once(':')?;
    (!path.starts_with("external:")).then(|| path.to_owned())
}

fn inspect_module(ctx: &Ctx, args: &Value) -> Handled {
    let id = args["id"].as_str().unwrap_or_default();
    let m = manifest(ctx)?;
    let Some(module) = m.modules.iter().find(|x| x.id == id) else {
        return Err(Outcome::err(
            "SWKM-020",
            "no module with that id; call list_modules",
        ));
    };
    let routes: Vec<_> = m.routes.iter().filter(|r| r.module_id == id).collect();
    let providers: Vec<_> = m.providers.iter().filter(|p| p.scope == id).collect();
    let plugins: Vec<_> = m.plugins.iter().filter(|p| p.module_id == id).collect();
    let tests: Vec<_> = m
        .tests
        .iter()
        .filter(|t| t.module_id.as_deref() == Some(id))
        .collect();
    let children: Vec<&str> = m
        .modules
        .iter()
        .filter(|x| x.parent.as_deref() == Some(id))
        .map(|x| x.id.as_str())
        .collect();

    let mut files: BTreeSet<String> = BTreeSet::new();
    files.extend(
        routes
            .iter()
            .filter_map(|r| source_file(r.source.as_deref())),
    );
    files.extend(
        providers
            .iter()
            .filter_map(|p| source_file(p.source.as_deref())),
    );
    files.extend(tests.iter().map(|t| t.path.clone()));
    let file_report: Vec<Value> = files
        .iter()
        .take(LIST_CAP)
        .map(|path| match sandbox::resolve_inside(&ctx.root, path) {
            Ok(_) => json!({"path": path, "exists": true}),
            Err(problem) => json!({"path": path, "exists": false, "problem": problem}),
        })
        .collect();

    let provider_types: BTreeMap<&str, Vec<&str>> =
        m.providers.iter().fold(BTreeMap::new(), |mut acc, p| {
            acc.entry(p.type_name.as_str())
                .or_default()
                .push(p.id.as_str());
            acc
        });
    let dependencies: Vec<Value> = providers
        .iter()
        .flat_map(|p| {
            p.dependencies.iter().map(|d| {
                json!({
                    "provider": p.id,
                    "needs": d,
                    "supplied_by": provider_types.get(d.as_str()).cloned().unwrap_or_default(),
                })
            })
        })
        .take(LIST_CAP)
        .collect();

    let cap = |len: usize| len > LIST_CAP;
    Ok(json!({
        "module": module,
        "children": children,
        "routes": routes.iter().take(LIST_CAP).collect::<Vec<_>>(),
        "providers": providers.iter().take(LIST_CAP).collect::<Vec<_>>(),
        "plugins": plugins.iter().take(LIST_CAP).collect::<Vec<_>>(),
        "tests": tests.iter().take(LIST_CAP).collect::<Vec<_>>(),
        "dependencies": dependencies,
        "files": file_report,
        "file_paths_note": "Paths are relative to the Cargo workspace root; `exists` is checked under the project root.",
        "truncated": cap(routes.len()) || cap(providers.len()) || cap(plugins.len()) || cap(tests.len()) || cap(files.len()),
    }))
}

fn list_routes(ctx: &Ctx, args: &Value) -> Handled {
    let m = manifest(ctx)?;
    let module = args.get("module").and_then(Value::as_str);
    let method = args.get("method").and_then(Value::as_str);
    let routes: Vec<Value> = m
        .routes
        .iter()
        .filter(|r| module.is_none_or(|x| r.module_id == x))
        .filter(|r| method.is_none_or(|x| r.method == x))
        .map(|r| serde_json::to_value(r).unwrap_or(Value::Null))
        .collect();
    paged("routes", routes, args)
}

fn get_schema(ctx: &Ctx, args: &Value) -> Handled {
    let m = manifest(ctx)?;
    let name = args.get("name").and_then(Value::as_str);
    let route = args.get("route").and_then(Value::as_str);
    match (name, route) {
        (Some(_), Some(_)) => Err(Outcome::err(
            "SWKM-030",
            "pass either `name` or `route`, not both",
        )),
        (Some(name), None) => m.schemas.get(name).map_or_else(
            || {
                Err(Outcome::err(
                    "SWKM-031",
                    "no schema with that name; call get_schema without arguments to list them",
                ))
            },
            |schema| Ok(json!({"name": name, "schema": schema})),
        ),
        (None, Some(route)) => m.routes.iter().find(|r| r.id == route).map_or_else(
            || {
                Err(Outcome::err(
                    "SWKM-032",
                    "no route with that id (format \"METHOD /path\"); call list_routes",
                ))
            },
            |r| {
                Ok(json!({
                    "route": r.id,
                    "documented": r.operation_id.is_some(),
                    "input_schema": r.input_schema,
                    "output_schema": r.output_schema,
                    "statuses": r.statuses,
                }))
            },
        ),
        (None, None) => paged(
            "schemas",
            m.schemas.keys().map(|k| json!(k)).collect(),
            args,
        ),
    }
}

fn get_dependencies(ctx: &Ctx, args: &Value) -> Handled {
    let m = manifest(ctx)?;
    let module = args.get("module").and_then(Value::as_str);
    if let Some(id) = module
        && !m.modules.iter().any(|x| x.id == id)
    {
        return Err(Outcome::err(
            "SWKM-020",
            "no module with that id; call list_modules",
        ));
    }
    let by_type: BTreeMap<&str, Vec<&str>> =
        m.providers.iter().fold(BTreeMap::new(), |mut acc, p| {
            acc.entry(p.type_name.as_str())
                .or_default()
                .push(p.id.as_str());
            acc
        });
    let providers: Vec<Value> = m
        .providers
        .iter()
        .filter(|p| module.is_none_or(|x| p.scope == x))
        .map(|p| {
            let needs: Vec<Value> = p
                .dependencies
                .iter()
                .map(|d| {
                    let suppliers = by_type.get(d.as_str()).cloned().unwrap_or_default();
                    json!({"type": d, "supplied_by": suppliers, "resolved": !suppliers.is_empty()})
                })
                .collect();
            json!({
                "id": p.id,
                "type": p.type_name,
                "scope": p.scope,
                "kind": p.kind,
                "visibility": p.visibility,
                "plugin": p.plugin,
                "needs": needs,
            })
        })
        .collect();
    let plugins: Vec<&_> = m
        .plugins
        .iter()
        .filter(|p| module.is_none_or(|x| p.module_id == x))
        .take(LIST_CAP)
        .collect();
    let mut page = paged("providers", providers, args)?;
    page["plugins"] = json!(plugins);
    page["note"] = json!(
        "`supplied_by` matches by type name across all scopes; visibility rules are enforced when the app is built."
    );
    Ok(page)
}

fn diagnostic(
    code: &str,
    severity: &str,
    message: &str,
    location: Option<&str>,
    evidence: Value,
    fix: Option<&str>,
) -> Value {
    let mut item = json!({
        "code": code,
        "severity": severity,
        "message": message,
        "location": location,
        "evidence": null,
        "suggested_fix": fix,
    });
    item["evidence"] = evidence;
    item
}

fn get_diagnostics(ctx: &Ctx, args: &Value, cancel: &AtomicBool) -> Handled {
    let mut items: Vec<Value> = Vec::new();
    match agent::read_stored(&ctx.root) {
        Err(e) if e.code == "SWKC-211" => items.push(diagnostic(
            "MAN-E001",
            "error",
            "There is no .steelwake/manifest.json, so route, module and provider tools have nothing to read.",
            None,
            json!({"path": agent::MANIFEST_PATH}),
            Some("Run `steelwake manifest generate --trust` in the project."),
        )),
        Err(e) => items.push(diagnostic(
            "MAN-E002",
            "error",
            &e.message,
            Some(agent::MANIFEST_PATH),
            json!({"code": e.code}),
            Some("Regenerate with `steelwake manifest generate --trust`."),
        )),
        Ok(m) => {
            let current = agent::source_fingerprint(&ctx.root, cancel).ok();
            if let Freshness::Stale(reasons) = m.freshness(current.as_deref()) {
                items.push(diagnostic(
                    "MAN-S001",
                    "warning",
                    "The manifest does not match the project any more; answers may be out of date.",
                    Some(agent::MANIFEST_PATH),
                    json!({"reasons": reasons}),
                    Some("Run `steelwake manifest generate --trust`."),
                ));
            }
            for w in &m.warnings {
                let (severity, fix) = match w.code.as_str() {
                    "MAN-W003" => (
                        "warning",
                        Some("Document the route with App::document(method, path, RouteDoc::new(..)) so auth, schemas and statuses are recorded."),
                    ),
                    "MAN-W001" => (
                        "info",
                        Some("Read the module source for hooks; manifest 1.0 does not record them."),
                    ),
                    "MAN-W004" => ("info", Some("Treat the tests list as a hint, not a complete inventory.")),
                    _ => ("info", None),
                };
                items.push(diagnostic(
                    &w.code,
                    severity,
                    &w.message,
                    w.location.as_deref(),
                    json!({}),
                    fix,
                ));
            }
        }
    }
    let rank = |v: &Value| match v["severity"].as_str() {
        Some("error") => 0,
        Some("warning") => 1,
        _ => 2,
    };
    if let Some(wanted) = args.get("severity").and_then(Value::as_str) {
        items.retain(|i| i["severity"] == wanted);
    }
    items.sort_by(|a, b| {
        (rank(a), a["code"].as_str(), a["location"].as_str()).cmp(&(
            rank(b),
            b["code"].as_str(),
            b["location"].as_str(),
        ))
    });
    paged("diagnostics", items, args)
}

fn get_documentation(ctx: &Ctx, args: &Value) -> Handled {
    if let Some(code) = args.get("code").and_then(Value::as_str) {
        if let Some(c) = steelwake::codes::ALL.iter().find(|c| c.id == code) {
            return Ok(json!({
                "code": c.id,
                "title": c.title,
                "status": c.status.as_u16(),
                "phase": if c.phase == steelwake::codes::ErrorPhase::Startup { "startup" } else { "runtime" },
            }));
        }
        if let Ok(m) = agent::read_stored(&ctx.root)
            && let Some(e) = m.errors.iter().find(|e| e.code == code)
        {
            return Ok(
                json!({"code": e.code, "title": e.message, "status": e.status, "phase": e.phase}),
            );
        }
        return Err(Outcome::err("SWKM-050", "unknown error code"));
    }
    let topic = args
        .get("topic")
        .and_then(Value::as_str)
        .unwrap_or("overview");
    docs::topic(topic).map_or_else(
        || Err(Outcome::err("SWKM-051", "unknown topic")),
        |text| Ok(json!({"topic": topic, "text": text, "topics": docs::TOPICS})),
    )
}

fn generate_module(ctx: &Ctx, args: &Value) -> Handled {
    let name = args["name"].as_str().unwrap_or_default();
    let dry_run = args.get("dry_run").and_then(Value::as_bool).unwrap_or(true);
    // Plan and apply under one lock: a second call must plan against the registry the first one wrote.
    let _writing = ctx
        .write_lock
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let plan = make::plan_module(&ctx.root, name).map_err(cli_err)?;
    if !dry_run {
        make::apply(&ctx.root, &plan).map_err(cli_err)?;
    }
    Ok(json!({
        "dry_run": dry_run,
        "created": [plan.module_path],
        "edited": [plan.registry_path],
        "added": plan.added,
        "module_source": plan.module_source,
    }))
}

fn exec_guard(ctx: &Ctx) -> Result<tokio::sync::SemaphorePermit<'_>, Outcome> {
    ctx.exec_lock.try_acquire().map_err(|_| {
        Outcome::err(
            "SWKM-060",
            "another command is already running; wait for it or cancel it",
        )
    })
}

fn valid_filter(filter: &str) -> bool {
    !filter.is_empty()
        && filter.len() <= 128
        && !filter.starts_with('-')
        && filter
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

async fn run_tests(ctx: &Arc<Ctx>, args: &Value) -> Handled {
    let _permit = exec_guard(ctx)?;
    let filter = args.get("filter").and_then(Value::as_str);
    if let Some(f) = filter
        && !valid_filter(f)
    {
        return Err(Outcome::err(
            "SWKM-061",
            "the filter may only contain letters, digits, `_` and `:`",
        ));
    }
    let mut argv = vec!["test", "--quiet", "--offline"];
    if let Some(f) = filter {
        argv.push("--");
        argv.push(f);
    }
    let output = sandbox::run_cargo(&ctx.root, &argv, ctx.exec_timeout, EXEC_STREAM_CAP)
        .await
        .map_err(|m| Outcome::err("SWKM-062", m))?;
    let mut value = output.to_json(&ctx.redactor);
    value["passed"] = json!(output.status == Some(0));
    Ok(value)
}

async fn validate_project(ctx: &Arc<Ctx>) -> Handled {
    let _permit = exec_guard(ctx)?;
    let manifest_path = ctx.root.join("Cargo.toml");
    let manifest_arg = manifest_path.to_string_lossy().into_owned();
    let argv = [
        "run",
        "--quiet",
        "--offline",
        "--manifest-path",
        manifest_arg.as_str(),
        "--",
        "check",
    ];
    let output = sandbox::run_cargo(&ctx.root, &argv, ctx.exec_timeout, EXEC_STREAM_CAP)
        .await
        .map_err(|m| Outcome::err("SWKM-062", m))?;
    let mut value = output.to_json(&ctx.redactor);
    value["valid"] = json!(output.status == Some(0));
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_sorted_unique_and_every_schema_compiles() {
        let tools = registry();
        let names: Vec<_> = tools.iter().map(|t| t.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(names, sorted);
        for tool in &tools {
            assert!(
                jsonschema::validator_for(&tool.schema).is_ok(),
                "{}",
                tool.name
            );
            assert_eq!(tool.schema["type"], "object");
            assert_eq!(tool.schema["additionalProperties"], false, "{}", tool.name);
        }
        let gated: Vec<_> = tools
            .iter()
            .filter(|t| t.gate != Gate::Always)
            .map(|t| t.name)
            .collect();
        assert_eq!(gated, ["generate_module", "run_tests", "validate_project"]);
    }

    #[test]
    fn filters_cannot_smuggle_flags_or_shell_syntax() {
        for good in ["a", "tests::it_works", "Foo_bar::baz1"] {
            assert!(valid_filter(good), "{good}");
        }
        for bad in [
            "",
            "-x",
            "--help",
            "a b",
            "a;b",
            "$(x)",
            "a|b",
            "a\nb",
            "../x",
            &"a".repeat(129),
        ] {
            assert!(!valid_filter(bad), "{bad:?}");
        }
    }

    #[test]
    fn source_files_skip_external_paths() {
        assert_eq!(
            source_file(Some("src/lib.rs:4")).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(source_file(Some("external:lib.rs:4")), None);
        assert_eq!(source_file(None), None);
    }
}
