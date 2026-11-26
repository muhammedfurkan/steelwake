# Güvenlik

Güvenlik açıklarını, deponun GitHub özel güvenlik açığı bildirimi üzerinden (*Security → Report a vulnerability*) özel olarak bildirin; herkese açık
bir issue açmayın. Politikanın tamamı deponun kök dizinindeki `SECURITY.md` dosyasındadır.

Steelwake **sürüm olarak çıkarılmadı** ve **bağımsız bir güvenlik incelemesinden geçmedi**. Projenin kendi testlerinin neyi kapsadığı ve neyi
kapsamadığı [tehdit modelinde](threat-model.md). Bağımlılıklar `cargo deny` ile kontrol edilir (advisory bastırması yok).

## Güvenliği etkileyen dağıtım notları
* Önüne **`Transfer-Encoding` başlığını normalize eden** ve belirsiz çerçevelemeyi reddeden bir reverse proxy koyun: HTTP/1.1 ayrıştırıcısı (hyper)
  `Transfer-Encoding: chunked, chunked` ve `identity, chunked` değerlerini kabul eder ve chunked olarak çerçeveler.
* `steelwake-auth`'un güvenilen proxy listesini açıkça yapılandırın; diğer eşlerden gelen forwarded başlıkları yok sayılır.
* Güvenilmeyen bir tarafın yazmış olabileceği SQLite veritabanı dosyalarını açmayın (RUSTSEC-2026-0459); SQLite adapter'ı bu yüzden
  workspace'in parçası değildir ([ADR 0020](../adr/0020-optional-adapters.html)).
* Presigned depolama URL'leri ve OpenID Connect bağlamaları bearer kimlik bilgileridir: kısa ömürlü tutun ve log'lara yazmayın.
