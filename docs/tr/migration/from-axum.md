# Axum'dan geçiş

Steelwake aynı temeller (Hyper, Tokio, Tower) üzerinde durur; bu yüzden zihinsel model aktarılabilir. Farklar, *önce bildirim* ve *gizli durum
olmaması*.

| Axum | Steelwake |
|---|---|
| `Router::new().route("/users/:id", get(h))` (0.7) / `"/users/{id}"` (0.8) | `app.get("/users/{id}", h)?` (kayıt bir `Result` döndürür; hatalı veya yinelenen bir rota `SWK-E001/E002/E003` olur) |
| elle oluşturulmuş bir struct ile `State<AppState>` | tipli provider'lar: handler içinde `Service<T>`, `provide`/`provide_with` ile bildirilir (bağımlılıklar factory'nin argüman tipleridir) |
| `.nest("/api", router)` | `register` ile `Module::new("api").prefix("/api")` |
| `.layer(...)` (Tower) | `module.layer(...)` / `app.outer_layer(...)`; veya kısa devre yapan mantık için hook'lar (`on_request`, `pre_parsing`) |
| `Json<T>` extractor'ı, `Path<T>`, `Query<T>` | aynı adlar; `Body<T>`, Steelwake'in sınırları ve hata eşlemesiyle JSON gövdesidir |
| `IntoResponse` | `IntoResponse` (`String`, `&str`, `Json<T>`, `(StatusCode, Json<T>)`, `Response`, `Result<_, AppError>`) |
| `axum::serve(listener, app)` | `app.listen(3000).await` (graceful shutdown, sınırlar ve zaman aşımları dahil) |
| tower-http `TraceLayer`, `CorsLayer`, `RequestIdLayer` | `steelwake-telemetry`, `steelwake-auth::CorsLayer`, istek kimlikleri (request ID) yerleşik |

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

## Farklı olan ve şaşırtabilecek şeyler
* Hatalar, kararlı bir koda ve RFC 9457 `problem+json` gövdelerine sahip `AppError`'dır; siz açıkça istemedikçe iç nedenler dışarı verilmez.
* Ayrıştırılamayan tipli bir path parametresine sahip rota, girdiyi geri yansıtmadan `400` döndürür (Axum'un varsayılanı düz metin bir reddetmedir).
* `/users` ve `/users/` **farklı** path'lerdir (örtük yönlendirme yok). `HEAD` istekleri `GET`'e düşer, `OPTIONS` otomatiktir.
* Sınırlar (gövde, başlıklar, zaman aşımları, bağlantılar, load shedding) varsayılan olarak açıktır ve `ServerConfig` üzerinden yapılandırılır.
* Axum'un `Extension`'ının ad hoc değerler için bir karşılığı yoktur: bir provider ekleyin.
* Tek bir makinede ölçülen throughput `benchmarks/` altındadır (ham veri, çekinceler); bunu bir söz olarak okumayın.
