# Başlangıç

> Steelwake **değerlendirme aşamasında bir release candidate'tir, yayımlanmış bir framework değildir**: hiçbir şey yayımlanmadı, ad için marka açısından bir uygunluk onayı yok ([ADR 0026](../../adr/0026-rename-to-steelwake.html)) ve bağımsız bir güvenlik incelemesi hâlâ gerekiyor ([tehdit modeli](../threat-model.md)).

## İlk servis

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

Her şey önce *bildirilir* ve yalnızca `build`/`listen` ile başlatılır: o ana kadar hiçbir provider factory'si çalışmaz, hiçbir port
bağlanmaz ve hiçbir dosya açılmaz. `App::describe` aynı bildirimleri hiçbir provider kodu çalıştırmadan doğrular (`steelwake check`,
`steelwake routes` ve manifest bunu kullanır).

## Çalışma zamanı düzenini seçmek

`listen`, bağlantıları ortamdaki Tokio runtime'ında sunar; bu runtime'ın worker'ları birbirinden iş çalar. Bu, karışık yükler ve
birkaç çok yoğun bağlantı için uygundur. Çok bağlantılı ve CPU'ya bağlı bir sunucuda `listen_thread_per_core` bağlantıları
bunun yerine ayrılmış thread'lerde sunar: her biri kendi tek thread'li runtime'ını çalıştırır, bağlantılar sırayla dağıtılır ve yer
değiştirmez; yani iş çalma ve çekirdekler arası uyandırma yoktur.

```rust,no_run
use steelwake::prelude::*;

# async fn run() -> Result<()> {
let mut app = App::new();
app.get("/", || async { "Hello World" })?;
app.listen_thread_per_core(3000, 4).await
# }
```

Handler'lar bir worker thread'ini bloke etmemelidir (olağan kural, ama payı daha az: bloke olan bir worker kendi bağlantı payını
durdurur). Yaşam döngüsü hook'ları ve provider'lar çağıranın runtime'ında çalışmaya devam eder; kapanış `listen` ile aynı davranır.
Maliyeti ve kazancı `docs/benchmarks.md` içindeki benchmark gösterir.

## Tipli handler'lar

Handler'lar, argümanları neye ihtiyaç duyduklarını söyleyen async fonksiyonlardır.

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

* Ayrıştırılamayan bir path parametresi (`u64` için `/users/abc`) girdiyi geri yansıtmayan bir `400` döndürür; hatalı biçimli veya
  eşleşmeyen bir JSON gövdesi `400`/`422` döndürür; ikisi de RFC 9457 `application/problem+json` biçimindedir (bkz. `docs/errors.md`).
* Rota önceliği sırasıyla statik, `{param}`, sonra `{*wildcard}` şeklindedir; `/users` ve `/users/` farklı path'lerdir; bilinmeyen bir
  path `404` döndürür, bilinen bir path'e başka bir metotla gelen istek ise deterministik bir `Allow` başlığıyla `405` döndürür;
  `HEAD` istekleri `GET`'e düşer; `OPTIONS` eşleşen rotalar için otomatiktir.
* Sınırlar varsayılan olarak açıktır: gövde boyutu (bildirilen ve chunked), başlık boyutu ve okuma zaman aşımı, handler süre sınırı
  (deadline), bağlantı sayısı ve load shedding. Bunlar `ServerConfig` alanlarıdır.

## Soket olmadan (veya soketle) test

`steelwake-testing` istekleri sunucuyla *aynı* servis yolundan çalıştırır; ister süreç içinde, ister gerçek bir soket üzerinden:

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

## Sonraki adımlar
`02-modules-and-services.md` (modüller, kapsamlar, provider'lar, hook'lar), `03-schema-and-openapi.md` (doğrulama, OpenAPI, SDK),
`04-cli-and-mcp.md`, `../feature-matrix.md`, `../errors.md` ve `../migration/` altındaki geçiş rehberleri.
