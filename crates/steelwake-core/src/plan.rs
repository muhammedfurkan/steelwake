//! Validating the declared graph and initialising providers.
//!
//! [`plan`] flattens the module tree, computes visibility (inherited, local, exported), checks
//! every route and factory requirement, detects conflicts and cycles and fixes a deterministic
//! initialisation order. It runs no user code. [`initialize`] then runs factories in that order
//! and rolls back (in reverse) if one fails or the build future is dropped.

use std::any::TypeId;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::panic::Location;
use std::time::Duration;

use http::Method;

use crate::codes;
use crate::describe::{AppDescriptor, ModuleInfo, PluginInfo, ProviderInfo, RouteInfo};
use crate::error::{AppError, Result};
use crate::handler::BoxedHandler;
use crate::hooks::HookSet;
use crate::module::{
    AnyArc, BoxedShutdown, ExportSpec, Init, LayerFn, ModuleDef, PluginMeta, ProviderSpec,
    ShutdownSpec, join_path,
};
use crate::scope::Requirement;

pub(crate) struct PlanModule {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) prefix: String,
    pub(crate) parent: Option<usize>,
    pub(crate) children: Vec<usize>,
    pub(crate) exports: Vec<ExportSpec>,
    pub(crate) hooks: HookSet,
    pub(crate) layers: Vec<LayerFn>,
    pub(crate) plugins: Vec<PluginMeta>,
    /// Local node indices in registration order.
    local: Vec<usize>,
}

pub(crate) struct Node {
    pub(crate) module: usize,
    pub(crate) type_id: TypeId,
    pub(crate) label: &'static str,
    pub(crate) deps: Vec<Requirement>,
    pub(crate) init: Option<Init>,
    pub(crate) shutdown: Option<BoxedShutdown>,
    pub(crate) origin: Option<String>,
    pub(crate) source: &'static Location<'static>,
}

pub(crate) struct PlanRoute {
    pub(crate) module: usize,
    pub(crate) method: Method,
    pub(crate) path: String,
    pub(crate) handler: BoxedHandler,
    pub(crate) handler_name: &'static str,
    pub(crate) source: &'static Location<'static>,
}

pub(crate) struct Plan {
    pub(crate) modules: Vec<PlanModule>,
    pub(crate) nodes: Vec<Node>,
    pub(crate) routes: Vec<PlanRoute>,
    /// Per module: visible type → providing node.
    pub(crate) visible: Vec<HashMap<TypeId, usize>>,
    /// Per node: the nodes it depends on, in declared order.
    pub(crate) resolved: Vec<Vec<usize>>,
    /// Initialisation order (node indices).
    pub(crate) order: Vec<usize>,
    pub(crate) descriptor: AppDescriptor,
}

fn module_label(modules: &[PlanModule], idx: usize) -> String {
    format!("`{}`", modules[idx].id)
}

fn source_label(source: &Location<'_>) -> String {
    format!("{}:{}", source.file(), source.line())
}

/// Collects global plugins from the whole tree so they can be merged into the root.
fn collect_global(def: &mut ModuleDef, sink: &mut Vec<crate::module::PluginDef>) {
    sink.append(&mut def.global_plugins);
    for child in &mut def.children {
        collect_global(child, sink);
    }
}

fn collect_errors(def: &mut ModuleDef, sink: &mut Vec<AppError>) {
    sink.append(&mut def.errors);
    for child in &mut def.children {
        collect_errors(child, sink);
    }
}

struct Flat {
    modules: Vec<PlanModule>,
    nodes: Vec<Node>,
    routes: Vec<PlanRoute>,
    docs: Vec<(
        Method,
        String,
        crate::doc::RouteDoc,
        &'static Location<'static>,
    )>,
    plugin_reqs: Vec<(usize, String, Requirement)>,
    errors: Vec<AppError>,
}

