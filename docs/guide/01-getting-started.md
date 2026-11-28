# Getting started

> Steelwake is a **0.1 developer preview, not a production framework**: the API can change between 0.x releases, the name has had only a desk review ([ADR 0026](../adr/0026-rename-to-steelwake.md)), and no human or third-party security audit has taken place ([threat model](../threat-model.md)).

## A first service

```rust,no_run
use steelwake::prelude::*;

async fn get_user(ctx: Context) -> Result<Response> {
    let id = ctx.param::<u64>("id")?;
    Response::json(&serde_json::json!({ "id": id }))
}

# async fn run() -> Result<()> {
let mut app = App::new();
app.get("/", || async { "Hello World" })?;
app.get("/users/{id}", get_user)?;
app.listen(3000).await
# }
```

Everything is *declared* first and only started by `build`/`listen`: no provider factory runs, nothing binds a port and no
file is opened until then. `App::describe` validates the same declarations without running any provider code (that is what
`steelwake check`, `steelwake routes` and the manifest use).

## Choosing a runtime layout

`listen` serves connections on the ambient Tokio runtime, whose workers steal work from each other. That suits mixed
workloads and a few very busy connections. For a CPU-bound server with many connections, `listen_thread_per_core` serves
them on dedicated threads instead: each runs its own single-threaded runtime, connections are dealt out round robin and never
move, so there is no work stealing and no cross-core wake-up.

```rust,no_run
use steelwake::prelude::*;

# async fn run() -> Result<()> {
let mut app = App::new();
app.get("/", || async { "Hello World" })?;
app.listen_thread_per_core(3000, 4).await
# }
```

Handlers must not block a worker thread (that is the usual rule, with less slack: a blocked worker stalls its share of the
connections). Lifecycle hooks and providers keep running on the caller's runtime, and shutdown behaves exactly as for `listen`.
The benchmark in `docs/benchmarks.md` shows what it costs and saves.

## Typed handlers

Handlers are async functions whose arguments say what they need.

```rust
use serde::{Deserialize, Serialize};
use steelwake::prelude::*;

#[derive(Deserialize)]
struct Page {
    limit: Option<u32>,
}

#[derive(Serialize)]
struct User {
    id: u64,
    name: String,
}

#[derive(Deserialize)]
struct NewUser {
    name: String,
}

async fn list(Query(page): Query<Page>) -> Json<Vec<User>> {
    let _ = page.limit;
    Json(vec![])
}

async fn show(Path(id): Path<u64>) -> Result<Json<User>> {
    if id == 0 {
        return Err(AppError::not_found("no such user"));
    }
    Ok(Json(User { id, name: "Ada".into() }))
}

async fn create(Body(input): Body<NewUser>) -> Result<(StatusCode, Json<User>)> {
    if input.name.trim().is_empty() {
        return Err(AppError::unprocessable("name must not be empty"));
    }
    Ok((StatusCode::CREATED, Json(User { id: 1, name: input.name })))
}

# async fn run() -> Result<()> {
let mut app = App::new();
app.get("/users", list)?;
app.get("/users/{id}", show)?;
app.post("/users", create)?;
let _running = app.build().await?;
# Ok(())
# }
```

* A path parameter that does not parse (`/users/abc` for a `u64`) is a `400` that does not echo the input; a malformed
  or non-matching JSON body is `400`/`422`; both are RFC 9457 `application/problem+json` (see `docs/errors.md`).
* Route precedence is static, then `{param}`, then `{*wildcard}`; `/users` and `/users/` are different paths; an unknown
  path is `404`, a known path with another method is `405` with a deterministic `Allow` header; `HEAD` falls back to
  `GET`; `OPTIONS` is automatic for matched routes.
* Limits are on by default: body size (declared and chunked), header size and read timeout, handler deadline, connection
  count and load shedding. They are fields of `ServerConfig`.

## Testing without a socket (or with one)

`steelwake-testing` runs requests through the *same* service path as the server, in process, or over a real socket:

```rust
use steelwake::prelude::*;
use steelwake_testing::TestClient;

# async fn run() -> Result<()> {
let mut app = App::new();
app.get("/", || async { "Hello World" })?;
let running = app.build().await?;
let client = TestClient::new(&running);
let response = client.get("/").send().await.unwrap();
assert_eq!(response.text(), "Hello World");
# Ok(())
# }
```

## Next
`02-modules-and-services.md` (modules, scopes, providers, hooks), `03-schema-and-openapi.md` (validation, OpenAPI, SDK),
`04-cli-and-mcp.md`, `../feature-matrix.md`, `../errors.md`, and the migration guides in `../migration/`.
