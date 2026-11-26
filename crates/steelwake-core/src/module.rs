//! Modules, plugins and provider factories: the declaration side of the app graph.
//!
//! Everything here only *declares*. No factory runs, nothing listens and nothing is
//! initialised until `App::build`; `App::describe` validates the same declarations without
//! executing any provider code.
//!
//! Builders are infallible and chainable; problems found while declaring (bad names or prefixes)
//! are accumulated and reported by `App::register`, and graph-level problems (missing providers,
//! conflicts, cycles) by `App::build`/`App::describe`.

use std::any::{Any, TypeId, type_name};
use std::future::Future;
use std::panic::Location;
use std::sync::Arc;

use bytes::Bytes;
use futures_util::future::BoxFuture;
use http::Method;
use http_body::Body;
use tower::ServiceExt;
use tower::util::BoxCloneSyncService;
use tower_layer::Layer;
use tower_service::Service;

use crate::body::HttpBody;
use crate::codes;
use crate::error::{AppError, BoxError, Result};
use crate::handler::{BoxedHandler, Handler};
use crate::hooks::{self, Flow, HookRequest, HookSet, ResponseObservation};
use crate::response::Response;
use crate::scope::Requirement;

pub(crate) type AnyArc = Arc<dyn Any + Send + Sync>;
pub(crate) type BoxedFactory =
    Box<dyn FnOnce(Vec<AnyArc>) -> BoxFuture<'static, Result<AnyArc>> + Send>;
pub(crate) type BoxedShutdown = Box<dyn FnOnce(AnyArc) -> BoxFuture<'static, ()> + Send>;

/// The innermost per-route service that layers wrap.
/// The service a route's Tower layers wrap: request in, response out, errors boxed.
pub type RouteService =
    BoxCloneSyncService<http::Request<HttpBody>, http::Response<HttpBody>, BoxError>;
pub(crate) type LayerFn = Arc<dyn Fn(RouteService) -> RouteService + Send + Sync>;

/// A provider factory with its declared dependencies. Created by [`IntoFactory`].
pub struct Factory {
    pub(crate) deps: Vec<Requirement>,
    pub(crate) run: BoxedFactory,
}

impl std::fmt::Debug for Factory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Factory")
            .field("deps", &self.deps.len())
            .finish()
    }
}

/// An async function that builds a provider from `Arc`-wrapped dependencies.
///
/// The argument types *are* the dependency declaration: a factory can only receive what its
/// signature names, so there is no way to look up anything else (the "restricted resolver").
///
/// ```text
/// module.provide_with(|config: Arc<Config>, pool: Arc<Pool>| async move {
///     Ok(UserService::new(config, pool))
/// })
/// ```
pub trait IntoFactory<Args, T>: Send + 'static {
    /// Converts the function into a [`Factory`].
    fn into_factory(self) -> Factory;
}

macro_rules! impl_factory {
    ($($dep:ident),*) => {
        #[allow(non_snake_case, unused_mut, unused_variables)]
        impl<F, Fut, T, $($dep,)*> IntoFactory<($($dep,)*), T> for F
        where
            F: FnOnce($(Arc<$dep>),*) -> Fut + Send + 'static,
            Fut: Future<Output = Result<T>> + Send + 'static,
            T: Any + Send + Sync,
            $($dep: Any + Send + Sync,)*
        {
            fn into_factory(self) -> Factory {
                Factory {
                    deps: vec![$(Requirement::of::<$dep>()),*],
                    run: Box::new(move |deps: Vec<AnyArc>| {
                        Box::pin(async move {
                            let mut deps = deps.into_iter();
                            $(
                                let $dep = deps
                                    .next()
                                    .and_then(|value| value.downcast::<$dep>().ok())
                                    .ok_or_else(|| AppError::internal("factory dependency missing"))?;
                            )*
                            let value = self($($dep),*).await?;
                            Ok(Arc::new(value) as AnyArc)
                        })
                    }),
                }
            }
        }
    };
}

impl_factory!();
impl_factory!(A1);
impl_factory!(A1, A2);
impl_factory!(A1, A2, A3);
impl_factory!(A1, A2, A3, A4);
impl_factory!(A1, A2, A3, A4, A5);

pub(crate) enum Init {
    Value(AnyArc),
    Factory(BoxedFactory),
}

pub(crate) struct ProviderSpec {
    pub(crate) type_id: TypeId,
    pub(crate) label: &'static str,
    pub(crate) deps: Vec<Requirement>,
    pub(crate) init: Init,
    pub(crate) origin: Option<String>,
    pub(crate) source: &'static Location<'static>,
}

