# Migrating from Axum

Steelwake sits on the same foundations (Hyper, Tokio, Tower), so the mental model transfers; the differences are *declaration
first* and *no hidden state*.

| Axum | Steelwake |
|---|---|
| `Router::new().route("/users/:id", get(h))` (0.7) / `"/users/{id}"` (0.8) | `app.get("/users/{id}", h)?` (registration returns a `Result`; a bad or duplicate route is `SWK-E001/E002/E003`) |
| `State<AppState>` with a hand-built struct | typed providers: `Service<T>` in a handler, declared with `provide`/`provide_with` (dependencies are the factory's argument types) |
| `.nest("/api", router)` | `Module::new("api").prefix("/api")` with `register` |
| `.layer(...)` (Tower) | `module.layer(...)` / `app.outer_layer(...)`; or hooks (`on_request`, `pre_parsing`) for short-circuiting logic |
| `Json<T>` extractor, `Path<T>`, `Query<T>` | the same names; `Body<T>` is the JSON body with Steelwake's limits and error mapping |
| `IntoResponse` | `IntoResponse` (`String`, `&str`, `Json<T>`, `(StatusCode, Json<T>)`, `Response`, `Result<_, AppError>`) |
| `axum::serve(listener, app)` | `app.listen(3000).await` (graceful shutdown, limits and timeouts included) |
| tower-http `TraceLayer`, `CorsLayer`, `RequestIdLayer` | `steelwake-telemetry`, `steelwake-auth::CorsLayer`, request IDs are built in |

```rust,ignore
// Axum 0.8
let app = Router::new()
    .route("/users/{id}", get(show))
    .with_state(state);
let listener = tokio::net::TcpListener::bind("0.0.0.0:3000").await?;
axum::serve(listener, app).await?;
```

```rust,no_run
// Steelwake
use steelwake::prelude::*;

async fn show(Path(id): Path<u64>) -> String {
    format!("user {id}")
}

# async fn run() -> Result<()> {
let mut app = App::new();
app.get("/users/{id}", show)?;
app.listen(3000).await
# }
```

## Things that differ and may surprise you
* Errors are `AppError` with a stable code and RFC 9457 `problem+json` bodies; internal causes are not exposed unless you opt in.
* A route with a typed path parameter that does not parse is a `400` without echoing the input (Axum's default is a plain-text rejection).
* `/users` and `/users/` are **different** paths (no implicit redirect). `HEAD` falls back to `GET`, `OPTIONS` is automatic.
* Limits (body, headers, timeouts, connections, load shedding) are on by default and configured through `ServerConfig`.
* There is no equivalent of Axum's `Extension` for ad-hoc values: add a provider.
* Measured throughput on one machine is in `benchmarks/` (raw data, caveats); do not read it as a promise.
