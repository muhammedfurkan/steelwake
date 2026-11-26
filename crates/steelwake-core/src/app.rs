//! The [`App`] startup builder and the built [`RunningApp`].
//!
//! `App` is a mutable declaration builder. `describe` validates the declarations and returns the
//! descriptor graph without running any provider code; `build` validates, then initialises
//! providers in dependency order and freezes everything into an immutable [`RunningApp`].

use std::any::{Any, TypeId};
use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use bytes::Bytes;
use http::Method;
use http_body::Body;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use tower::util::BoxCloneSyncService;
use tower_layer::Layer;
use tower_service::Service;

use crate::body::HttpBody;
use crate::codes;
use crate::config::ServerConfig;
use crate::describe::AppDescriptor;
use crate::error::{AppError, BoxError, Result};
use crate::handler::Handler;
use crate::hooks::{Flow, HookRequest, ResponseObservation, StageHooks};
use crate::module::{IntoFactory, ModuleDef, Registration, RegistrationTarget, RouteService};
use crate::plan::{Lifecycle, Plan, initialize, plan};
use crate::response::Response;
use crate::router::{Route, RouteCore, RouteDef, Router, validate_pattern};
use crate::scope::Scope;
use crate::service::{AppService, PipelineService};

/// Mutable startup builder. Registration returns `Result` so mistakes surface at the call site;
/// [`App::build`] validates the whole graph and freezes it.
///
/// After any method returns an error, discard the `App`: the failed declaration may be partly applied.
pub struct App {
    config: ServerConfig,
    root: ModuleDef,
    seen_routes: HashSet<(Method, String)>,
    seen_providers: HashSet<TypeId>,
    openapi: Option<OpenApiEndpoint>,
    outer: Vec<crate::service::OuterLayerFn>,
}

struct OpenApiEndpoint {
    path: String,
    options: crate::openapi::OpenApiOptions,
    allow_in_production: bool,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("routes", &self.root.routes.len())
            .field("modules", &self.root.children.len())
            .finish_non_exhaustive()
    }
}

impl App {
    /// A new app with default limits.
    pub fn new() -> Self {
        Self::with_config(ServerConfig::default())
    }

    /// A new app with explicit configuration (validated at build).
    pub fn with_config(config: ServerConfig) -> Self {
        Self {
            config,
            root: ModuleDef::new("root"),
            seen_routes: HashSet::new(),
            seen_providers: HashSet::new(),
            openapi: None,
            outer: Vec::new(),
        }
    }

    /// Serves the generated `OpenAPI` document at `GET path`, built once from the frozen descriptor.
    ///
    /// **Disabled when `ServerConfig::production` is true** unless `allow_in_production` is set:
    /// the route is then simply not registered (a request gets the normal 404).
    pub fn openapi(
        &mut self,
        path: &str,
        options: crate::openapi::OpenApiOptions,
        allow_in_production: bool,
    ) -> &mut Self {
        self.openapi = Some(OpenApiEndpoint {
            path: path.to_owned(),
            options,
            allow_in_production,
        });
        self
    }

    /// Mutable access to the configuration.
    pub fn config_mut(&mut self) -> &mut ServerConfig {
        &mut self.config
    }

    /// Registers a handler for `method` and `path` in the root scope.
    ///
    /// Fails immediately on an invalid pattern or a duplicate method/path. Ambiguity between
    /// different patterns, and collisions with module routes, are reported by [`App::build`].
    ///
    /// # Errors
    ///
    /// Returns an error with code `INVALID_ROUTE_PATH` if `path` is not a valid route pattern,
    /// or `DUPLICATE_ROUTE` if the same method and path pair was already registered in the root scope.
    #[track_caller]
    pub fn route<H, T>(&mut self, method: Method, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        validate_pattern(path)?;
        if !self.seen_routes.insert((method.clone(), path.to_owned())) {
            return Err(AppError::from_code(
                &codes::DUPLICATE_ROUTE,
                format!("Route `{method} {path}` is registered twice."),
            ));
        }
        self.root.add_route(method, path, handler);
        Ok(self)
    }