/// Adds the module's providers as nodes; a type registered twice in one module is an error. Returns the
/// module's local nodes by type.
fn flatten_providers(
    providers: Vec<ProviderSpec>,
    idx: usize,
    flat: &mut Flat,
) -> HashMap<TypeId, usize> {
    let mut local_by_type: HashMap<TypeId, usize> = HashMap::new();
    for spec in providers {
        if let Some(&existing) = local_by_type.get(&spec.type_id) {
            flat.errors.push(AppError::from_code(
                &codes::DUPLICATE_PROVIDER,
                format!(
                    "Provider `{}` is registered twice in module {} (first at {}, again at {}).",
                    spec.label,
                    module_label(&flat.modules, idx),
                    source_label(flat.nodes[existing].source),
                    source_label(spec.source),
                ),
            ));
            continue;
        }
        let node = flat.nodes.len();
        local_by_type.insert(spec.type_id, node);
        flat.nodes.push(Node {
            module: idx,
            type_id: spec.type_id,
            label: spec.label,
            deps: spec.deps,
            init: Some(spec.init),
            shutdown: None,
            origin: spec.origin,
            source: spec.source,
        });
        flat.modules[idx].local.push(node);
    }
    local_by_type
}

/// Attaches each shutdown hook to the module's own provider of that type; a hook for a provider the
/// module does not register, or a second hook for one provider, is an error.
fn flatten_shutdowns(
    shutdowns: Vec<ShutdownSpec>,
    idx: usize,
    local_by_type: &HashMap<TypeId, usize>,
    flat: &mut Flat,
) {
    for shutdown in shutdowns {
        match local_by_type.get(&shutdown.type_id) {
            Some(&node) if flat.nodes[node].shutdown.is_none() => {
                flat.nodes[node].shutdown = Some(shutdown.hook);
            }
            Some(_) => flat.errors.push(AppError::from_code(
                &codes::UNKNOWN_SHUTDOWN_TARGET,
                format!(
                    "Provider `{}` in module {} has more than one shutdown hook.",
                    shutdown.label,
                    module_label(&flat.modules, idx)
                ),
            )),
            None => flat.errors.push(AppError::from_code(
                &codes::UNKNOWN_SHUTDOWN_TARGET,
                format!(
                    "Module {} has a shutdown hook for `{}`, which it does not provide itself.",
                    module_label(&flat.modules, idx),
                    shutdown.label
                ),
            )),
        }
    }
}

fn flatten(def: ModuleDef, parent: Option<usize>, parent_prefix: &str, flat: &mut Flat) {
    let idx = flat.modules.len();
    let full_prefix = format!("{parent_prefix}{}", def.prefix);
    let id = match parent {
        None => "root".to_owned(),
        Some(0) => def.name.clone(),
        Some(p) => format!("{}.{}", flat.modules[p].id, def.name),
    };
    let name = if parent.is_none() {
        "root".to_owned()
    } else {
        def.name.clone()
    };
    flat.modules.push(PlanModule {
        id,
        name,
        prefix: full_prefix.clone(),
        parent,
        children: Vec::new(),
        exports: def.exports,
        hooks: def.hooks,
        layers: def.layers,
        plugins: def.plugins,
        local: Vec::new(),
    });
    if let Some(p) = parent {
        flat.modules[p].children.push(idx);
    }

    let local_by_type = flatten_providers(def.providers, idx, flat);
    flatten_shutdowns(def.shutdowns, idx, &local_by_type, flat);

    for route in def.routes {
        flat.routes.push(PlanRoute {
            module: idx,
            method: route.method,
            path: join_path(&full_prefix, &route.path),
            handler: route.handler,
            handler_name: route.handler_name,
            source: route.source,
        });
    }
    for doc in def.docs {
        flat.docs.push((
            doc.method,
            join_path(&full_prefix, &doc.path),
            doc.doc,
            doc.source,
        ));
    }
    for (plugin, requirement) in def.plugin_requirements {
        flat.plugin_reqs.push((idx, plugin, requirement));
    }
    for child in def.children {
        flatten(child, Some(idx), &full_prefix, flat);
    }
}

