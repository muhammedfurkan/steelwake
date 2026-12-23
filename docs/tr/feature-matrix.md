# Özellik matrisi

Durum sözcükleri: **verified** (doğrulandı) = çalıştırılmış otomatik testlerle denendi (bkz. `docs/verification-status.md`); **partly** (kısmen) = bazı
yollar doğrulandı, eksik açıkça belirtildi; **not provided** (sağlanmıyor). "Neyle doğrulandı" sütunu, testlerin konuştuğu gerçek şeyi belirtir. Her şey
**macOS'ta (Apple M2 Pro, arm64) ve test kapısı (gate) için bir Linux aarch64 Docker VM'inde, yalnızca loopback üzerinden** çalıştırıldı; `.github/` içindeki CI iş akışları GitHub'da çalışır (Linux, macOS ve Windows; Windows işi yalnızca dış servis
gerektirmeyen crate'leri kapsar) ve Windows yerelde hiç çalıştırılmadı. MSRV 1.85, `cargo +1.85.0 check --workspace --lib --locked --exclude steelwake-cli` ile denetlenir (CLI, MSRV
job'ından hariçtir). 0.1.0'dan 0.1.3'e kadar olan sürümler ve 0.2.0 crates.io'da yayımlandı ve etiketlendi (`v0.1.0` ile `v0.1.3` arası, `v0.2.0`).