    /// Registers a `GET` handler (also answers `HEAD` unless `HEAD` is registered).
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn get<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::GET, path, handler)
    }

    /// Registers a `POST` handler.
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn post<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::POST, path, handler)
    }

    /// Registers a `PUT` handler.
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn put<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::PUT, path, handler)
    }

    /// Registers a `PATCH` handler.
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn patch<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::PATCH, path, handler)
    }

    /// Registers a `DELETE` handler.
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn delete<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::DELETE, path, handler)
    }

    /// Registers an explicit `HEAD` handler, overriding the `GET` fallback.
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn head<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::HEAD, path, handler)
    }

    /// Registers an explicit `OPTIONS` handler, overriding automatic `OPTIONS`.
    ///
    /// # Errors
    ///
    /// As [`App::route`]: an invalid pattern or a method and path pair that is already registered.
    #[track_caller]
    pub fn options<H, T>(&mut self, path: &str, handler: H) -> Result<&mut Self>
    where
        H: Handler<T>,
        T: 'static,
    {
        self.route(Method::OPTIONS, path, handler)
    }

    fn claim_provider(&mut self, type_id: TypeId, label: &'static str) -> Result<()> {
        if self.seen_providers.insert(type_id) {
            return Ok(());
        }
        Err(AppError::from_code(
            &codes::DUPLICATE_PROVIDER,
            format!("Provider `{label}` is already registered."),
        ))
    }

    /// Registers a root-scope singleton, retrievable as `Service<T>`/`State<T>` anywhere.
    ///
    /// Registering the same type twice is an error; nothing is silently replaced.
    ///
    /// # Errors
    ///
    /// Returns a `DUPLICATE_PROVIDER` error if a provider of type `T` is already registered in the root scope.
    #[track_caller]
    pub fn provide<T: Any + Send + Sync>(&mut self, value: T) -> Result<&mut Self> {
        self.claim_provider(TypeId::of::<T>(), std::any::type_name::<T>())?;
        self.root.add_value(value);
        Ok(self)
    }

    /// Like [`App::provide`], for a value that is already shared (for example with a test).
    ///
    /// # Errors
    ///
    /// Returns a `DUPLICATE_PROVIDER` error if a provider of type `T` is already registered in the root scope.
    #[track_caller]
    pub fn provide_arc<T: Any + Send + Sync>(&mut self, value: Arc<T>) -> Result<&mut Self> {
        self.claim_provider(TypeId::of::<T>(), std::any::type_name::<T>())?;
        self.root.add_value_arc(value);
        Ok(self)
    }

    /// Registers a root-scope singleton built by an async factory; its arguments declare its dependencies.
    ///
    /// # Errors
    ///
    /// Returns a `DUPLICATE_PROVIDER` error if a provider of type `T` is already registered in the root scope.
    #[track_caller]
    pub fn provide_with<A, T, F>(&mut self, factory: F) -> Result<&mut Self>
    where
        F: IntoFactory<A, T>,
        T: Any + Send + Sync,
    {
        self.claim_provider(TypeId::of::<T>(), std::any::type_name::<T>())?;
        self.root.add_factory::<A, T, F>(factory);
        Ok(self)
    }

    /// Runs `hook` once at shutdown with the root-scope provider `T`, in reverse initialisation order.
    pub fn on_shutdown<T, F, Fut>(&mut self, hook: F) -> &mut Self
    where
        T: Any + Send + Sync,
        F: FnOnce(Arc<T>) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        self.root.add_shutdown::<T, F, Fut>(hook);
        self
    }

    /// Documents an already-registered root route. See [`crate::RouteDoc`].
    #[track_caller]
    pub fn document(&mut self, method: Method, path: &str, doc: crate::doc::RouteDoc) -> &mut Self {
        self.root.add_doc(method, path, doc);
        self
    }

    /// App-wide hook after routing, before extraction. See [`crate::hooks`].
    pub fn on_request<F, Fut>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Flow>> + Send + 'static,
    {
        self.root
            .hooks
            .on_request
            .push(crate::hooks::request_hook(hook));
        self
    }

    /// App-wide hook before the body is read or parsed.
    pub fn pre_parsing<F, Fut>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Flow>> + Send + 'static,
    {
        self.root
            .hooks
            .pre_parsing
            .push(crate::hooks::request_hook(hook));
        self
    }

    /// App-wide hook after extraction, right before the handler.
    pub fn pre_handler<F, Fut>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(HookRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Flow>> + Send + 'static,
    {
        self.root
            .hooks
            .pre_handler
            .push(crate::hooks::request_hook(hook));
        self
    }

    /// App-wide hook that may modify the response before it is written.
    pub fn on_send<F, Fut>(&mut self, hook: F) -> &mut Self
    where
        F: Fn(Response) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.root.hooks.on_send.push(crate::hooks::send_hook(hook));
        self
    }

    /// App-wide synchronous observer called exactly once per request (also for unmatched routes).
    pub fn on_response<F>(&mut self, observer: F) -> &mut Self
    where
        F: Fn(&ResponseObservation) + Send + Sync + 'static,
    {
        self.root.hooks.on_response.push(Arc::new(observer));
        self
    }

    /// Wraps every route in a Tower layer (outermost). See [`crate::Module::layer`] for error mapping.
    pub fn layer<L, RB>(&mut self, layer: L) -> &mut Self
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
        self.root.add_layer::<L, RB>(layer);
        self
    }

    /// Wraps the **whole** application in a Tower layer: it sees every request before routing and every
    /// response, including `404`, `405`, automatic `OPTIONS` and overload answers, which route layers
    /// and hooks never see. The first layer added is outermost. Use it for cross-cutting HTTP policy
    /// that must also answer unrouted requests (CORS preflight, trusted-proxy normalisation, CSRF).
    ///
    /// The wrapped service never fails (`Error = Infallible`): a layer turns its own failures into responses.
    pub fn outer_layer<L>(&mut self, layer: L) -> &mut Self
    where
        L: Layer<crate::service::OuterService> + Clone + Send + Sync + 'static,
        L::Service: Service<
                http::Request<HttpBody>,
                Response = http::Response<HttpBody>,
                Error = std::convert::Infallible,
            > + Clone
            + Send
            + Sync
            + 'static,
        <L::Service as Service<http::Request<HttpBody>>>::Future: Send + 'static,
    {
        self.outer.push(Arc::new(move |inner| {
            tower::util::BoxCloneSyncService::new(layer.clone().layer(inner))
        }));
        self
    }

    /// Registers a [`crate::Module`] (a child of the root) or a [`crate::Plugin`] (scoped to the root).
    ///
    /// Declaration problems in the registered item (bad name or prefix, duplicate module) are
    /// returned here; graph problems (missing providers, conflicts, cycles) at build.
    ///
    /// # Errors
    ///
    /// Returns the summarised declaration errors of the registered item, such as an invalid module name
    /// or prefix or a duplicate module name under the same parent.
    pub fn register(&mut self, item: impl Registration) -> Result<&mut Self> {
        item.register_into(&mut RegistrationTarget {
            def: &mut self.root,
        });
        let mut problems = Vec::new();
        crate::plan::peek_errors(&self.root, &mut problems);
        if problems.is_empty() {
            return Ok(self);
        }
        Err(crate::plan::summarise(&problems))
    }

    /// Validates everything and returns the descriptor graph. No provider factory runs, nothing
    /// is bound; safe to call on untrusted projects as far as *this* call goes (user `main`
    /// code that builds the `App` is still user code).
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration fails validation (`INVALID_CONFIG`), the module and provider
    /// graph is invalid (missing or conflicting providers, cycles, bad exports and so on), or the route
    /// table is invalid (bad patterns, duplicates, ambiguity, invalid route documentation).
    pub fn describe(self) -> Result<AppDescriptor> {
        self.config.validate()?;
        let plan = plan(self.root)?;
        // Validate route patterns and collisions against the real router, with empty scopes.
        let scopes: Vec<Arc<Scope>> = plan
            .modules
            .iter()
            .map(|_| Arc::new(Scope::default()))
            .collect();
        compile_routes(&plan, &scopes, &Arc::new(self.config), false)?;
        Ok(plan.descriptor)
    }

    /// Validates, initialises providers in dependency order and freezes the app.
    ///
    /// Nothing is bound. If a factory fails, already-initialised providers are shut down in
    /// reverse order and the error is returned. Dropping this future mid-way rolls back too.
    ///
    /// # Errors
    ///
    /// Returns an error if the configuration fails validation, the module and provider graph or the route
    /// table is invalid, or a provider factory fails (`PROVIDER_INIT_FAILED`). Route problems are reported
    /// before any factory runs.
    pub async fn build(self) -> Result<RunningApp> {
        self.config.validate()?;
        let config = Arc::new(self.config);
        let mut plan = plan(self.root)?;
        if let Some(endpoint) = &self.openapi {
            if !config.production || endpoint.allow_in_production {
                let document = std::sync::Arc::new(crate::openapi::generate(
                    &plan.descriptor,
                    &endpoint.options,
                ));
                plan.routes.push(crate::plan::PlanRoute {
                    module: 0,
                    method: Method::GET,
                    path: endpoint.path.clone(),
                    handler: crate::handler::BoxedHandler::new(move || {
                        let document = std::sync::Arc::clone(&document);
                        async move { crate::response::Response::json(&*document) }
                    }),
                    handler_name: "steelwake::openapi",
                    source: std::panic::Location::caller(),
                });
            }
        }

        // Fail on route problems before any resource is initialised.
        let placeholder: Vec<Arc<Scope>> = plan
            .modules
            .iter()
            .map(|_| Arc::new(Scope::default()))
            .collect();
        compile_routes(&plan, &placeholder, &config, false)?;

        let (values, mut lifecycle) = initialize(&mut plan, config.shutdown_deadline).await?;
        let scopes: Vec<Arc<Scope>> = plan
            .visible
            .iter()
            .map(|visible| {
                Arc::new(Scope::new(
                    visible
                        .iter()
                        .map(|(ty, &node)| (*ty, Arc::clone(&values[node])))
                        .collect(),
                ))
            })
            .collect();

        let (router, root_hooks) = match compile_routes(&plan, &scopes, &config, true) {
            Ok(compiled) => compiled,
            Err(error) => {
                lifecycle.shutdown_all(config.shutdown_deadline).await;
                return Err(error);
            }
        };
        Ok(RunningApp {
            service: AppService::new(router, (*config).clone(), root_hooks).with_outer(&self.outer),
            shutdown: CancellationToken::new(),
            lifecycle: Arc::new(Mutex::new(Some(lifecycle))),
            descriptor: Arc::new(plan.descriptor),
        })
    }
}