/// Adds `node` for `ty` to `map`, or records a conflict if a different provider is already visible.
fn insert_visible(
    map: &mut HashMap<TypeId, usize>,
    ty: TypeId,
    node: usize,
    scope: usize,
    flat: &Flat,
    errors: &mut Vec<AppError>,
) {
    match map.get(&ty) {
        None => {
            map.insert(ty, node);
        }
        Some(&existing) if existing == node => {}
        Some(&existing) => {
            let (a, b) = (&flat.nodes[existing], &flat.nodes[node]);
            errors.push(AppError::from_code(
                &codes::CONFLICTING_PROVIDER,
                format!(
                    "Provider `{}` from module {} (at {}) conflicts with `{}` from module {} (at {}); both would be visible in module {}. Providers may not shadow or duplicate each other.",
                    b.label,
                    module_label(&flat.modules, b.module),
                    source_label(b.source),
                    a.label,
                    module_label(&flat.modules, a.module),
                    source_label(a.source),
                    module_label(&flat.modules, scope),
                ),
            ));
        }
    }
}

/// Collects declaration errors recorded anywhere in a module tree (without consuming them).
pub(crate) fn peek_errors<'a>(def: &'a ModuleDef, sink: &mut Vec<&'a AppError>) {
    sink.extend(def.errors.iter());
    for child in &def.children {
        peek_errors(child, sink);
    }
}

/// One error summarising several: the first error's code/status, all details (deduplicated).
pub(crate) fn summarise(errors: &[&AppError]) -> AppError {
    let mut seen = HashSet::new();
    let unique: Vec<&&AppError> = errors
        .iter()
        .filter(|e| seen.insert(e.detail().to_owned()))
        .collect();
    let total = unique.len();
    let mut shown: Vec<String> = unique
        .iter()
        .take(10)
        .map(|e| e.detail().to_owned())
        .collect();
    if total > 10 {
        shown.push(format!("... and {} more", total - 10));
    }
    let detail = if total == 1 {
        shown.remove(0)
    } else {
        format!("{total} problems: {}", shown.join(" | "))
    };
    unique[0].duplicate_public().with_detail(detail)
}

fn aggregate(errors: &[AppError]) -> AppError {
    let refs: Vec<&AppError> = errors.iter().collect();
    summarise(&refs)
}

/// Merges global plugins declared anywhere in the tree into the root scope.
fn merge_global_plugins(root: &mut ModuleDef) {
    let mut globals = Vec::new();
    collect_global(root, &mut globals);
    while !globals.is_empty() {
        for plugin in std::mem::take(&mut globals) {
            root.merge_plugin_local(plugin);
        }
        collect_global(root, &mut globals);
    }
}

/// Pass A (children before parents): what each module exports to its parent.
fn collect_exports(flat: &Flat, errors: &mut Vec<AppError>) -> Vec<BTreeMap<usize, usize>> {
    let module_count = flat.modules.len();
    let mut exports_up: Vec<BTreeMap<usize, usize>> = vec![BTreeMap::new(); module_count];
    let mut export_types: Vec<HashMap<TypeId, usize>> = vec![HashMap::new(); module_count];
    for m in (0..module_count).rev() {
        let local: HashMap<TypeId, usize> = flat.modules[m]
            .local
            .iter()
            .map(|&n| (flat.nodes[n].type_id, n))
            .collect();
        for export in &flat.modules[m].exports {
            let mut found: Option<usize> = local.get(&export.type_id).copied();
            if found.is_none() {
                for &child in &flat.modules[m].children {
                    if let Some(&node) = export_types[child].get(&export.type_id) {
                        match found {
                            Some(existing) if existing != node => errors.push(AppError::from_code(
                                &codes::CONFLICTING_PROVIDER,
                                format!(
                                    "Module {} re-exports `{}` but more than one child exports it.",
                                    module_label(&flat.modules, m),
                                    export.label
                                ),
                            )),
                            _ => found = Some(node),
                        }
                    }
                }
            }
            match found {
                Some(node) => {
                    export_types[m].insert(export.type_id, node);
                    exports_up[m].insert(node, node);
                }
                None => errors.push(AppError::from_code(
                    &codes::INVALID_EXPORT,
                    format!(
                        "Module {} exports `{}` but neither provides nor re-exports it.",
                        module_label(&flat.modules, m),
                        export.label
                    ),
                )),
            }
        }
    }
    exports_up
}

