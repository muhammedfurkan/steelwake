# Fiber'dan (Go) geçiş

| Fiber | Steelwake |
|---|---|
| `app.Get("/users/:id", h)` | `app.get("/users/{id}", h)?` |
| `app.Group("/api")` | `Module::new("api").prefix("/api")` |
| `c.Params("id")`, `c.Query("q")`, `c.BodyParser(&v)` | `Path<T>`, `Query<T>`, `Body<T>` extractor'ları (tipli; ayrıştırma hataları kararlı kodlara sahip 4xx yanıtlarıdır) |
| `c.JSON(v)`, `c.Status(201).JSON(v)` | `Json(v)`, `(StatusCode::CREATED, Json(v))` |
| `app.Use(middleware)` | hook'lar (`on_request`) veya Tower layer'ları |
| `c.Locals(...)` | provider'lar (`Service<T>`) |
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

## Beklemeniz gereken farklar
* Her şeyin toplandığı bir `c *fiber.Ctx` yok: handler'lar neye ihtiyaç duyduklarını bildirir ve bunu derleyici denetler.
* Hatalı biçimli bir gövde, handler'ınız çalışmadan önce tipli bir hatayla reddedilir; "kısmen doldurulmuş struct" diye bir şey yoktur.
* Fiber (fasthttp) ve Steelwake (hyper) her köşede aynı HTTP semantiğini paylaşmaz; Steelwake hyper'ın katı ayrıştırmasını izler
  (bkz. `docs/threat-model.md`). Tek bir makinedeki throughput `benchmarks/` altındadır.
