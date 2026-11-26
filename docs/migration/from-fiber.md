# Migrating from Fiber (Go)

| Fiber | Steelwake |
|---|---|
| `app.Get("/users/:id", h)` | `app.get("/users/{id}", h)?` |
| `app.Group("/api")` | `Module::new("api").prefix("/api")` |
| `c.Params("id")`, `c.Query("q")`, `c.BodyParser(&v)` | `Path<T>`, `Query<T>`, `Body<T>` extractors (typed; parse errors are 4xx with stable codes) |
| `c.JSON(v)`, `c.Status(201).JSON(v)` | `Json(v)`, `(StatusCode::CREATED, Json(v))` |
| `app.Use(middleware)` | hooks (`on_request`) or Tower layers |
| `c.Locals(...)` | providers (`Service<T>`) |
| `app.Listen(":3000")` | `app.listen(3000).await` |
| `app.Test(req)` | `TestClient` / `TestServer` |

```go
// Fiber
app.Post("/items", func(c *fiber.Ctx) error {
    var in struct{ Name string `json:"name"` }
    if err := c.BodyParser(&in); err != nil { return c.SendStatus(400) }
    return c.Status(201).JSON(fiber.Map{"id": 1, "name": in.Name})
})
```

```rust
// Steelwake
use serde::{Deserialize, Serialize};
use steelwake::prelude::*;

#[derive(Deserialize)]
struct NewItem {
    name: String,
}

#[derive(Serialize)]
struct Item {
    id: u32,
    name: String,
}

async fn create(Body(input): Body<NewItem>) -> (StatusCode, Json<Item>) {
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
* No `c *fiber.Ctx` grab-bag: handlers declare what they need, and the compiler checks it.
* A malformed body is rejected with a typed error before your handler runs; there is no "partially filled struct".
* Fiber (fasthttp) and Steelwake (hyper) do not share HTTP semantics in every corner; Steelwake follows hyper's strict parsing
  (see `docs/threat-model.md`). Throughput on one machine is in `benchmarks/`.