/// Pass B (parents before children): what each module can see, as type to providing node.
fn compute_visibility(
    flat: &Flat,
    exports_up: &[BTreeMap<usize, usize>],
    errors: &mut Vec<AppError>,
) -> Vec<HashMap<TypeId, usize>> {
    let module_count = flat.modules.len();
    let mut visible: Vec<HashMap<TypeId, usize>> = Vec::with_capacity(module_count);
    for m in 0..module_count {
        let mut map = match flat.modules[m].parent {
            Some(p) => visible[p].clone(),
            None => HashMap::new(),
        };
        for &node in &flat.modules[m].local {
            insert_visible(&mut map, flat.nodes[node].type_id, node, m, flat, errors);
        }
        for &child in &flat.modules[m].children {
            for &node in exports_up[child].values() {
                insert_visible(&mut map, flat.nodes[node].type_id, node, m, flat, errors);
            }
        }
        visible.push(map);
    }
    visible
}

/// Resolves every factory dependency against the declaring module's scope.
fn resolve_dependencies(
    flat: &Flat,
    visible: &[HashMap<TypeId, usize>],
    errors: &mut Vec<AppError>,
) -> Vec<Vec<usize>> {
    let mut resolved: Vec<Vec<usize>> = vec![Vec::new(); flat.nodes.len()];
    for (n, node) in flat.nodes.iter().enumerate() {
        for dep in &node.deps {
            match visible[node.module].get(&dep.type_id) {
                Some(&d) if d == n => errors.push(AppError::from_code(
                    &codes::DEPENDENCY_CYCLE,
                    format!("Dependency cycle: `{}` depends on itself.", node.label),
                )),
                Some(&d) => resolved[n].push(d),
                None => errors.push(AppError::from_code(
                    &codes::MISSING_PROVIDER,
                    format!(
                        "Provider `{}` (module {}, at {}) depends on `{}`, which is not visible from that module.",
                        node.label,
                        module_label(&flat.modules, node.module),
                        source_label(node.source),
                        dep.label()
                    ),
                )),
            }
        }
    }
    resolved
}

/// Routes and plugins: every requirement must be visible from the module that declares it.
fn check_requirements(flat: &Flat, visible: &[HashMap<TypeId, usize>], errors: &mut Vec<AppError>) {
    for route in &flat.routes {
        for requirement in route.handler.requirements() {
            if !visible[route.module].contains_key(&requirement.type_id) {
                errors.push(AppError::from_code(
                    &codes::MISSING_PROVIDER,
                    format!(
                        "Route `{} {}` (module {}, handler `{}`) needs `{}`, which is not visible from that module.",
                        route.method,
                        route.path,
                        module_label(&flat.modules, route.module),
                        route.handler_name,
                        requirement.label()
                    ),
                ));
            }
        }
    }
    for (module, plugin, requirement) in &flat.plugin_reqs {
        if !visible[*module].contains_key(&requirement.type_id) {
            errors.push(AppError::from_code(
                &codes::MISSING_PROVIDER,
                format!(
                    "Plugin `{plugin}` requires `{}`, which is not visible in module {}.",
                    requirement.label(),
                    module_label(&flat.modules, *module)
                ),
            ));
        }
    }
}

