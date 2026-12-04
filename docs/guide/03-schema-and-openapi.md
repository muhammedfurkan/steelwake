# Schemas, validation, OpenAPI and the TypeScript client

`#[derive(Schema, Validate)]` describes a type once and uses it for runtime validation *and* the OpenAPI 3.1 document, so
the two cannot drift (the tests compare them).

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

Validation errors name the field and the rule, never the rejected value.

## PATCH: keep, clear or replace a field

A `PATCH` body usually needs three outcomes for a nullable field: leave the key out to keep the stored value, send `null`
to clear it, send a value to replace it. `Option<T>` cannot tell the first two apart (serde reads a missing key and `null`
as the same `None`), so use `Patch<T>`:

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

* `#[serde(default)]` is required; the derive refuses a `Patch` field without it.
* The schema marks the property optional and nullable, so the generated client types it as `nickname?: string | null`.
  `undefined` is dropped from the JSON and `null` is sent, which is exactly the distinction above.
* `#[validate(...)]` runs only when the field carries a value.
* `Patch` only deserializes: use it in request bodies, and `Option<T>` in responses.
* A field that cannot be cleared should still be `Patch` if you want `null` refused (answer `422` yourself, as the CRUD example
  does for `name`). With a plain `Option<T>`, `null` is silently treated as "keep", although the schema says `null` is accepted.

From a project created with `steelwake new`:

```text
steelwake generate openapi              # OpenAPI 3.1 document on stdout (or --out FILE)
steelwake generate typescript           # sdk/client.ts from that document
steelwake routes / steelwake modules        # what is declared, without starting the app
steelwake check                         # validate the graph without starting it
```

The generated client is compiled with `tsc` and exercised against a running sample in the SDK test; generated files are
written under the project only (no traversal, no symlink following, no overwrite of files the tool did not write).
