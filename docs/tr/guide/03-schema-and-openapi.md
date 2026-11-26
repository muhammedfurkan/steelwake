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

`steelwake new` ile oluşturulmuş bir projede:

```text
steelwake generate openapi              # OpenAPI 3.1 belgesi stdout'a yazılır (veya --out FILE)
steelwake generate typescript           # bu belgeden sdk/client.ts
steelwake routes / steelwake modules        # nelerin bildirildiği, uygulamayı başlatmadan
steelwake check                         # bağımlılık grafiğini başlatmadan doğrular
```

Üretilen istemci `tsc` ile derlenir ve SDK testinde çalışan bir örneğe karşı denenir; üretilen dosyalar yalnızca proje altına yazılır
(dizin dışına çıkma yok, symlink izleme yok, aracın yazmadığı dosyaların üzerine yazma yok).
