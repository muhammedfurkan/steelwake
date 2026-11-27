# Mimari

Steelwake, bir facade crate'in (`steelwake`) arkasındaki küçük bir çekirdekten (`steelwake-core`) ve provider kaydeden, isteğe bağlı adapter'lardan
oluşur. Hiçbir şey çalışma zamanında keşfedilmez: rotalar, modüller, provider'lar ve hook'lar açıkça bildirilir, `build` sırasında
doğrulanır ve ilk istekten önce dondurulur.

## Tasarım ilkeleri
* **Tek bir kelime dağarcığı:** `App`, `Module`, `Plugin`, `Context`, `Response`, `AppError`, `Result`, `State`, `Body`, `Path`, `Query`, `Service`.
* **Açık ve öngörülebilir:** kayıt bildirimseldir, istek sırası belgelenmiştir; yansıma (reflection), global service locator veya gizli ağ çağrısı yoktur.
* **Tipli handler'lar ve `Context` handler'ları tek bir pipeline'ı paylaşır.** Düz `async fn` handler'lar; şema derive'ları dışında makrolar isteğe bağlıdır.
* **Küçük çekirdek, eklemeli feature'lar.** Özel HTTP ayrıştırıcısı, kriptografi, async runtime, ORM veya kuyruk protokolü yok: Hyper, `httparse`, Tokio, Tower, rustls (`ring`), sqlx. Steelwake'in kendi yazdığı tek HTTP/1.1 çerçeveleme parçası, sade istek için küçük bir bağlantı döngüsüdür; geri kalan her şey Hyper'indir ([ADR 0029](../adr/0029-http1-connection-loop.md), İngilizce).
* **Production'da değil, başlangıçta başarısız ol:** eksik provider'lar, bağımlılık döngüleri, yinelenen rotalar ve geçersiz yapılandırma, sunucu dinlemeye başlamadan önce `build` tarafından bildirilir.
* **Kullanıcı girdisinde panic yok**, her şey sınırlı (gövdeler, başlıklar, kuyruklar, uçuştaki istekler, zaman aşımları), hatalar temizlenmiş.
* **Türetilmiş metadata:** OpenAPI belgesi, TypeScript SDK ve agent manifest'i kayıtlardan, deterministik biçimde ve gizli bilgi içermeden üretilir.

## İstek yaşam döngüsü

```text
TCP / TLS accept
  -> HTTP/1.1: sade istekler için hafif bağlantı döngüsü, geri kalan her şey (ve Hyper devraldıktan sonra
     bağlantının geri kalanı) için Hyper; HTTP/2: Hyper
  -> AppService, one Tower service
       1. request id and admission control (load shedding, 503 + Retry-After)
       2. route resolution (404, 405, OPTIONS, HEAD)
       3. hooks: on_request, pre_parsing, pre_handler
       4. extractors: Path, Query, Body, Service
       5. handler, under a deadline and a panic guard
       6. hooks: on_send, on_response
       7. error rendering (RFC 9457 problem+json)
  -> Response
```

Süreç içi test istemcisi (`steelwake-testing`) aynı `AppService`'i çağırır; yani testler ve gerçek sunucu tek bir pipeline'ı paylaşır.
Ayrıntılar ve her tercihin gerekçeleri karar kayıtlarında ([ADR 0002](../adr/0002-runtime-http-pipeline.html), [ADR 0006](../adr/0006-modules-scopes-hooks-layers.html)).

## Workspace

| Crate | Rol |
|---|---|
| `steelwake` | Facade ve prelude; feature flag'ler isteğe bağlı parçaları seçer (`server`, `tls`, ...). |
| `steelwake-core` | App, router, context, extractor'lar, yanıtlar, hatalar, modüller/plugin'ler/provider'lar, hook'lar, yapılandırma, sınırlar, OpenAPI ve manifest üretimi. |
| `steelwake-macros` | `Schema` ve `Validate` derive'ları. |
| `steelwake-cli` | `steelwake` komutu: scaffolding, inceleme, üretim, agent manifest'i, MCP sunucusu. |
| `steelwake-testing` | Süreç içi istemci ve gerçek soketli test sunucusu. |
| `steelwake-postgres`, `steelwake-redis` | Veritabanı ve önbellek adapter'ları (pool, transaction'lar, readiness, TLS). |
| `steelwake-auth` | JWT, RBAC, parolalar, CORS, CSRF, güvenilen proxy'ler; erişim kuralı olmayan her rotayı **varsayılan olarak reddeder**. |
| `steelwake-realtime` | Sınırlı kuyruklara sahip WebSocket ve Server-Sent Events. |
| `steelwake-telemetry` | Tracing span'leri, health endpoint'leri, OTLP export. |
| `steelwake-queue` | Kalıcı (durable) PostgreSQL iş kuyruğu ve cron zamanlayıcısı. |
| `steelwake-storage`, `steelwake-email`, `steelwake-oidc` | S3 uyumlu depolama, SMTP, OpenID Connect relying party. |

`plugins/steelwake-sqlite` var ama workspace üyesi değil ([ADR 0020](../adr/0020-optional-adapters.html)).

## Kapsam ve dependency injection
Bir **modül** rotaları bir önek altında gruplar ve kendi provider'larının sahibidir. Bir provider, kendi modülünde ve alt modüllerinde
görünür; modül onu `export` etmedikçe kardeşler göremez. Factory'ler bağımlılıklarını argüman tiplerinde bildirir; bu yüzden bağımlılık grafiği
bilinir ve `build` sırasında denetlenir. Bkz. [Modüller ve servisler](guide/02-modules-and-services.md).

## Hatalar
Her hata, kararlı bir koda (`SWK-E…`, bkz. [hata referansı](../errors.html)), bir istek kimliğine ve doğrulama hataları için alan düzeyinde
sorunlara sahip bir RFC 9457 `application/problem+json` yanıtıdır. Kodlar asla yeniden kullanılmaz veya yeniden numaralandırılmaz; herkese açık bir
sözleşmeyi değiştirmek bir ADR gerektirir.
