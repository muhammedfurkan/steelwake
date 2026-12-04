# Şemalar, doğrulama, OpenAPI ve TypeScript istemcisi

`#[derive(Schema, Validate)]` bir tipi bir kez tanımlar ve onu hem çalışma zamanı doğrulaması hem de OpenAPI 3.1 belgesi için
kullanır; böylece ikisi birbirinden ayrışamaz (testler ikisini karşılaştırır).

```rust
use serde::Deserialize;
use steelwake::prelude::*;

#[derive(Debug, Deserialize, Schema, Validate)]
struct CreateTask {
    #[validate(length(min = 1, max = 80))]
    title: String,
    #[validate(range(min = 1, max = 5))]
    priority: Option<u8>,
}

# fn check() {
let ok = CreateTask { title: "write docs".into(), priority: Some(2) };
assert!(ok.validate().is_ok());
let bad = CreateTask { title: String::new(), priority: Some(9) };
assert!(bad.validate().is_err());
# }
```

Doğrulama hataları alanı ve kuralı belirtir, reddedilen değeri asla belirtmez.

## PATCH: bir alanı koru, temizle veya değiştir

Bir `PATCH` gövdesi, null olabilen bir alan için genellikle üç sonuç ister: anahtarı hiç göndermemek kayıtlı değeri korur,
`null` göndermek temizler, bir değer göndermek değiştirir. `Option<T>` ilk ikisini ayıramaz (serde eksik anahtarı ve `null`ı aynı
`None` olarak okur); bu yüzden `Patch<T>` kullanın:

```rust
use serde::Deserialize;
use steelwake::{Patch, prelude::*};

#[derive(Debug, Deserialize, Schema, Validate)]
struct ChangeUser {
    #[serde(default)]
    #[validate(length(min = 1, max = 50))]
    nickname: Patch<String>,
}

# fn check() {
let stored = Some("ada".to_owned());
let keep: ChangeUser = serde_json::from_str("{}").unwrap();
let clear: ChangeUser = serde_json::from_str(r#"{"nickname":null}"#).unwrap();
let set: ChangeUser = serde_json::from_str(r#"{"nickname":"lovelace"}"#).unwrap();
assert_eq!(keep.nickname.apply(stored.clone()), Some("ada".to_owned()));
assert_eq!(clear.nickname.apply(stored.clone()), None);
assert_eq!(set.nickname.apply(stored), Some("lovelace".to_owned()));
# }
```

* `#[serde(default)]` zorunludur; derive, bunsuz bir `Patch` alanını reddeder.
* Şema özelliği isteğe bağlı ve null olabilir olarak işaretler; üretilen istemci bunu `nickname?: string | null` diye tipler.
  `undefined` JSON'dan düşer, `null` gönderilir; yukarıdaki ayrım tam olarak budur.
* `#[validate(...)]` yalnızca alan bir değer taşıdığında çalışır.
* `Patch` yalnızca deserialize eder: istek gövdelerinde `Patch`, yanıtlarda `Option<T>` kullanın.
* Temizlenemeyen bir alanda `null` reddedilsin istiyorsanız yine `Patch` kullanın ve `422`yi kendiniz dönün (CRUD örneği
  `name` için böyle yapar). Düz `Option<T>` ile `null` sessizce "koru" sayılır, oysa şema `null`ı kabul edildiğini söyler.

`steelwake new` ile oluşturulmuş bir projede:

```text
steelwake generate openapi              # OpenAPI 3.1 belgesi stdout'a yazılır (veya --out FILE)
steelwake generate typescript           # bu belgeden sdk/client.ts
steelwake routes / steelwake modules        # nelerin bildirildiği, uygulamayı başlatmadan
steelwake check                         # bağımlılık grafiğini başlatmadan doğrular
```

Üretilen istemci `tsc` ile derlenir ve SDK testinde çalışan bir örneğe karşı denenir; üretilen dosyalar yalnızca proje altına yazılır
(dizin dışına çıkma yok, symlink izleme yok, aracın yazmadığı dosyaların üzerine yazma yok).