/// Compiles routes into a router. `with_layers` builds the Tower stacks; a dry run skips them.
fn compile_routes(
    plan: &Plan,
    scopes: &[Arc<Scope>],
    config: &Arc<ServerConfig>,
    with_layers: bool,
) -> Result<(Router, StageHooks)> {
    let chain = |module: usize| -> Vec<usize> {
        let mut chain = vec![module];
        let mut current = module;
        while let Some(parent) = plan.modules[current].parent {
            chain.push(parent);
            current = parent;
        }
        chain.reverse();
        chain
    };
    let hooks: Vec<Arc<StageHooks>> = (0..plan.modules.len())
        .map(|m| {
            Arc::new(StageHooks::flatten(
                chain(m).iter().map(|&i| &plan.modules[i].hooks),
            ))
        })
        .collect();

    let mut defs = Vec::with_capacity(plan.routes.len());
    for route in &plan.routes {
        let core = Arc::new(RouteCore {
            handler: route.handler.clone(),
            hooks: Arc::clone(&hooks[route.module]),
            scope: Arc::clone(&scopes[route.module]),
            config: Arc::clone(config),
        });
        let layers: Vec<_> = chain(route.module)
            .iter()
            .flat_map(|&i| plan.modules[i].layers.iter().cloned())
            .collect();
        let layered: Option<RouteService> = if with_layers && !layers.is_empty() {
            let mut service: RouteService = BoxCloneSyncService::new(PipelineService {
                core: Arc::clone(&core),
                config: Arc::clone(config),
            });
            // The first (root-most) layer must end up outermost, so wrap leaf-most first.
            for layer in layers.iter().rev() {
                service = layer(service);
            }
            Some(service)
        } else {
            None
        };
        defs.push(RouteDef {
            method: route.method.clone(),
            pattern: route.path.clone(),
            route: Arc::new(Route { core, layered }),
        });
    }
    let root_hooks = StageHooks::flatten(std::iter::once(&plan.modules[0].hooks));
    Ok((Router::build(defs)?, root_hooks))
}