/// Deterministic topological order (Kahn, lowest registration index first); a cycle is reported as a chain.
fn initialisation_order(
    flat: &Flat,
    resolved: &[Vec<usize>],
    errors: &mut Vec<AppError>,
) -> Vec<usize> {
    let node_count = flat.nodes.len();
    let mut indegree = vec![0usize; node_count];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); node_count];
    for (n, deps) in resolved.iter().enumerate() {
        for &d in deps {
            if d != n {
                indegree[n] += 1;
                dependents[d].push(n);
            }
        }
    }
    let mut ready: BinaryHeap<Reverse<usize>> = (0..node_count)
        .filter(|&n| indegree[n] == 0)
        .map(Reverse)
        .collect();
    let mut order = Vec::with_capacity(node_count);
    while let Some(Reverse(n)) = ready.pop() {
        order.push(n);
        for &dep in &dependents[n] {
            indegree[dep] -= 1;
            if indegree[dep] == 0 {
                ready.push(Reverse(dep));
            }
        }
    }
    if order.len() < node_count {
        let remaining: HashSet<usize> = (0..node_count).filter(|n| indegree[*n] > 0).collect();
        let mut chain = Vec::new();
        let mut current = (0..node_count).find(|n| remaining.contains(n)).unwrap_or(0);
        while !chain.contains(&current) {
            chain.push(current);
            current = resolved[current]
                .iter()
                .copied()
                .find(|d| remaining.contains(d))
                .unwrap_or(current);
        }
        let start = chain.iter().position(|&n| n == current).unwrap_or(0);
        let mut labels: Vec<&str> = chain[start..]
            .iter()
            .map(|&n| flat.nodes[n].label)
            .collect();
        labels.push(flat.nodes[current].label);
        errors.push(AppError::from_code(
            &codes::DEPENDENCY_CYCLE,
            format!("Dependency cycle: {}.", labels.join(" -> ")),
        ));
    }
    order
}

/// Validates the whole declaration graph. Runs no user code.
pub(crate) fn plan(mut root: ModuleDef) -> Result<Plan> {
    let mut errors = Vec::new();

    merge_global_plugins(&mut root);
    collect_errors(&mut root, &mut errors);

    let mut flat = Flat {
        modules: Vec::new(),
        nodes: Vec::new(),
        routes: Vec::new(),
        docs: Vec::new(),
        plugin_reqs: Vec::new(),
        errors: Vec::new(),
    };
    flatten(root, None, "", &mut flat);
    errors.append(&mut flat.errors);

    let exports_up = collect_exports(&flat, &mut errors);

    let visible = compute_visibility(&flat, &exports_up, &mut errors);

    let resolved = resolve_dependencies(&flat, &visible, &mut errors);

    check_requirements(&flat, &visible, &mut errors);

    let order = initialisation_order(&flat, &resolved, &mut errors);

    if !errors.is_empty() {
        return Err(aggregate(&errors));
    }

    let (route_docs, schemas) = match resolve_docs(&flat) {
        Ok(resolved) => resolved,
        Err(mut doc_errors) => {
            errors.append(&mut doc_errors);
            return Err(aggregate(&errors));
        }
    };
    let mut descriptor = describe(&flat, &exports_up, &order);
    for (route, doc) in descriptor.routes.iter_mut().zip(route_docs) {
        route.doc = doc;
    }
    descriptor.schemas = schemas;
    Ok(Plan {
        modules: flat.modules,
        nodes: flat.nodes,
        routes: flat.routes,
        visible,
        resolved,
        order,
        descriptor,
    })
}

fn describe(flat: &Flat, exports_up: &[BTreeMap<usize, usize>], order: &[usize]) -> AppDescriptor {
    let exported: HashSet<usize> = exports_up
        .iter()
        .flat_map(|m| m.values().copied())
        .collect();
    let provider_id = |n: usize| {
        format!(
            "{}::{}",
            flat.modules[flat.nodes[n].module].id, flat.nodes[n].label
        )
    };

    let modules = flat
        .modules
        .iter()
        .map(|m| ModuleInfo {
            id: m.id.clone(),
            name: m.name.clone(),
            prefix: m.prefix.clone(),
            parent: m.parent.map(|p| flat.modules[p].id.clone()),
            exports: m.exports.iter().map(|e| e.label.to_owned()).collect(),
        })
        .collect();
    let routes = flat
        .routes
        .iter()
        .map(|r| RouteInfo {
            id: format!("{} {}", r.method, r.path),
            method: r.method.to_string(),
            path: r.path.clone(),
            module_id: flat.modules[r.module].id.clone(),
            handler: r.handler_name.to_owned(),
            source: source_label(r.source),
            doc: None,
        })
        .collect();
    let providers = flat
        .nodes
        .iter()
        .enumerate()
        .map(|(n, node)| ProviderInfo {
            id: provider_id(n),
            type_name: node.label.to_owned(),
            module_id: flat.modules[node.module].id.clone(),
            kind: match node.init {
                Some(Init::Factory(_)) => "factory",
                _ => "value",
            }
            .to_owned(),
            dependencies: node.deps.iter().map(|d| d.label().to_owned()).collect(),
            exported: exported.contains(&n),
            plugin: node.origin.clone(),
            source: source_label(node.source),
        })
        .collect();
    let plugins = flat
        .modules
        .iter()
        .flat_map(|m| {
            m.plugins.iter().map(|p| PluginInfo {
                id: p.name.clone(),
                version: p.version.clone(),
                module_id: m.id.clone(),
                global: p.global,
                requires: p.requires.iter().map(|r| r.label().to_owned()).collect(),
                provides: p.provides.iter().map(|s| (*s).to_owned()).collect(),
            })
        })
        .collect();
    AppDescriptor {
        modules,
        routes,
        providers,
        plugins,
        init_order: order.iter().map(|&n| provider_id(n)).collect(),
        schemas: BTreeMap::new(),
    }
}

