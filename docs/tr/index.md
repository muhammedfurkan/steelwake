# Steelwake

**Simple by design. Powerful by Rust.** Hyper, Tokio ve Tower üzerinde çalışan, Rust için bir backend framework'ü.

> **Durum: 0.1 developer preview. Deneysel, production'a hazır değil; API 0.x sürümleri arasında değişebilir.** Ad için yalnızca masa
> başı bir inceleme yapıldı (hukuki marka onayı yok), kod dört bağımsız yapay zekâ oturumunca incelendi ama hiçbir insan ya da üçüncü
> taraf denetçi tarafından incelenmedi ve Windows üzerinde hiç çalıştırılmadı. Neyin hangi
> platformda ve hangi gerçek servise karşı doğrulandığı [özellik matrisinde](feature-matrix.md) ve [doğrulama durumu](../verification-status.html) sayfasında.

## Nereden başlamalı

* Steelwake'e yeni başlıyorsanız: [Başlangıç](guide/01-getting-started.md), ardından [Modüller ve servisler](guide/02-modules-and-services.md).
* Başka bir framework'ten geliyorsanız: [Axum](migration/from-axum.md), [Fastify](migration/from-fastify.md), [Fiber](migration/from-fiber.md).
* Bir şey `SWK-…` kodu döndürdüyse: [hata kodu referansı](../errors.html).
* Parçaların birbirine nasıl bağlandığı: [Mimari](architecture.md) ve [karar kayıtları](../adr/index.html).
* Rust API referansı (her crate için rustdoc): [`api/steelwake/index.html`](../api/steelwake/index.html) (yayımlanan sitenin parçası).

## Pakette neler var

Tipli extractor'lara sahip bir router, modüller ve kapsamlı (scoped) provider'lar, hook'lar ve Tower layer'ları, tipli yapılandırma, kararlı
kodlara sahip RFC 9457 hataları, şema doğrulama ve OpenAPI 3.1 üretimi, bir TypeScript SDK üreticisi, bir agent manifest'i ve varsayılan olarak
salt okunur bir MCP sunucusu; ayrıca PostgreSQL, Redis, kimlik doğrulama (JWT/RBAC), WebSocket/SSE, telemetry, kalıcı (durable) bir kuyruk,
S3 uyumlu depolama, SMTP ve OpenID Connect için adapter'lar. SQLite adapter'ı var ama workspace dışında bırakıldı
([ADR 0020](../adr/0020-optional-adapters.html)).

## Lisans

MIT ([ADR 0024](../adr/0024-licence-mit.html)).

```{toctree}
:caption: Kullanım kılavuzu
:maxdepth: 2

Başlangıç <guide/01-getting-started>
Modüller ve servisler <guide/02-modules-and-services>
Şemalar ve OpenAPI <guide/03-schema-and-openapi>
CLI ve MCP <guide/04-cli-and-mcp>
```

```{toctree}
:caption: Geçiş rehberleri
:maxdepth: 2

Axum'dan <migration/from-axum>
Fastify'dan <migration/from-fastify>
Fiber'dan <migration/from-fiber>
```

```{toctree}
:caption: Referans
:maxdepth: 2

Mimari <architecture>
Tehdit modeli <threat-model>
Kıyaslamalar <benchmarks>
```

```{toctree}
:caption: Proje
:maxdepth: 2

Özellik matrisi <feature-matrix>
Sürümleme ve kararlılık <stability>
Güvenlik politikası <security>
```

```{toctree}
:caption: İngilizce
:maxdepth: 2

İngilizce kaynaklar <english-only>
```