/// A built application: a frozen service, its descriptor and a shutdown signal.
///
/// Cheap to clone; clones share the same service, lifecycle and shutdown signal, so one clone can
/// `serve` while another calls [`RunningApp::shutdown`].
#[derive(Clone)]
pub struct RunningApp {
    pub(crate) service: AppService,
    pub(crate) shutdown: CancellationToken,
    lifecycle: Arc<Mutex<Option<Lifecycle>>>,
    descriptor: Arc<AppDescriptor>,
}

impl std::fmt::Debug for RunningApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningApp")
            .field("shutting_down", &self.shutdown.is_cancelled())
            .finish_non_exhaustive()
    }
}

impl RunningApp {
    /// The frozen Tower service. In-process callers (the test client) use this same service as
    /// the network server.
    pub fn service(&self) -> AppService {
        self.service.clone()
    }

    /// The descriptor graph of what was declared and built.
    pub fn descriptor(&self) -> &AppDescriptor {
        &self.descriptor
    }

    /// Signals graceful shutdown: stop accepting, drain, then release the port.
    pub fn shutdown(&self) {
        self.shutdown.cancel();
    }

    /// Whether shutdown has been signalled.
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.is_cancelled()
    }

    /// Runs provider shutdown hooks once, in reverse initialisation order, each bounded by
    /// `shutdown_deadline`. Idempotent. `serve` calls this after draining; in-process users
    /// (tests) call it explicitly.
    pub async fn close(&self) {
        let lifecycle = self.lifecycle.lock().await.take();
        if let Some(mut lifecycle) = lifecycle {
            lifecycle
                .shutdown_all(self.service.config().shutdown_deadline)
                .await;
        }
    }
}