struct ShutdownEntry {
    label: &'static str,
    value: AnyArc,
    hook: Option<BoxedShutdown>,
}

/// Initialised providers' shutdown hooks, in initialisation order.
pub(crate) struct Lifecycle {
    entries: Vec<ShutdownEntry>,
}

impl Lifecycle {
    /// Runs each hook once, in reverse initialisation order. A hook that exceeds `deadline` is
    /// logged and abandoned so one stuck resource cannot block the rest.
    pub(crate) async fn shutdown_all(&mut self, deadline: Duration) {
        while let Some(entry) = self.entries.pop() {
            let Some(hook) = entry.hook else { continue };
            if tokio::time::timeout(deadline, hook(entry.value))
                .await
                .is_err()
            {
                tracing::warn!(
                    provider = entry.label,
                    "shutdown hook exceeded its deadline"
                );
            }
        }
    }
}

/// Rolls back initialised providers if startup fails or its future is dropped (cancellation).
pub(crate) struct InitGuard {
    lifecycle: Option<Lifecycle>,
    deadline: Duration,
}

impl InitGuard {
    fn new(deadline: Duration) -> Self {
        Self {
            lifecycle: Some(Lifecycle {
                entries: Vec::new(),
            }),
            deadline,
        }
    }

    fn push(&mut self, entry: ShutdownEntry) {
        if let Some(lifecycle) = &mut self.lifecycle {
            lifecycle.entries.push(entry);
        }
    }

    fn disarm(mut self) -> Lifecycle {
        self.lifecycle.take().unwrap_or(Lifecycle {
            entries: Vec::new(),
        })
    }

    async fn rollback(mut self) {
        if let Some(mut lifecycle) = self.lifecycle.take() {
            lifecycle.shutdown_all(self.deadline).await;
        }
    }
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        // Reached only when the build future was dropped mid-initialisation.
        if let Some(mut lifecycle) = self.lifecycle.take() {
            if lifecycle.entries.is_empty() {
                return;
            }
            let deadline = self.deadline;
            match tokio::runtime::Handle::try_current() {
                Ok(handle) => {
                    handle.spawn(async move { lifecycle.shutdown_all(deadline).await });
                }
                Err(_) => {
                    tracing::warn!("startup cancelled outside a runtime; shutdown hooks skipped");
                }
            }
        }
    }
}

