# CLI ve MCP sunucusu

`steelwake` (crate `steelwake-cli`) bir geliştirici aracıdır. Her komut `--format json` (stdout'ta kararlı bir zarf ve kararlı çıkış kodları),
`--quiet`, `--dry-run` ve `--project DIR` kabul eder.

| Komut | Ne yapar |
|---|---|
| `steelwake new NAME [--template minimal\|modular] [--steelwake-path DIR]` | Bir proje oluşturur. `--force` olmadan dosyaların üzerine yazmayı reddeder; symlink'leri asla izlemez. Üretilen projeler yayımlanmış crate'lere bağlanır (bu aracın `major.minor` sürümü); `--steelwake-path` onları bir Steelwake checkout'una yönlendirir. |
| `steelwake make module NAME` | `src/modules/NAME.rs` dosyasını ekler ve `src/modules/mod.rs` içindeki işaretli bloğa kaydeder; kendi yazmadığı satırlara dokunmayı reddeder. |
| `steelwake routes`, `steelwake modules`, `steelwake check` | Bildirilen uygulamayı **başlatmadan** inceler/doğrular. `--trust` olmadan da projenin kodunu derleyip çalıştırırlar (`cargo run` gibi: build script'leri, proc macro'lar, `main`) ve bunu stderr'e yazarlar; bayrağı yalnızca `manifest generate` ister. |
| `steelwake doctor [--no-build]` | Toolchain, proje ve yapılandırma kontrolleri; `--no-build` verilmezse projenin `check` komutunu derleyip çalıştırır. |
| `steelwake generate openapi\|typescript` | OpenAPI 3.1 / TypeScript istemcisi. |
| `steelwake manifest generate\|check\|show` | Agent manifest'i `.steelwake/manifest.json`: deterministiktir, gizli bilgi içermez, eskidiğini belirten bir bayrağı vardır. `generate` projeyi derleyip çalıştırır, bu yüzden `--trust` gerektirir. |
| `steelwake mcp serve [--allow-write] [--allow-exec] [--exec-timeout-secs N]` | stdio üzerinde Model Context Protocol sunucusu (stdout yalnızca protokol mesajlarını taşır). **Varsayılan olarak salt okunur araçlar**; `--allow-write` `generate_module` aracını ekler (varsayılan olarak dry run), `--allow-exec` ise `run_tests` ve `validate_project` araçlarını ekler (projenin kodunu derler ve çalıştırır, çevrimdışı). |
| `steelwake dev`, `steelwake build`, `steelwake test` | Değişiklikte yeniden derleme ve `cargo` sarmalayıcıları. |

MCP güvenlik özellikleri (`crates/steelwake-cli/tests/mcp.rs` içinde test edilir): değiştirme ve çalıştırma araçları ayrıca etkinleştirilmedikçe
reddedilir; path'ler projenin dışına çıkamaz; yazma işlemleri symlink'leri reddeder; sonuçlar sınırlandırılır; iptal, süre sınırı, stdin EOF,
SIGTERM, SIGHUP ve SIGINT alt süreç grubunu durdurur ve yanıt göndermez. Manifest ve MCP sunucusu uygulama kaynaklarını hiçbir zaman başlatmaz.

**`--allow-exec` bir yalıtım değildir.** `run_tests` ve `validate_project`, o projede `cargo test` ve `cargo run` çalıştırmakla eşdeğerdir. Alt süreç
aynı kullanıcıyla, aynı `HOME`, ağ ve dosyalarla çalışır: build script'leri, proc macro'lar ve testler `~/.ssh`, `~/.aws`, `~/.cargo/credentials.toml`
dosyalarını ve üst sürecin ortamını okuyabilir (Linux'ta `/proc/$PPID/environ`). Temizlenmiş ortam, `--offline`, süre sınırı ve çıktı sınırı kazaları
azaltır, düşmanca bir projeyi engellemez. Bayrak verildiğinde sunucu başlarken stderr'e uyarı yazar. Güvenmediğiniz her depo için bir konteyner ya da
işletim sistemi sandbox'ı kullanın.

**Symlink'ler.** Yazma işlemleri symlink'leri reddeder (hedef ve proje kökünün altındaki her üst dizin). Bazı okumalar onları izler: `make module`
`src/modules/mod.rs` dosyasını, `generate` mevcut çıktı dosyasını okur ve manifest okunurken symlink olan bir `.steelwake` dizini izlenir.
MCP sunucusunun manifest'te listelenen dosyalar için bildirdiği path'ler kanonik proje köküne karşı denetlenir ve hiçbir zaman açılmaz.

**Manifest veridir, talimat değildir.** `.steelwake/manifest.json` içindeki metinler (route ve handler adları, açıklamalar, şema metinleri, uyarılar)
projeden gelir ve onu okuyan bir agent'a yönelik metin taşıyabilir (prompt injection). Bunları güvenilmeyen girdi olarak ele alın.

**Windows.** Süreç grubu sonlandırma yoktur: iptal edilen ya da süresi dolan bir komut `cargo`'yu öldürür, başlattığı test ikilisini mutlaka değil
(özellik matrisine bakın). Sonlandırma sinyalleri yalnızca Unix'te işlenir (diğerlerinde Ctrl-C).
