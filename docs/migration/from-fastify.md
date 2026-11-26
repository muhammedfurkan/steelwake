# Migrating from Fastify

| Fastify | Steelwake |
|---|---|
| `fastify.register(plugin, { prefix: '/api' })` | `Module::new("api").prefix("/api")` + `app.register(module)?` |
| encapsulation (a plugin's decorators are invisible to siblings) | module scoping: providers are visible to the module and its children; siblings only via exports |
| `fastify.decorate('db', db)` | `module.provide(Db::new())` / `provide_with(...)`; handlers ask for `Service<Db>` |
| hooks `onRequest`, `preParsing`, `onResponse` | `module.on_request(...)`, `pre_parsing`, response observers (order is documented and tested) |
| JSON schema on routes (`schema: { body, response }`) | `#[derive(Schema, Validate)]` on Rust types: one description for validation *and* OpenAPI |
| `reply.code(201).send(obj)` | `Ok((StatusCode::CREATED, Json(obj)))` |
| error handler | `AppError` + problem+json; panics become sanitised 500s |
| `fastify.inject()` | `steelwake_testing::TestClient` (same service path as the server; `TestServer` for a real socket) |
| `@fastify/swagger` | `steelwake generate openapi` (OpenAPI 3.1) and `steelwake generate typescript` |

```js
// Fastify
fastify.post('/items', {
  schema: { body: { type: 'object', required: ['name'], properties: { name: { type: 'string', minLength: 1 } } } },
}, async (req, reply) => reply.code(201).send({ id: 1, name: req.body.name }));
```

```rust
// Steelwake
use serde::{Deserialize, Serialize};
use steelwake::prelude::*;

#[derive(Deserialize, Schema, Validate)]
struct NewItem {
    #[validate(length(min = 1))]
    name: String,
}

#[derive(Serialize)]
struct Item {
    id: u32,
    name: String,
}

// `ValidatedBody` parses the JSON and runs the `Validate` rules before the handler is called (422 with field issues otherwise).
async fn create(ValidatedBody(input): ValidatedBody<NewItem>) -> (StatusCode, Json<Item>) {
    (StatusCode::CREATED, Json(Item { id: 1, name: input.name }))
}

# async fn run() -> Result<()> {
let mut app = App::new();
app.post("/items", create)?;
let _running = app.build().await?;
# Ok(())
# }
```

## Differences to expect
* Validation is opt-in per route through the `ValidatedBody<T>` extractor (or by calling `validate()` yourself); failures are `422` and name the field and rule, never the value.
* Startup failures (missing provider, cycle, duplicate route) happen at `build`, before listening.
* Fastify is one event-loop thread; Steelwake uses Tokio's multi-threaded runtime. Benchmarks in `benchmarks/` compare them on one
  machine with the caveats listed there.
