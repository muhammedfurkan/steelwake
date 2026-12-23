# Modules, providers and hooks

A **module** groups routes under a prefix and owns *providers* (services). Providers are declared with a factory whose
argument types are its dependencies (there is no way to look anything else up), so a missing dependency or a cycle is
reported by `build` *before* the server listens (`SWK-E0xx`, see `docs/errors.md`).

```rust
use std::sync::Arc;
use steelwake::prelude::*;

struct Config {
    greeting: &'static str,
}

struct Greeter {
    config: Arc<Config>,
}

async fn greet(Service(greeter): Service<Greeter>) -> String {
    greeter.config.greeting.to_owned()
}

# async fn run() -> Result<()> {
let greetings = Module::new("greetings")
    .prefix("/greetings")
    .provide(Config { greeting: "hello" })
    .provide_with(|config: Arc<Config>| async move { Ok(Greeter { config }) })
    .get("/", greet);

let mut app = App::new();
app.register(greetings)?;
let _running = app.build().await?;
# Ok(())
# }
```

* **Scoping:** a provider is visible to the module that declares it and its children; siblings are isolated unless the
  provider is exported. Duplicate exports, a missing dependency and a cycle fail at `build`.
* **Startup and shutdown:** factories run in dependency order; if one fails, the ones that started are rolled back in
  reverse order; on shutdown tracked tasks drain (or are cancelled after the deadline) and the port is released.
* **Hooks** (`on_request`, `pre_parsing`, response observers) run in a documented order, can short-circuit, and see the
  response exactly once, including streamed responses that abort. Authentication (`steelwake-auth`) is installed as hooks
  and **denies by default** any route that declares no access rule. The same crate has hooks for rate limits (`RateLimiter`) and
  token revocation (`install_with_revocations`).
* **Tower layers** can wrap a module's routes (`outer_layer` for the whole app).

## Adapters

Adapters are separate crates that register providers: `steelwake-postgres`, `steelwake-redis`, `steelwake-auth`, `steelwake-realtime`
(WebSocket/SSE), `steelwake-telemetry`, `steelwake-queue`, `steelwake-storage`, `steelwake-email`, `steelwake-oidc`. Each validates its
configuration and has an `install` function that registers its providers; the arguments differ per adapter (`steelwake-telemetry` has a method,
`Telemetry::install`), so check the crate's documentation. PostgreSQL and Redis **connect during `build`**, so an unreachable server stops the start
(`SWK-E009`) instead of failing the first request. See
`../feature-matrix.md` for what was verified against which real service.
