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

From a project created with `steelwake new`:

```text
steelwake generate openapi              # OpenAPI 3.1 document on stdout (or --out FILE)
steelwake generate typescript           # sdk/client.ts from that document
steelwake routes / steelwake modules        # what is declared, without starting the app
steelwake check                         # validate the graph without starting it
```

The generated client is compiled with `tsc` and exercised against a running sample in the SDK test; generated files are
written under the project only (no traversal, no symlink following, no overwrite of files the tool did not write).