pub(crate) struct ShutdownSpec {
    pub(crate) type_id: TypeId,
    pub(crate) label: &'static str,
    pub(crate) hook: BoxedShutdown,
}

pub(crate) struct ExportSpec {
    pub(crate) type_id: TypeId,
    pub(crate) label: &'static str,
}

pub(crate) struct DocSpec {
    pub(crate) method: Method,
    /// Path relative to the owning module's prefix.
    pub(crate) path: String,
    pub(crate) doc: crate::doc::RouteDoc,
    pub(crate) source: &'static Location<'static>,
}

pub(crate) struct RouteSpec {
    pub(crate) method: Method,
    /// Path relative to the owning module's prefix.
    pub(crate) path: String,
    pub(crate) handler: BoxedHandler,
    pub(crate) handler_name: &'static str,
    pub(crate) source: &'static Location<'static>,
}

#[derive(Clone)]
pub(crate) struct PluginMeta {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) requires: Vec<Requirement>,
    pub(crate) provides: Vec<&'static str>,
    pub(crate) global: bool,
}

pub(crate) struct PluginDef {
    pub(crate) meta: PluginMeta,
    pub(crate) body: ModuleDef,
}

/// A module's declarations, before validation.
pub(crate) struct ModuleDef {
    pub(crate) name: String,
    pub(crate) prefix: String,
    pub(crate) routes: Vec<RouteSpec>,
    pub(crate) docs: Vec<DocSpec>,
    pub(crate) providers: Vec<ProviderSpec>,
    pub(crate) shutdowns: Vec<ShutdownSpec>,
    pub(crate) exports: Vec<ExportSpec>,
    pub(crate) children: Vec<ModuleDef>,
    pub(crate) hooks: HookSet,
    pub(crate) layers: Vec<LayerFn>,
    pub(crate) plugins: Vec<PluginMeta>,
    pub(crate) plugin_requirements: Vec<(String, Requirement)>,
    pub(crate) global_plugins: Vec<PluginDef>,
    pub(crate) errors: Vec<AppError>,
}

impl ModuleDef {
    pub(crate) fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            prefix: String::new(),
            routes: Vec::new(),
            docs: Vec::new(),
            providers: Vec::new(),
            shutdowns: Vec::new(),
            exports: Vec::new(),
            children: Vec::new(),
            hooks: HookSet::default(),
            layers: Vec::new(),
            plugins: Vec::new(),
            plugin_requirements: Vec::new(),
            global_plugins: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn invalid(&mut self, detail: String) {
        self.errors
            .push(AppError::from_code(&codes::INVALID_MODULE, detail));
    }

    pub(crate) fn set_prefix(&mut self, prefix: &str) {
        if prefix == "/" || prefix.is_empty() {
            self.prefix.clear();
            return;
        }
        if prefix.ends_with('/') {
            self.invalid(format!(
                "Module `{}` prefix `{prefix}` must not end with `/`.",
                self.name
            ));
            return;
        }
        match crate::router::validate_pattern(prefix) {
            Ok(info) if info.wildcard.is_none() => self.prefix = prefix.to_owned(),
            Ok(_) => self.invalid(format!(
                "Module `{}` prefix `{prefix}` must not contain a wildcard.",
                self.name
            )),
            Err(err) => self.errors.push(err),
        }
    }

    #[track_caller]
    pub(crate) fn add_route<H, T>(&mut self, method: Method, path: &str, handler: H)
    where
        H: Handler<T>,
        T: 'static,
    {
        self.routes.push(RouteSpec {
            method,
            path: path.to_owned(),
            handler: BoxedHandler::new(handler),
            handler_name: type_name::<H>(),
            source: Location::caller(),
        });
    }

    #[track_caller]
    pub(crate) fn add_doc(&mut self, method: Method, path: &str, doc: crate::doc::RouteDoc) {
        self.docs.push(DocSpec {
            method,
            path: path.to_owned(),
            doc,
            source: Location::caller(),
        });
    }

    #[track_caller]
    pub(crate) fn add_value<T: Any + Send + Sync>(&mut self, value: T) {
        self.providers.push(ProviderSpec {
            type_id: TypeId::of::<T>(),
            label: type_name::<T>(),
            deps: Vec::new(),
            init: Init::Value(Arc::new(value)),
            origin: None,
            source: Location::caller(),
        });
    }

