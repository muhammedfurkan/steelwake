# Fastify'dan geçiş

| Fastify | Steelwake |
|---|---|
| `fastify.register(plugin, { prefix: '/api' })` | `Module::new("api").prefix("/api")` + `app.register(module)?` |
| encapsulation (bir plugin'in decorator'ları kardeşlerinden görünmez) | modül kapsamı: provider'lar modülde ve alt modüllerinde görünür; kardeşler yalnızca export'lar aracılığıyla görür |
| `fastify.decorate('db', db)` | `module.provide(Db::new())` / `provide_with(...)`; handler'lar `Service<Db>` ister |
| hook'lar `onRequest`, `preParsing`, `onResponse` | `module.on_request(...)`, `pre_parsing`, yanıt gözlemcileri (sıra belgelenmiş ve test edilmiştir) |
| rotalarda JSON schema (`schema: { body, response }`) | Rust tiplerinde `#[derive(Schema, Validate)]`: hem doğrulama *hem de* OpenAPI için tek bir tanım |
| `reply.code(201).send(obj)` | `Ok((StatusCode::CREATED, Json(obj)))` |
| hata işleyici (error handler) | `AppError` + problem+json; panic'ler temizlenmiş (sanitised) 500 yanıtlarına dönüşür |
| `fastify.inject()` | `steelwake_testing::TestClient` (sunucuyla aynı servis yolu; gerçek soket için `TestServer`) |
| `@fastify/swagger` | `steelwake generate openapi` (OpenAPI 3.1) ve `steelwake generate typescript` |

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

// `ValidatedBody` JSON'u ayrıştırır ve handler çağrılmadan önce `Validate` kurallarını çalıştırır (aksi halde alan sorunlarıyla 422).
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

## Beklemeniz gereken farklar
* Doğrulama rota başına isteğe bağlıdır: `ValidatedBody<T>` extractor'ı ile (veya `validate()` çağrısını kendiniz yaparak); hatalar `422` olur ve alanı ve kuralı belirtir, değeri asla belirtmez.
* Başlatma hataları (eksik provider, döngü, yinelenen rota) dinlemeye başlamadan önce, `build` sırasında ortaya çıkar.
* Fastify tek bir event-loop thread'idir; Steelwake Tokio'nun çok thread'li runtime'ını kullanır. `benchmarks/` altındaki kıyaslamalar ikisini tek bir
  makinede, orada listelenen çekincelerle karşılaştırır.
