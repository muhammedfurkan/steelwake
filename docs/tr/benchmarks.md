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
yollarıdır (422: 0.69×, 404: 0.76×). Bu, [ADR 0027](../adr/0027-request-path-performance.html) için çıkış noktasıydı; sonrasındaki sonuçlar aşağıda.

Makine paylaşımlı: `background-load.log` içindeki örneklenen saniyelerin birkaçında diğer işlemler kısa süre sabitlenmiş vCPU'lar üzerinde çalışmış görünüyor ve
frekans yönetimi bizim denetimimizde değil. Ham veri: depodaki `benchmarks/results/2026-11-26-linux-epyc/` dizini.

### İstek yolu çalışmasından sonra (ADR 0027)

Aynı sanal makine, aynı protokol; [ADR 0027](../adr/0027-request-path-performance.html) değişikliklerinden sonra: yaygın istek için kısa yol, tembel başlık
zamanlayıcısı ve isteğe bağlı thread-per-core çalışma zamanı (`App::listen_thread_per_core`). İki düzenek var; her biri 8 sn'lik 5 çalıştırmanın medyanı ve
değerler varsayılan çok iş parçacıklı çalışma zamanındaki ham Hyper'e oranıdır. thread-per-core satırları aynı düzenle (worker başına tek iş parçacıklı bir
çalışma zamanı) koşar.

![Linux'ta route ve framework'e göre saniyedeki istek sayısı, ADR 0027 sonrası](../assets/benchmarks-throughput-linux2.svg)