    #[track_caller]
    pub(crate) fn add_value_arc<T: Any + Send + Sync>(&mut self, value: Arc<T>) {
        self.providers.push(ProviderSpec {
            type_id: TypeId::of::<T>(),
            label: type_name::<T>(),
            deps: Vec::new(),
            init: Init::Value(value),
            origin: None,
            source: Location::caller(),
        });
    }

    #[track_caller]
    pub(crate) fn add_factory<A, T, F>(&mut self, factory: F)
    where
        F: IntoFactory<A, T>,
        T: Any + Send + Sync,
    {
        let Factory { deps, run } = factory.into_factory();
        self.providers.push(ProviderSpec {
            type_id: TypeId::of::<T>(),
            label: type_name::<T>(),
            deps,
            init: Init::Factory(run),
            origin: None,
            source: Location::caller(),
        });
    }

    pub(crate) fn add_shutdown<T, F, Fut>(&mut self, hook: F)
    where
        T: Any + Send + Sync,
        F: FnOnce(Arc<T>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.shutdowns.push(ShutdownSpec {
            type_id: TypeId::of::<T>(),
            label: type_name::<T>(),
            hook: Box::new(move |value: AnyArc| -> BoxFuture<'static, ()> {
                match value.downcast::<T>() {
                    Ok(typed) => Box::pin(hook(typed)),
                    Err(_) => Box::pin(async {}),
                }
            }),
        });
    }

    pub(crate) fn add_layer<L, RB>(&mut self, layer: L)
    where
        L: Layer<RouteService> + Clone + Send + Sync + 'static,
        L::Service: Service<http::Request<HttpBody>, Response = http::Response<RB>>
            + Clone
            + Send
            + Sync
            + 'static,
        <L::Service as Service<http::Request<HttpBody>>>::Error: Into<BoxError>,
        <L::Service as Service<http::Request<HttpBody>>>::Future: Send + 'static,
        RB: Body<Data = Bytes> + Send + 'static,
        RB::Error: Into<BoxError>,
    {
        self.layers
            .push(Arc::new(move |inner: RouteService| -> RouteService {
                let service = layer
                    .clone()
                    .layer(inner)
                    .map_response(|response: http::Response<RB>| response.map(HttpBody::new))
                    .map_err(Into::into);
                BoxCloneSyncService::new(service)
            }));
    }

    /// Merges a plugin into this module (scoped here) or defers it to the root (global).
    pub(crate) fn merge_plugin(&mut self, plugin: PluginDef) {
        if plugin.meta.global {
            self.global_plugins.push(plugin);
        } else {
            self.merge_plugin_local(plugin);
        }
    }

    /// Merges a plugin into this module regardless of its `global` flag.
    pub(crate) fn merge_plugin_local(&mut self, plugin: PluginDef) {
        let PluginDef { mut meta, body } = plugin;
        meta.provides = body.providers.iter().map(|p| p.label).collect();
        for route in body.routes {
            self.routes.push(RouteSpec {
                path: join_path(&body.prefix, &route.path),
                ..route
            });
        }
        for doc in body.docs {
            self.docs.push(DocSpec {
                path: join_path(&body.prefix, &doc.path),
                ..doc
            });
        }
        for mut provider in body.providers {
            provider.origin = Some(meta.name.clone());
            self.providers.push(provider);
        }
        self.shutdowns.extend(body.shutdowns);
        self.hooks.extend(body.hooks);
        self.layers.extend(body.layers);
        self.global_plugins.extend(body.global_plugins);
        self.errors.extend(body.errors);
        for requirement in &meta.requires {
            self.plugin_requirements
                .push((meta.name.clone(), *requirement));
        }
        self.plugins.push(meta);
    }
}

/// Joins a module prefix and a route path. `/` under a prefix is the prefix itself.
pub(crate) fn join_path(prefix: &str, path: &str) -> String {
    if path == "/" {
        return if prefix.is_empty() {
            "/".to_owned()
        } else {
            prefix.to_owned()
        };
    }
    format!("{prefix}{path}")
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name != "root"
        && name.len() <= 64
        && matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Opaque target handed to [`Registration::register_into`].
pub struct RegistrationTarget<'a> {
    pub(crate) def: &'a mut ModuleDef,
}

