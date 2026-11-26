# CLI ve MCP sunucusu

`steelwake` (crate `steelwake-cli`) bir geliştirici aracıdır. Her komut `--format json` (stdout'ta kararlı bir zarf ve kararlı çıkış kodları),
`--quiet`, `--dry-run` ve `--project DIR` kabul eder.

| Komut | Ne yapar |
|---|---|
| `steelwake new NAME [--template minimal\|modular] [--steelwake-path DIR]` | Bir proje oluşturur. `--force` olmadan dosyaların üzerine yazmayı reddeder; symlink'leri asla izlemez. Steelwake yayımlanana kadar `--steelwake-path` zorunludur. |
| `steelwake make module NAME` | `src/modules/NAME.rs` dosyasını ekler ve `src/modules/mod.rs` içindeki işaretli bloğa kaydeder; kendi yazmadığı satırlara dokunmayı reddeder. |
| `steelwake routes`, `steelwake modules`, `steelwake check` | Bildirilen uygulamayı **başlatmadan** inceler/doğrular. |
| `steelwake doctor [--no-build]` | Toolchain, proje ve yapılandırma kontrolleri. |
| `steelwake generate openapi\|typescript` | OpenAPI 3.1 / TypeScript istemcisi. |
| `steelwake manifest generate\|check\|show` | Agent manifest'i `.steelwake/manifest.json`: deterministiktir, gizli bilgi içermez, eskidiğini belirten bir bayrağı vardır. `generate` projeyi derleyip çalıştırır, bu yüzden `--trust` gerektirir. |
| `steelwake mcp serve [--allow-write] [--allow-exec] [--exec-timeout-secs N]` | stdio üzerinde Model Context Protocol sunucusu (stdout yalnızca protokol mesajlarını taşır). **Varsayılan olarak salt okunur araçlar**; `--allow-write` `generate_module` aracını ekler (varsayılan olarak dry run), `--allow-exec` ise `run_tests` ve `validate_project` araçlarını ekler (projenin kodunu derler ve çalıştırır, çevrimdışı). |
| `steelwake dev`, `steelwake build`, `steelwake test` | Değişiklikte yeniden derleme ve `cargo` sarmalayıcıları. |

MCP güvenlik özellikleri (`crates/steelwake-cli/tests/mcp.rs` içinde test edilir): değiştirme ve çalıştırma araçları ayrıca etkinleştirilmedikçe
reddedilir; path'ler projenin dışına çıkamaz; symlink'ler izlenmez; sonuçlar sınırlandırılır; iptal alt süreci durdurur ve yanıt göndermez.
Manifest ve MCP sunucusu uygulama kaynaklarını hiçbir zaman başlatmaz.