*Standart düzenek* (sabitlenmiş 4 vCPU üzerinde 4 sunucu worker'ı, diğer 4 vCPU üzerinde yük üretici, 64 bağlantı). Sınır burada yük üreticidir
(yaklaşık 180–190k istek/sn); bu yüzden birkaç yüzdelik farklar gürültüdür:

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.00× | 0.96× | 0.96× | 1.02× | 0.94× | 0.99× |
| Axum 0.8 | 1.02× | 0.96× | 0.91× | 0.96× | 0.94× | 0.98× |
| Actix Web 4.20 | 1.01× | 0.95× | 0.94× | 0.99× | 1.02× | 0.97× |
| **Steelwake** | 0.97× | 0.93× | 0.92× | 0.94× | 0.80× | 0.90× |
| **Steelwake, thread-per-core** | 0.97× | 0.98× | 0.92× | 0.99× | 0.94× | 0.96× |

*Sunucuya bağlı düzenek* (sabitlenmiş 2 vCPU üzerinde 2 sunucu worker'ı, diğer 6 vCPU üzerinde 6 iş parçacıklı yük üretici, 96 bağlantı); burada sınır yük
üretici değil sunucudur:

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.10× | 1.12× | 1.10× | 1.18× | 1.09× | 1.11× |
| Axum 0.8 | 0.86× | 0.75× | 0.75× | 0.90× | 0.82× | 0.85× |
| Actix Web 4.20 | 1.08× | 1.03× | 0.92× | 1.10× | 0.96× | 1.06× |
| **Steelwake** | 0.84× | 0.82× | 0.81× | 0.92× | 0.70× | 0.79× |
| **Steelwake, thread-per-core** | 0.97× | 0.97× | 0.98× | 1.05× | 0.82× | 0.92× |

Steelwake, varsayılan çalışma zamanında (standart düzenek) ham Hyper'in 0.69–0.87 katından 0.80–0.97 katına çıktı; sunucuya bağlı düzenekte varsayılan
çalışma zamanında dört route'ta, thread-per-core modunda beş route'ta Axum'u geçiyor. **Ham Hyper'e göre en fazla %5 ek yük hedefi ve Hyper ile Actix'i
geçme hedefi karşılanmadı**: sunucuya bağlı düzenekte Steelwake varsayılan olarak Hyper'in 0.70–0.92 katında, thread-per-core modunda 0.82–1.05 katındadır;
çıplak thread-per-core Hyper 1.09–1.18, Actix 0.92–1.10 katına ulaşıyor. Çıplak thread-per-core Hyper ile aradaki fark istek başına yaklaşık 1.3 µs kullanıcı
CPU'sudur (yaklaşık 3.6–4.1 µs'ye karşı yaklaşık 2.1 µs; Actix yaklaşık 2.7 µs) ve birçok küçük kalemden oluşur. `422` route'u varsayılan çalışma
zamanında en zayıf olandır (0.80× ve 0.70×) ve daha ayrıntılı ayrıştırılmadı. Çekirdek zamanı (istek başına yaklaşık 9–12 µs) her sunucuda aynıdır ve
baskındır; yukarıdaki farklar toplamın birkaç yüzdesidir. Veri ve ortam: `benchmarks/results/2026-11-26-linux-epyc-2/` (`standard/`, `server-bound/`).

### İkinci turdan sonra (ADR 0028)

Aynı sanal makine, aynı protokol; [ADR 0028](../adr/0028-error-path-and-connection-state.html) sonrası: tek geçişte hata üretimi, ilk erişimde kurulan bağlantı durumu ve daha küçük handler
future'ı. 8 sn'lik 5 çalıştırmanın medyanı; değerler varsayılan çok iş parçacıklı çalışma zamanındaki ham Hyper'e oranıdır. thread-per-core satırları
worker başına tek iş parçacıklı bir çalışma zamanı kullanır.

![Linux'ta route ve framework'e göre saniyedeki istek sayısı, ADR 0028 sonrası](../assets/benchmarks-throughput-linux3.svg)

*Standart düzenek* (sabitlenmiş 4 vCPU üzerinde 4 sunucu worker'ı, 64 bağlantı). Sınır yük üreticidir (yaklaşık 190k istek/sn); bu yüzden birkaç yüzdelik
farklar gürültüdür:

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 0.97× | 0.95× | 1.00× | 0.99× | 0.96× | 0.98× |
| Axum 0.8 | 0.97× | 0.95× | 0.94× | 0.96× | 0.95× | 0.98× |
| Actix Web 4.20 | 0.99× | 0.98× | 0.99× | 1.01× | 1.01× | 0.99× |
| **Steelwake** | 0.99× | 0.94× | 0.97× | 0.97× | 0.91× | 0.96× |
| **Steelwake, thread-per-core** | 0.98× | 0.99× | 0.97× | 1.01× | 0.98× | 0.93× |

*Sunucuya bağlı düzenek* (sabitlenmiş 2 vCPU üzerinde 2 sunucu worker'ı, diğer 6 vCPU üzerinde 6 iş parçacıklı yük üretici, 96 bağlantı):

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (hand-routed) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.09× | 1.13× | 1.16× | 1.16× | 1.11× | 1.17× |
| Axum 0.8 | 0.84× | 0.82× | 0.81× | 0.90× | 0.84× | 0.97× |
| Actix Web 4.20 | 1.05× | 1.01× | 0.97× | 1.09× | 1.04× | 1.12× |
| **Steelwake** | 0.94× | 0.86× | 0.83× | 0.93× | 0.79× | 0.95× |
| **Steelwake, thread-per-core** | 1.01× | 0.98× | 1.02× | 1.11× | 0.92× | 1.07× |

ADR 0027'ye göre sunucuya bağlı düzenekte Steelwake, varsayılan olarak ham Hyper'in 0.70–0.92 katından **0.79–0.95 katına**, thread-per-core modunda 0.82–1.05
katından **0.92–1.11 katına** çıktı. thread-per-core modunda her route'ta Axum'un önünde (1.09–1.26×), çok iş parçacıklı ham Hyper ile altı route'un dördünde
aynı düzeyde veya önde ve Actix'in 0.88–1.05 katında. **Ham Hyper'e göre en fazla %5 ek yük hedefi ve Hyper ile Actix'i geçme hedefi hâlâ karşılanmadı**:
çıplak thread-per-core Hyper, çok iş parçacıklı olanın 1.09–1.17 katında; aynı düzende Steelwake onun 0.83–0.96 katında; varsayılan çalışma zamanı Hyper'in
0.79–0.95 katında. En zayıf route `422` (0.79× ve 0.92×); bunun bir kısmı verimsizlik değil davranıştır: Steelwake istek kimliğini taşıyan bir RFC 9457 problem
belgesi döndürür, diğer uygulamalar boş gövde. Çekirdek zamanı (istek başına yaklaşık 9–10 µs) her sunucuda aynıdır; kalan fark istek başına yaklaşık 4 000
kullanıcı alanı komutudur (ADR 0028). Veri ve ortam: `benchmarks/results/2026-11-27-linux-epyc-3/` (`standard/`, `server-bound/`).


### HTTP/1 bağlantı döngüsünden sonra (ADR 0029)

Aynı sanal makine, aynı protokol; [ADR 0029](../adr/0029-http1-connection-loop.html) sonrası: `httparse` üzerine kurulu küçük bir HTTP/1.1 bağlantı döngüsü sade isteği kendisi
karşılar, geri kalan her şeyi Hyper'e devreder. 8 sn'lik 5 çalıştırmanın medyanı; değerler varsayılan çok iş parçacıklı çalışma zamanındaki ham Hyper'e oranıdır.

![Linux'ta route ve framework'e göre saniyedeki istek sayısı, ADR 0029 sonrası](../assets/benchmarks-throughput-linux4.svg)

*Standart düzenek* (sabitlenmiş 4 vCPU üzerinde 4 sunucu worker'ı, 64 bağlantı). Sınır yük üreticidir (yaklaşık 190k istek/sn); bu yüzden buradaki her fark
gürültü içindedir:

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (elle yönlendirilmiş) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 0.94× | 0.95× | 0.96× | 0.99× | 1.03× | 0.96× |
| Axum 0.8 | 0.96× | 0.96× | 0.95× | 0.97× | 0.97× | 0.98× |
| Actix Web 4.20 | 0.96× | 0.97× | 0.99× | 0.99× | 1.01× | 0.99× |
| **Steelwake** | 0.99× | 0.98× | 0.98× | 0.98× | 0.99× | 0.97× |
| **Steelwake, thread-per-core** | 0.94× | 0.96× | 0.96× | 0.97× | 0.95× | 0.94× |

*Sunucu sınırlı düzenek* (sabitlenmiş 2 vCPU üzerinde 2 sunucu worker'ı, 6 iş parçacıklı yük üreticisi başka 6 vCPU'da, 96 bağlantı):

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (elle yönlendirilmiş) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.07× | 1.18× | 1.12× | 1.21× | 1.11× | 1.20× |
| Axum 0.8 | 0.86× | 0.87× | 0.85× | 0.91× | 0.84× | 0.95× |
| Actix Web 4.20 | 1.04× | 1.12× | 0.96× | 1.16× | 0.99× | 1.18× |
| **Steelwake** | 0.94× | 0.96× | 0.93× | 1.09× | 0.95× | 1.02× |
| **Steelwake, thread-per-core** | 1.05× | 1.14× | 1.08× | 1.28× | 1.06× | 1.16× |

Sunucu sınırlı düzenekte thread-per-core kipindeki Steelwake **altı route'un altısında çok iş parçacıklı ham Hyper'in önünde (1,05–1,28×) ve altısında Axum'un önünde
(1,22–1,40×)**; Actix'e göre üç route'ta önde (1,07–1,13×), ikisinde başa baş (1,01×), `404`'te %2 geride. Varsayılan çalışma zamanında altı route'un altısında Axum'un önünde
(1,08–1,19×), ham Hyper'e göre ikisinde başa baş veya önde (1,09× ve 1,02×), diğer dördünde %4–7 geride. **Karşılanmayan:** çıplak thread-per-core bir Hyper'e göre aynı
düzendeki Steelwake beş route'ta %2–5 geride (0,95–0,98×), birinde (`POST /items`, geçerli) %5 önde; `422` route'u (0,95×) tam %5 sınırında ve bunun bir kısmı
davranıştır: istek kimlikli bir problem belgesine karşılık diğerlerinde boş gövde. Yani Steelwake artık her yerde Axum'u, thread-per-core kipinde çok iş parçacıklı Hyper'i geçiyor,
bu kipte altı route'un beşinde Actix'e eşit veya önde; ölçülen en iyi yapılandırmanın, çıplak thread-per-core Hyper'in birkaç yüzde gerisinde. Varsayılan çalışma zamanı Hyper'in
0,93–1,09 katında. Bunlar tek makinede beş çalıştırmanın medyanlarıdır, yukarıdaki olağan uyarılar geçerlidir; komşu sunucuların aralıkları birkaç route'ta çakışır (ham veriye bakın).
Veri ve ortam: `benchmarks/results/2026-11-27-linux-epyc-4/` (`standard/`, `server-bound/`).


### İstek başlıkları isteğe bağlı kurulduktan sonra (ADR 0030)

Aynı sanal makine ve protokol, yalnızca sunucu sınırlı düzenek (sabitlenmiş 2 vCPU üzerinde 2 sunucu worker'ı, 6 yük üreticisi iş parçacığı, 96 bağlantı; 8 sn'lik 5 çalıştırmanın medyanı; değerler çok iş parçacıklı ham Hyper'e
oranıdır), [ADR 0030](../adr/0030-lazy-request-headers.html) sonrası: istek başlık haritası bir handler istediğinde kurulur ve istek kimliği başlığını taşıma katmanı yazar.

![Linux'ta route ve framework'e göre saniyedeki istek sayısı, ADR 0030 sonrası](../assets/benchmarks-throughput-linux5.svg)

| Sunucu | `GET /` | `GET /json` | `GET /users/42?verbose=true` | `POST /items` (valid) | `POST /items` (422) | `GET /nope` (404) |
|---|---:|---:|---:|---:|---:|---:|
| Hyper (elle yönlendirilmiş) | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× | 1.00× |
| Hyper, thread-per-core | 1.14× | 1.17× | 1.18× | 1.09× | 1.15× | 1.09× |
| Axum 0.8 | 0.91× | 0.81× | 0.81× | 0.86× | 0.89× | 0.87× |
| Actix Web 4.20 | 1.12× | 1.07× | 1.01× | 1.03× | 0.99× | 1.05× |
| **Steelwake** | 1.06× | 1.03× | 1.02× | 1.09× | 0.90× | 0.91× |
| **Steelwake, thread-per-core** | 1.15× | 1.10× | 1.15× | 1.18× | 1.05× | 1.01× |

Kullanıcı CPU'su thread-per-core kipinde her route'ta istek başına 0,08–0,52 µs düştü (tablo ADR 0030'da). Bu paylaşımlı makinede ayrı çalıştırmaların verim medyanları birkaç yüzde farklı çıkar; önce CPU
rakamlarına bakın. Steelwake her iki çalışma zamanında her route'ta Axum'un önünde, thread-per-core kipinde altı route'un altısında çok iş parçacıklı ham Hyper'in önünde; çıplak thread-per-core Hyper'e göre beş route'ta
0,92–1,01×, birinde 1,08×, yani **her yapılandırmayı geçme hedefi hâlâ karşılanmadı**; en çok hata route'ları (`422`, `404`) geride. Veri ve ortam: `benchmarks/results/2026-11-27-linux-epyc-5/server-bound/`.

### Karşılığını vermeyen iki deney (ADR 0031)

Satır içi istek kimliği türü ve başlık haritası ablasyonu (istek başına kullanıcı CPU'su ADR 0030 koduna göre ±0,15 µs içinde, bazen daha yavaş) ile epoll üzerindeki aynı
sunucuya karşı `io_uring` üzerinde en küçük HTTP sunucusu (96 meşgul bağlantıda %6 daha düşük verim ve istek başına 0,7 µs daha fazla sistem CPU'su) kazanç sağlamadı;
hiçbiri tutulmadı. Bu düzenekte her sunucunun istek başına CPU'sunun yaklaşık %80'i çekirdeğin TCP yoludur (8,8–9,4 µs); en küçük HTTP sunucusunun kullanıcı alanı tabanı yaklaşık
0,5 µs, çıplak Hyper'da 2,1 µs, Steelwake'te 2,5–2,7 µs. Geçerli sonuç değişmedi: her yerde Axum'un önünde, thread-per-core modunda çok iş parçacıklı Hyper'ın önünde, beş rotada
çıplak thread-per-core Hyper'ın önünde **değil**. Ayrıntılar: [ADR 0031](../adr/0031-allocation-and-io-uring-experiments.html).