## Çekirdek (`steelwake`, `steelwake-core`)
| Yetenek | Durum | Neyle doğrulandı / notlar |
|---|---|---|
| Rota çözümleme (statik > param > wildcard, 404/405/HEAD/OPTIONS, hatalı biçimli path'ler) | verified | süreç içi ve gerçek soketler; düşmanca path külliyatı + rastgele path'ler |
| Tipli handler'lar ve extractor'lar (`Path`, `Query`, `Body`, `Json`, `Service`, `State`, `Context`) | verified | |
| İstek sınırları, zaman aşımları, load shedding, temizlenmiş hatalar (RFC 9457) | verified | bildirilen ve chunked gövdeler, 413/504/503, panic'ler temizlenmiş |
| HTTP/1.1 çerçeveleme saldırıları | verified (davranış sabitlendi) | `wire_attacks.rs`; `hyper`, `Transfer-Encoding: chunked, chunked` değerini tolere eder (docs/threat-model.md) |
| TLS ve HTTP/2 (`tls` feature'ı) | verified | `ring` ile rustls; test CA fixture'ları; HTTP/2 stream/başlık sınırları yapılandırılmış; bir rapid-reset (CVE-2023-44487 biçimi) testi 5000 açıp-sıfırlanan stream gönderir ve GOAWAY ile hâlâ hizmet veren bir sunucu bekler (`crates/steelwake/tests/tls.rs`) |
| Modüller, kapsamlar, provider'lar, export'lar, dinlemeden önce döngü/eksik bağımlılık tespiti | verified | |
| Hook'lar ve Tower layer'ları (sıra, kısa devre, bir kez gözlemleme) | verified | |
| Graceful shutdown, ters sırayla geri alma, port serbest bırakma | verified | |
| Yapılandırma (katmanlı, katı, gizli bilgiler maskelenmiş) | verified | |
| Şema derive'ı, doğrulama, OpenAPI 3.1, TypeScript SDK | verified | OpenAPI bağımsız olarak doğrulandı; SDK `tsc` ile derlendi ve bir örneğe karşı çağrıldı; buna null olabilen bir alanı koruyan, temizleyen ve değiştiren bir `PATCH` de dahil (`Patch<T>`) |
| OpenAPI sürümleri arasında uyumluluk kontrolleri | verified | |

## Araçlar
| Yetenek | Durum | Notlar |
|---|---|---|
| CLI (`new`, `make module`, `routes`, `modules`, `check`, `doctor`, `generate`, `manifest`, `dev`, `build`, `test`) | verified | üretilen şablonlar derleniyor; üzerine yazma/dizin dışına çıkma/symlink korumaları test edildi; `--format json` zarfı ve çıkış kodları kararlı |
| Agent manifest'i | verified | deterministik, gizli bilgi içermiyor, eskime bayrağı var; kaynak başlatma yok |
| MCP sunucusu (stdio) | verified | varsayılan olarak salt okunur; `--allow-write` / `--allow-exec` isteğe bağlı açma anahtarları; dizin dışına çıkma, symlink, sınır ve iptal testleri; el sıkışma bir istemci betiğiyle denetlendi |
| Manifest/MCP sunucusunun kodlama agent'larıyla bir temel çizgiye karşı değerlendirilmesi | **not run** | hiçbir sayı iddia edilmiyor |

## Adapter'lar
| Adapter | Durum | Neyle doğrulandı | Bilinen sınırlar |
|---|---|---|---|
| `steelwake-postgres` (sqlx, rustls/ring) | verified | gerçek, tek kullanımlık PostgreSQL 18 (TLS üzerinden de), migration'lar, transaction'lar, çökme/yeniden başlatma | pool, sqlx pool'udur; ORM yok |
| `steelwake-redis` | verified | gerçek, tek kullanımlık Redis (TLS üzerinden de), hata davranışı | cluster desteği yalnızca `redis`'in kendi desteği kadar |
| `steelwake-auth` (JWT, RBAC, parolalar, CORS, CSRF, güvenilen proxy'ler, rate limiting, token iptali) | verified | düşmanca testler (alg confusion, süre dolumu, rol reddi, sahte proxy başlıkları, anahtar seli, yanıt vermeyen iptal deposu) | rate limiting ve yerleşik iptal listesi süreç başınadır ve yeniden başlatmada kaybolur; OAuth sunucusu yok |
| `steelwake-oidc` (relying party, code flow + PKCE) | verified (bir protokol çiftine karşı **ve gerçek bir sağlayıcıya (Dex, mock connector) karşı**) | 24 test + fuzz smoke + mutasyon kontrolleri; Docker'da Dex'e karşı isteğe bağlı oturum açma | production sağlayıcı yok (Google, Entra, Okta, Keycloak); UserInfo/logout/JWE yok; bkz. ADR 0020 |
| `steelwake-realtime` (WebSocket, SSE) | verified | gerçek soketler: sınırlı kuyruklar, bağlantı kopunca temizlik, TLS | |
| `steelwake-telemetry` (tracing, health, OTLP) | verified | gerçek bir OTLP alıcısı; maskeleme testleri | |
| `steelwake-queue` (PostgreSQL iş kuyruğu + cron zamanlayıcısı) | verified | gerçek PostgreSQL 18, iş ortasında bir veritabanı çökmesi dahil | yalnızca at-least-once; polling; çağıranın transaction'ının parçası değil |
| `steelwake-storage` (S3 uyumlu) | verified (6 implementasyona karşı) | `rclone serve s3` (SigV4 doğrulandı), hata enjekte eden proxy, TLS; Docker'da **RustFS, SeaweedFS, Garage ve Versity S3 Gateway**'e, **Cloudflare R2**'ye (gerçek servis, bir kez), ayrıca AWS emülatörü LocalStack'e (iki farkla, ADR 0019) karşı isteğe bağlı uyumluluk çalıştırması | Amazon S3'te hiç nesne saklanmadı: yalnızca adresi, TLS'i ve yanlış anahtarı reddetmesi kontrol edildi; MinIO test **edilmedi** (artık imaj yayımlamıyor); listeleme/kopyalama/koşullu yazma yok |
| `steelwake-email` (SMTP) | partly | STARTTLS/örtük TLS dahil `mailpit`; STARTTLS üzerinden bir gerçek sağlayıcı (isteğe bağlı) | bir gerçek sağlayıcı bir mesajı kabul etti (teslim doğrulanmadı); teslim garantisi yok; son yanıt kaybolursa yinelenenler olabilir |
| `steelwake-sqlite` | **not in the workspace** | üye iken test edildi (11 test) | RUSTSEC-2026-0459 nedeniyle hariç tutuldu; bakımcı kararı: hariç kalıyor (ADR 0020) |
| MySQL/MariaDB, SeaORM, GraphQL, gRPC | **not provided** | – | kurulu sunucu yok / MSRV 1.85'in üzerinde (ADR 0020) |
| Harici AI/model adapter'ları | **not provided** | – | proje kuralı: çalışma zamanında harici AI servisi yok |

## Platform ve toolchain
| | Durum |
|---|---|
| macOS arm64, Rust 1.99.1 | verified (yukarıdaki her şey) |
| MSRV 1.85 | yalnızca kütüphane kontrolü (`--lib`, CLI hariç) |
| Linux aarch64 (Docker) | tüm gate adımları PASS, 534 test geçti (MCP sandbox'ındaki bir process-group kill hatası düzeltildikten sonra) |
| Linux x86_64 (Ubuntu 26.04 sunucu) | tüm gate adımları PASS, 701 test geçti, 4 test atlandı (2026-12-23) |
| Windows | **yalnızca CI** (bir Windows CI job'ı dış servis gerektirmeyen crate'leri çalıştırır; yerelde hiç çalıştırılmadı). Yapısı gereği bilinen eksik: MCP `--allow-exec` sandbox'ı tüm process group'u yalnızca Unix'te öldürür (`#[cfg(unix)]`); Windows'ta iptal edilen veya zaman aşımına uğrayan bir komut `cargo`'yu öldürür ama başlattığı test binary'sini mutlaka öldürmez |
| Minimal feature build'leri | verified (`cargo test -p steelwake --no-default-features`, minimal çekirdek) |
