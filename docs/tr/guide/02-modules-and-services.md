# Modüller, provider'lar ve hook'lar

Bir **modül**, rotaları bir önek altında gruplar ve *provider*'ların (servislerin) sahibidir. Provider'lar, argüman tipleri kendi
bağımlılıkları olan bir factory ile bildirilir (başka bir şeyi aramanın yolu yoktur); bu yüzden eksik bir bağımlılık veya bir döngü,
sunucu dinlemeye başlamadan *önce* `build` tarafından bildirilir (`SWK-E0xx`, bkz. `docs/errors.md`).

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

* **Kapsam (scoping):** bir provider, onu bildiren modülde ve o modülün alt modüllerinde görünür; provider export edilmedikçe kardeş
  modüller birbirinden yalıtılmıştır. Yinelenen export'lar, eksik bir bağımlılık ve bir döngü `build` sırasında hata verir.
* **Başlatma ve kapatma:** factory'ler bağımlılık sırasına göre çalışır; biri başarısız olursa, başlamış olanlar ters sırayla geri
  alınır; kapanışta izlenen görevler boşalır (veya süre sınırından sonra iptal edilir) ve port serbest bırakılır.
* **Hook'lar** (`on_request`, `pre_parsing`, yanıt gözlemcileri) belgelenmiş bir sırayla çalışır, akışı kısa devre yapabilir ve yanıtı,
  yarıda kesilen akış yanıtları dahil, tam olarak bir kez görür. Kimlik doğrulama (`steelwake-auth`) hook olarak kurulur ve erişim kuralı
  bildirmeyen her rotayı **varsayılan olarak reddeder**. Aynı crate'te rate limiting (`RateLimiter`) ve token iptali
  (`install_with_revocations`) için hook'lar da vardır.
* **Tower layer'ları** bir modülün rotalarını sarmalayabilir (tüm uygulama için `outer_layer`).

## Adapter'lar

Adapter'lar provider kaydeden ayrı crate'lerdir: `steelwake-postgres`, `steelwake-redis`, `steelwake-auth`, `steelwake-realtime`
(WebSocket/SSE), `steelwake-telemetry`, `steelwake-queue`, `steelwake-storage`, `steelwake-email`, `steelwake-oidc`. Her biri
yapılandırmasını doğrular ve provider'larını kaydeden bir `install` fonksiyonu sunar; parametreler adapter'a göre değişir (`steelwake-telemetry` için bu bir
metottur: `Telemetry::install`), bu yüzden crate'in dokümantasyonuna bakın. PostgreSQL ve Redis **`build` sırasında bağlanır**; böylece ulaşılamayan bir sunucu
ilk isteği değil, başlangıcı durdurur (`SWK-E009`).
Hangisinin hangi gerçek servise karşı doğrulandığı için `../feature-matrix.md` dosyasına bakın.