/// Something `App::register` or `Module::register` can accept: a [`Module`] or a [`Plugin`].
pub trait Registration {
    /// Declares this value into `target`. Declaration only; no side effects.
    fn register_into(self, target: &mut RegistrationTarget<'_>);
}

macro_rules! shared_builder_methods {
    () => {
        /// Mounts the module's routes under `prefix` (for example `/users`; params are allowed).
        #[must_use]
        pub fn prefix(mut self, prefix: &str) -> Self {
            self.def.set_prefix(prefix);
            self
        }

        /// Adds a route for `method`; `path` is relative to the prefix (`/` is the prefix itself).
        #[must_use]
        #[track_caller]
        pub fn route<H, T>(mut self, method: Method, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.def.add_route(method, path, handler);
            self
        }

        /// Documents an already-declared route of this scope (`path` is relative to the prefix,
        /// exactly as passed to the route method). Unknown routes fail the build with `SWK-E016`.
        #[must_use]
        #[track_caller]
        pub fn document(mut self, method: Method, path: &str, doc: crate::doc::RouteDoc) -> Self {
            self.def.add_doc(method, path, doc);
            self
        }

        /// Adds a `GET` route.
        #[must_use]
        #[track_caller]
        pub fn get<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::GET, path, handler)
        }

        /// Adds a `POST` route.
        #[must_use]
        #[track_caller]
        pub fn post<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::POST, path, handler)
        }

        /// Adds a `PUT` route.
        #[must_use]
        #[track_caller]
        pub fn put<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::PUT, path, handler)
        }

        /// Adds a `PATCH` route.
        #[must_use]
        #[track_caller]
        pub fn patch<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::PATCH, path, handler)
        }

        /// Adds a `DELETE` route.
        #[must_use]
        #[track_caller]
        pub fn delete<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::DELETE, path, handler)
        }

        /// Adds an explicit `HEAD` route.
        #[must_use]
        #[track_caller]
        pub fn head<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::HEAD, path, handler)
        }

        /// Adds an explicit `OPTIONS` route.
        #[must_use]
        #[track_caller]
        pub fn options<H, T>(self, path: &str, handler: H) -> Self
        where
            H: Handler<T>,
            T: 'static,
        {
            self.route(Method::OPTIONS, path, handler)
        }

        /// Provides a ready value as a singleton, visible here and in descendants.
        #[must_use]
        #[track_caller]
        pub fn provide<T: Any + Send + Sync>(mut self, value: T) -> Self {
            self.def.add_value(value);
            self
        }

        /// Provides a singleton built by an async factory whose arguments declare its dependencies.
        #[must_use]
        #[track_caller]
        pub fn provide_with<A, T, F>(mut self, factory: F) -> Self
        where
            F: IntoFactory<A, T>,
            T: Any + Send + Sync,
        {
            self.def.add_factory::<A, T, F>(factory);
            self
        }

        /// Runs `hook` once at shutdown with the provider `T` registered in this same scope,
        /// in reverse initialisation order.
        #[must_use]
        pub fn on_shutdown<T, F, Fut>(mut self, hook: F) -> Self
        where
            T: Any + Send + Sync,
            F: FnOnce(Arc<T>) -> Fut + Send + 'static,
            Fut: Future<Output = ()> + Send + 'static,
        {
            self.def.add_shutdown::<T, F, Fut>(hook);
            self
        }

        /// Hook after routing, before extraction. See [`crate::hooks`] for the stage contract.
        #[must_use]
        pub fn on_request<F, Fut>(mut self, hook: F) -> Self
        where
            F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Flow>> + Send + 'static,
        {
            self.def.hooks.on_request.push(hooks::request_hook(hook));
            self
        }

        /// Hook before the body is read or parsed.
        #[must_use]
        pub fn pre_parsing<F, Fut>(mut self, hook: F) -> Self
        where
            F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Flow>> + Send + 'static,
        {
            self.def.hooks.pre_parsing.push(hooks::request_hook(hook));
            self
        }

        /// Hook after extraction, right before the handler.
        #[must_use]
        pub fn pre_handler<F, Fut>(mut self, hook: F) -> Self
        where
            F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Flow>> + Send + 'static,
        {
            self.def.hooks.pre_handler.push(hooks::request_hook(hook));
            self
        }

        /// Hook that may modify the response (including a rendered error) before it is written.
        #[must_use]
        pub fn on_send<F, Fut>(mut self, hook: F) -> Self
        where
            F: Fn(Response) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Response>> + Send + 'static,
        {
            self.def.hooks.on_send.push(hooks::send_hook(hook));
            self
        }

        /// Synchronous observer called exactly once per request with the final outcome.
        #[must_use]
        pub fn on_response<F>(mut self, observer: F) -> Self
        where
            F: Fn(&ResponseObservation) + Send + Sync + 'static,
        {
            self.def.hooks.on_response.push(Arc::new(observer));
            self
        }

        /// Wraps this scope's routes (hooks included) in a Tower layer. Layers added in an
        /// outer scope are outermost. Layer errors become sanitised problem responses:
        /// `tower` timeouts map to `504`, load shedding to `503`, anything else to `500`.
        #[must_use]
        pub fn layer<L, RB>(mut self, layer: L) -> Self
        where
            L: Layer<RouteService> + Clone + Send + Sync + 'static,
            L::Service: Service<http::Request<HttpBody>, Response = http::Response<RB>>
                + Clone
                + Send
                + Sync
                + 'static,
            <L::Service as Service<http::Request<HttpBody>>>::Error: Into<BoxError>,
            <L::Service as Service<http::Request<HttpBody>>>::Future: Send + 'static,
            RB: Body<Data = Bytes> + Send + 'static,
            RB::Error: Into<BoxError>,
        {
            self.def.add_layer::<L, RB>(layer);
            self
        }
    };
}

