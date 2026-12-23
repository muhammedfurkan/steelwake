# Sürümleme ve kararlılık

Sürümler arasında neye güvenebileceğiniz ve Steelwake'e production'a hazır denebilmesi için nelerin gerçekleşmesi gerektiği.

## Sürümler

* **Patch sürümleri (`0.y.z`)** daha önceki bir `0.y` sürümüyle derlenen kodu bozmaz. CI, yayımlanan her crate'in public API'sini
  crates.io'daki son sürümüyle karşılaştırır.
* **Minor sürümler (`0.y`)** API'yi bozabilir. Her kırıcı değişiklik, ne yapılması gerektiğiyle birlikte [değişiklik günlüğünde](../changelog.html) yer alır.
* **1.0** Semantic Versioning'e uyacak: yeni bir major sürüm olmadan kırıcı değişiklik yapılmaz, deprecated öğeler en az bir minor sürüm boyunca kalır.

Bütün crate'ler tek bir sürüm numarası paylaşır. Hepsinin aynı sürümünü kullanın.

## Public API'ye neler dahil

* Yayımlanan crate'lerin belgelenmiş bütün public öğeleri.
* Hata kodları: 1.0'dan önce de yeniden kullanılmaz ve yeniden numaralandırılmaz.
* CLI'ın `--format json` zarfı ve çıkış kodları, manifest şeması ve yapılandırma anahtarları: yalnızca bir karar kaydıyla değişir.

Dahil olmayanlar: `testing` özellikleri, log mesajları, hata ayrıntılarının metni, üretilen dosyaların birebir baytları ve performans.

Desteklenen en düşük Rust sürümü (kütüphaneler için 1.85, CLI için 1.88) bir minor sürümde yükselebilir, patch sürümünde yükselmez.

## "Production'a hazır" için eksik olanlar

| Gereksinim | Durum |
|---|---|
| Proje dışından bir kişi veya şirketin yaptığı güvenlik denetimi | yapılmadı |
| Haftalarca Steelwake üzerinde çalışan gerçek bir servis ve yazıya dökülmüş sorunları | yapılmadı |
| Kırıcı değişiklik içermeyen bir minor sürüm, ardından 1.0 | 0.2.0 kırıcı değişiklik içermedi; 1.0 yapılmadı |
| Uzun bir fuzzing çalışması (hedef başına saatler, tekrarlanarak) | bkz. [doğrulama durumu](../verification-status.html) |
| Amazon S3 ve production'daki bir OpenID Connect sağlayıcısıyla test | yapılmadı |

O zamana kadar Steelwake bir developer preview'dır: deneyin, sorunları bildirin, kaybetmeyi göze alamayacağınız verilerin önüne koymayın.
