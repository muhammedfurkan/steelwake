//! The descriptor graph: a deterministic, serialisable description of the declared app.
//!
//! Built from the very declarations the runtime is built from (never scanned or guessed), and
//! without initialising anything: `App::describe` runs no factory and opens no socket. Agent
//! tooling (manifest, MCP) consumes this structure. It never contains values, only type labels.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use crate::doc::RouteDocInfo;

/// Everything declared, in deterministic registration order.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct AppDescriptor {
    /// Modules, root first, then depth-first in registration order.
    pub modules: Vec<ModuleInfo>,
    /// Routes in registration order.
    pub routes: Vec<RouteInfo>,
    /// Providers in registration (and therefore tie-break) order.
    pub providers: Vec<ProviderInfo>,
    /// Plugins in registration order.
    pub plugins: Vec<PluginInfo>,
    /// Providers in the order they will be initialised (dependencies first).
    pub init_order: Vec<String>,
    /// Component schemas referenced by documented routes (JSON Schema, sorted by name).
    pub schemas: BTreeMap<String, Value>,
}

/// A module in the tree. The root has id `root`; others use their dotted path (`users.admin`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ModuleInfo {
    /// Unique module ID.
    pub id: String,
    /// The module's own name.
    pub name: String,
    /// The full URL prefix (own prefix joined onto the ancestors').
    pub prefix: String,
    /// Parent module ID, or `None` for the root.
    pub parent: Option<String>,
    /// Types exported to the parent scope.
    pub exports: Vec<String>,
}

/// A route after prefix joining.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RouteInfo {
    /// Stable ID: `METHOD path`.
    pub id: String,
    /// HTTP method.
    pub method: String,
    /// The full path pattern.
    pub path: String,
    /// The owning module's ID.
    pub module_id: String,
    /// The handler's Rust path (`std::any::type_name`).
    pub handler: String,
    /// `file:line` of the registration call.
    pub source: String,
    /// Documentation attached with `document`, or `None` for an undocumented route.
    pub doc: Option<RouteDocInfo>,
}

/// A provider (singleton) declaration.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProviderInfo {
    /// Stable ID: `module_id::TypeName`.
    pub id: String,
    /// The Rust type name.
    pub type_name: String,
    /// The module scope that owns it.
    pub module_id: String,
    /// `value` or `factory`.
    pub kind: String,
    /// Types it depends on (empty for values).
    pub dependencies: Vec<String>,
    /// Whether it is exported to the parent scope.
    pub exported: bool,
    /// The plugin that declared it, if any.
    pub plugin: Option<String>,
    /// `file:line` of the declaration.
    pub source: String,
}

/// A registered plugin.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PluginInfo {
    /// Plugin name.
    pub id: String,
    /// Plugin version.
    pub version: String,
    /// The module it is scoped to (`root` for global plugins).
    pub module_id: String,
    /// Whether it was made root-scoped explicitly.
    pub global: bool,
    /// Capabilities (types) it requires.
    pub requires: Vec<String>,
    /// Capabilities (types) it provides.
    pub provides: Vec<String>,
}