/// Runs providers in the planned order. Returns each node's value and the shutdown lifecycle.
pub(crate) async fn initialize(
    plan: &mut Plan,
    shutdown_deadline: Duration,
) -> Result<(Vec<AnyArc>, Lifecycle)> {
    let mut values: Vec<Option<AnyArc>> = vec![None; plan.nodes.len()];
    let mut guard = InitGuard::new(shutdown_deadline);

    for &n in &plan.order {
        let init = plan.nodes[n].init.take();
        let outcome: Result<AnyArc> = match init {
            Some(Init::Value(value)) => Ok(value),
            Some(Init::Factory(factory)) => {
                let deps: Vec<AnyArc> = plan.resolved[n]
                    .iter()
                    .filter_map(|&d| values[d].clone())
                    .collect();
                factory(deps).await
            }
            None => Err(AppError::internal("provider initialised twice")),
        };
        match outcome {
            Ok(value) => {
                values[n] = Some(value.clone());
                guard.push(ShutdownEntry {
                    label: plan.nodes[n].label,
                    value,
                    hook: plan.nodes[n].shutdown.take(),
                });
            }
            Err(cause) => {
                let node = &plan.nodes[n];
                let error = AppError::from_code(
                    &codes::PROVIDER_INIT_FAILED,
                    format!(
                        "Provider `{}` (module `{}`) failed to initialise; started providers were shut down in reverse order.",
                        node.label, plan.modules[node.module].id
                    ),
                )
                .with_source(cause);
                guard.rollback().await;
                return Err(error);
            }
        }
    }
    let values = values
        .into_iter()
        .map(|v| v.unwrap_or_else(|| std::sync::Arc::new(()) as AnyArc))
        .collect();
    Ok((values, guard.disarm()))
}

/// Resolves `document` calls against the registered routes and builds the shared component map.
#[allow(clippy::type_complexity)]
fn resolve_docs(
    flat: &Flat,
) -> std::result::Result<
    (
        Vec<Option<crate::doc::RouteDocInfo>>,
        BTreeMap<String, serde_json::Value>,
    ),
    Vec<AppError>,
> {
    let mut errors = Vec::new();
    let mut by_route: Vec<Option<crate::doc::RouteDocInfo>> = vec![None; flat.routes.len()];
    let mut cx = crate::schema::SchemaContext::new();
    let mut operation_ids: HashMap<String, String> = HashMap::new();
    for (method, path, doc, source) in &flat.docs {
        let label = format!("{method} {path}");
        let Some(index) = flat
            .routes
            .iter()
            .position(|r| r.method == *method && r.path == *path)
        else {
            errors.push(AppError::from_code(
                &codes::UNKNOWN_DOCUMENTED_ROUTE,
                format!(
                    "Documentation at {} refers to `{label}`, which is not a registered route.",
                    source_label(source)
                ),
            ));
            continue;
        };
        if by_route[index].is_some() {
            errors.push(AppError::from_code(
                &codes::INVALID_ROUTE_DOC,
                format!(
                    "Route `{label}` is documented more than once (second at {}).",
                    source_label(source)
                ),
            ));
            continue;
        }
        match crate::doc::resolve(doc, path, &mut cx) {
            Ok(info) => {
                if let Some(first) = operation_ids.insert(info.operation_id.clone(), label.clone())
                {
                    errors.push(AppError::from_code(
                        &codes::INVALID_ROUTE_DOC,
                        format!(
                            "Operation id `{}` is used by both `{first}` and `{label}`.",
                            info.operation_id
                        ),
                    ));
                }
                by_route[index] = Some(info);
            }
            Err(reason) => errors.push(AppError::from_code(
                &codes::INVALID_ROUTE_DOC,
                format!(
                    "Documentation for `{label}` (at {}): {reason}.",
                    source_label(source)
                ),
            )),
        }
    }
    let components = match cx.finish() {
        Ok(components) => components,
        Err(collisions) => {
            errors.extend(
                collisions
                    .into_iter()
                    .map(|c| AppError::from_code(&codes::SCHEMA_NAME_COLLISION, c)),
            );
            BTreeMap::new()
        }
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    let rendered: BTreeMap<String, serde_json::Value> = components
        .into_iter()
        .map(|(k, v)| (k, v.to_json()))
        .collect();
    let roots: Vec<serde_json::Value> = by_route
        .iter()
        .flatten()
        .flat_map(|d| {
            let mut v = Vec::new();
            v.extend(d.parameters.iter().map(|p| p.schema.clone()));
            v.extend(d.request_body.clone());
            v.extend(d.responses.iter().filter_map(|r| r.schema.clone()));
            v
        })
        .collect();
    let refs: Vec<&serde_json::Value> = roots.iter().collect();
    Ok((by_route, crate::doc::prune(rendered, &refs)))
}