/// A unit of the application: a prefix, routes, providers, exports, hooks and child modules.
///
/// Scoping: providers and hooks are visible in the module and its descendants; a child's
/// providers are invisible to siblings and the parent unless the child [`Module::export`]s them.
pub struct Module {
    pub(crate) def: ModuleDef,
}

impl Module {
    /// A new module. The name must be `[A-Za-z][A-Za-z0-9_-]*` and unique among its siblings.
    #[must_use]
    pub fn new(name: &str) -> Self {
        let mut def = ModuleDef::new(name);
        if !valid_name(name) {
            def.invalid(format!(
                "Module name `{name}` is invalid (use letters, digits, `_` or `-`, starting with a letter, at most 64 characters)."
            ));
        }
        Self { def }
    }

    shared_builder_methods!();

    /// Makes provider `T` (provided here or exported by a child) visible to the parent scope.
    #[must_use]
    pub fn export<T: Any + Send + Sync>(mut self) -> Self {
        self.def.exports.push(ExportSpec {
            type_id: TypeId::of::<T>(),
            label: type_name::<T>(),
        });
        self
    }

    /// Registers a child module or a plugin scoped to this module.
    #[must_use]
    pub fn register(mut self, child: impl Registration) -> Self {
        child.register_into(&mut RegistrationTarget { def: &mut self.def });
        self
    }
}

impl Registration for Module {
    fn register_into(self, target: &mut RegistrationTarget<'_>) {
        if target.def.children.iter().any(|c| c.name == self.def.name) {
            target.def.errors.push(AppError::from_code(
                &codes::DUPLICATE_MODULE,
                format!(
                    "Module `{}` is registered twice under `{}`.",
                    self.def.name,
                    if target.def.name.is_empty() {
                        "root"
                    } else {
                        &target.def.name
                    }
                ),
            ));
            return;
        }
        target.def.children.push(self.def);
    }
}

/// A named, versioned unit that declares what it requires and provides.
///
/// A plugin is scoped to the module it is registered in (its providers, routes and hooks
/// behave as if declared there) unless [`Plugin::global`] makes it root-scoped explicitly.
/// Registration only declares; `setup` is the async provider factory, run during `App::build`.
pub struct Plugin {
    pub(crate) def: ModuleDef,
    pub(crate) meta: PluginMeta,
}

impl Plugin {
    /// A new plugin with a name (same rules as module names) and a version string.
    #[must_use]
    pub fn new(name: &str, version: &str) -> Self {
        let mut def = ModuleDef::new(name);
        if !valid_name(name) {
            def.invalid(format!("Plugin name `{name}` is invalid."));
        }
        Self {
            def,
            meta: PluginMeta {
                name: name.to_owned(),
                version: version.to_owned(),
                requires: Vec::new(),
                provides: Vec::new(),
                global: false,
            },
        }
    }

    shared_builder_methods!();

    /// Declares a capability (provider type) this plugin needs; it must be visible where the
    /// plugin is registered, or `App::build` fails before listening.
    #[must_use]
    pub fn requires<T: Any + Send + Sync>(mut self) -> Self {
        self.meta.requires.push(Requirement::of::<T>());
        self
    }

    /// Makes the plugin root-scoped: its providers, hooks and layers apply app-wide.
    #[must_use]
    pub fn global(mut self) -> Self {
        self.meta.global = true;
        self
    }
}

impl Registration for Plugin {
    fn register_into(self, target: &mut RegistrationTarget<'_>) {
        let Self { def, meta } = self;
        target.def.merge_plugin(PluginDef { meta, body: def });
    }
}
