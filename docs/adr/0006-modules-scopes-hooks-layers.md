# ADR 0006 — Modules, scoped providers, plugins, hooks and Tower layers

Status: accepted

## Decision
* **One declarative tree.** `App` is the root module. `Module` and `Plugin` implement `Registration`
  and are *declarations only*: nothing runs until `App::build`. `App::describe` validates the same
  declarations and returns an `AppDescriptor` without running any factory or opening a socket.
* **Scopes.** A provider is visible in its module and descendants. A child's providers are invisible
  to siblings and the parent unless the child `export::<T>()`s them (re-export through an
  intermediate module is allowed). Shadowing an inherited or exported type is an error
  (`SWK-E011`), as is exporting a type the module does not provide (`SWK-E014`) and two exports of
  one type (`SWK-E011`). Missing providers (`SWK-E006`) name the route/factory/plugin and the module.
* **Factories.** `provide_with(|a: Arc<A>, b: Arc<B>| async { Ok(T) })`: the argument types are the
  dependency declaration (arity 0–5). Init order is a stable topological order (registration order
  breaks ties); cycles fail with the full chain (`SWK-E012`); a failing factory is `SWK-E009` and its
  text stays internal (never in the response/detail).
* **Rollback.** Only providers that actually started are shut down, newest first, when a later one
  fails or when the build future is dropped mid-initialisation (`InitGuard`). Shutdown hooks
  (`on_shutdown::<T>`) run once, in reverse init order, each bounded by the shutdown deadline; a stuck
  hook is abandoned, not awaited forever. `RunningApp::close` is idempotent.
* **Plugins** are scoped to the registering container by default; `.global()` makes them root-scoped.
  `requires::<T>()` is checked before listen. Descriptors record plugin id/version/requires/provides.
* **Hooks.** Stages: `on_request` → (parts extractors) → `pre_parsing` → (body) → `pre_handler` →
  handler → `on_send` → `on_response`. Forward hooks run root→leaf in insertion order; `on_send` and
  `on_response` run in exact reverse. A forward hook returning `Flow::Respond` or an error
  short-circuits; the error is rendered as problem+json and the unwind hooks still run. A hook owns the
  request (`HookRequest::proceed/respond`), so continuing twice is impossible by construction.
  Unmatched routes run only the root unwind hooks. `on_response` observes exactly once per request:
  `Completed` when the body ends, `Aborted` if it is dropped or the request is cancelled
  (`status: None` if no response existed yet). `pre_validation`/`pre_serialization` are *not exposed*
  until the schema phase rather than shipped as no-ops.
* **Tower layers.** `layer()` on `App`/`Module`/`Plugin` wraps a scope's routes (hooks included);
  outer scopes are outermost. Layer errors become sanitised problem responses: `tower` timeout → 504,
  load shed → 503, anything else → 500. `AppService` stays `Infallible` and composes under an
  external `ServiceBuilder`.

## Public contract changes (relative to ADR 0004)
* `Registry` → `Scope` (+ `Requirement`); `State<T>` is a view over the same scope as `Service<T>`.
* `FromRequest::from_request` takes `&mut Context` (hooks may replace the head); `const TAKES_CONTEXT`.
* `Handler::call(self, ctx, hooks: Stages)`; `Stages` is opaque so hook internals stay private.
* Error codes `SWK-E009`–`SWK-E015` added to the registry.
* `uuid` rejected (MSRV 1.89); unchanged from ADR 0001.

## Consequences
Hooks that need providers currently capture them at registration; a hook-side `Scope` accessor is
deferred (the `scope` field exists on `RequestHead` but is not a public API yet).
