# Kıyaslamalar

Aynı altı rota için Steelwake, ham Hyper, Axum, Actix Web, Fiber (Go) ve Fastify (Node) üzerinde yapılmış kapalı döngülü (closed-loop) bir HTTP
kıyaslaması: release derlemeleri, 4 sunucu worker'ı, 64 keep-alive bağlantı, her biri 8 sn süren 5 çalıştırmanın medyanı, loopback, tek makine (Apple M2 Pro).

![Rota ve framework'e göre saniyedeki istek sayısı](../assets/benchmarks-throughput.svg)

| Framework | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (geçerli) | `POST /items` (422) | `GET /nope` (404) | Peak RSS | Başlangıç süresi |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Hyper (elle yönlendirilmiş) | 184.1k | 183.8k | 183.5k | 183.8k | 183.7k | 183.9k | 4 MiB | 17 ms |
| Axum 0.8 | 184.6k | 184.6k | 184.6k | 183.9k | 183.1k | 183.8k | 6 MiB | 25 ms |
| **Steelwake** | **182.9k** | **181.8k** | **182.8k** | **181.6k** | **173.8k** | **180.1k** | 5–6 MiB | 24 ms |
| Fiber 2.52 (Go) | 179.5k | 179.2k | 179.7k | 179.3k | 180.3k | 180.2k | 13–18 MiB | 52 ms |
| Actix Web 4.20 | 170.0k | 172.2k | 172.2k | 173.4k | 173.0k | 170.6k | 5 MiB | 24 ms |
| Fastify 5.12 (Node) | 90.1k | 89.2k | 86.5k | 74.3k | 63.8k | 92.6k | 76–96 MiB | 382 ms |

Saniyedeki istek sayısı, yüksek olan daha iyidir. Steelwake bu rotalarda ham Hyper ve Axum'un 0.95 ila 1.00 katına ulaşıyor; p99 gecikmesi
0.56 ile 0.67 ms arasında, Hyper'da ise 0.49 ile 0.51 ms. Aralıkları, p50/p95/p99 değerlerini ve belleği içeren tam tablolar deponun içinde
`benchmarks/results/2026-11-26-run2/results.md` dosyasında.

**Bu sayıları alıntılamadan önce okuyun.** Başka uygulamaların da çalıştığı tek bir makine; sunucu ve yük üreticisi aynı makineyi paylaşıyor. En hızlı
sunucuları yük üreticisi sınırlıyor (Hyper ve Axum bununla yaklaşık 184k req/s'ye ulaşıyor ve daha fazla thread ile yükselmiyor), bu yüzden
geriye kalan fark gösterilenden daha büyük olabilir. Handler'lar çok basit, yük kapalı döngülü (coordinated omission), TLS yok ve ağ yok.
Buradaki hiçbir şey bir söz ya da sizin iş yükünüz hakkında bir iddia değildir. Yöntem, sınırlar ve yeniden üretme komutları
`benchmarks/README.md` içinde; ham veri her sonucun yanında saklanıyor ve
[ADR 0022](../adr/0022-hot-path-contention.html), ilk çalıştırmadan sonra yapılan tek performans değişikliğini açıklıyor (öncesinde 0.77–0.87×).

## Linux (CPU sabitlemeli)

Aynı test düzeneği bir Linux sanal makinesinde: AMD EPYC-Rome, KVM, başka servislerle paylaşılan 16 vCPU (yük ortalaması yaklaşık 5), Ubuntu 24.04,
Rust 1.99.1, Go 1.22, Node 24. Sunucu sabitlenmiş 4 vCPU üzerinde (8–11), yük üretici diğer 4 vCPU üzerinde (12–15) çalışır; geri kalan her şey
yukarıdaki gibidir (64 bağlantı, 8 sn'lik 5 çalıştırmanın medyanı).

![Linux'ta route ve framework'e göre saniyedeki istek sayısı](../assets/benchmarks-throughput-linux.svg)

| Framework | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) | Peak RSS | Start-up |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 187.9k | 194.1k | 191.8k | 176.8k | 187.6k | 188.2k | 4–5 MiB | 8 ms |
| Axum 0.8 | 180.6k | 180.9k | 175.6k | 173.1k | 178.0k | 188.9k | 5–7 MiB | 8 ms |
| **Steelwake** | **163.2k** | **155.8k** | **160.2k** | **148.7k** | **130.1k** | **142.5k** | 5–6 MiB | 8 ms |
| Fiber 2.52 (Go) | 183.2k | 177.3k | 168.9k | 154.6k | 169.8k | 181.3k | 8–15 MiB | 8 ms |
| Actix Web 4.20 | 178.3k | 185.3k | 183.1k | 173.7k | 186.3k | 187.1k | 5 MiB | 8 ms |
| Fastify 5.12 (Node) | 23.5k | 22.4k | 19.9k | 15.4k | 12.8k | 27.5k | 94–109 MiB | 254 ms |

Burada Steelwake ham Hyper'in 0.69–0.87 katında, Axum'un 0.73–0.91 katındadır; p99 gecikmesi Hyper'deki yaklaşık 0.63 ms'ye karşılık 0.74–1.02 ms
arasındadır. **En fazla %5 ek yük tasarım hedefi bu makinede karşılanmıyor.** Yukarıdaki macOS ölçümü yük üretici tarafından sınırlanmıştı ve farkı
gizledi; Linux'ta yük üretici Steelwake için sınır değil (Hyper ve Axum yaklaşık 190k istek/sn'ye çıkıyor, Steelwake 130k–163k). En yavaş yollar hata
yollarıdır (422: 0.69×, 404: 0.76×). Bu sonuç için henüz bir optimizasyon yapılmadı; sıradaki adım Linux'ta profil çıkarmak.

Makine paylaşımlı: `background-load.log` içindeki örneklenen saniyelerin birkaçında diğer işlemler kısa süre sabitlenmiş vCPU'lar üzerinde çalışmış görünüyor ve
frekans yönetimi bizim denetimimizde değil. Ham veri: depodaki `benchmarks/results/2026-11-26-linux-epyc/` dizini.
