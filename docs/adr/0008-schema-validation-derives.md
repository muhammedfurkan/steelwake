# ADR 0008 — Schema model, validation and derive macros

Status: accepted

## Decision
* **One model, two derives.** `steelwake_core::schema` holds `SchemaNode` (canonical model rendered to
  OpenAPI 3.1/JSON Schema 2020-12 by `to_json`), `Schema`, `Validate`, `FieldPath`. `steelwake-macros`
  provides `#[derive(Schema)]` and `#[derive(Validate)]`; both read the same `#[validate(...)]`
  attributes, so a constraint is written once and enforced *and* advertised. Generated code names
  `::steelwake::schema` (the facade); derive tests therefore live in the `steelwake` crate.
* **Supported shapes:** named-field structs; enums of unit variants (string enums). serde:
  `rename`, `rename_all` (all eight rules), `default`, `skip`, `skip_serializing` (→ `writeOnly`),
  `skip_deserializing` (→ `readOnly`), `deny_unknown_fields` (→ `additionalProperties: false`),
  `skip_serializing_if` on `Option` only. **Everything else is a compile error** (`flatten`, `tag`,
  `untagged`, `with`, `alias`, generics, tuple/unit structs, data-carrying variants), because a
  silently wrong schema is worse than none. Compile-fail snapshots pin the diagnostics.
* **Validators:** `length` (Unicode scalar values; items for `Vec`/maps), `range` (inclusive; integers
  compared exactly as `i128`, floats as `f64`, NaN never in range), `email` (`email_address`),
  `pattern` (`regex-lite`: linear time, no backtracking, size-limited, checked at macro-expansion
  time), `custom = "path"` (runtime only, never advertised), `nested` (recursion with paths such as
  `others[1].zip`; map entries use `[*]` so user keys never appear in paths).
* **No value echo:** messages are generated at macro time from the constraints only.
* **Required vs nullable:** `Option<T>` is optional *and* nullable; `#[serde(default)]` is optional
  but not nullable; everything else is required.
* **Components:** named types become component schemas; the context claims the name before building
  the body (recursion terminates) and reports two different types sharing a name as a collision
  (`#[schema(name = "...")]` resolves it).
* **`ValidatedBody<T>`** is an explicit extractor (no stable specialisation, so `Body<T>` stays
  unvalidated): malformed JSON → 400 `SWK-E102`; shape errors incl. `deny_unknown_fields` → 422;
  constraint violations → 422 `SWK-E150` with one issue each.
* Request and response schemas are separate Rust types by construction; nothing derives a response
  from a database model.

## Dependencies (verified with `cargo info`)
`syn` 2 / `quote` 1 / `proc-macro2` 1 (MSRV 1.71), `regex-lite` 0.1.9 (1.65), `email_address` 0.2.10.

## Consequences / limits
`pattern` has regex-lite semantics (no Unicode classes, no look-around). `length` on a `Vec<Option<_>>`
etc. is syntactic (the derive recognises `Option`, `Vec`, `BTreeMap`, `HashMap` by last path segment, so
a type alias hides them). Schemas for `HashMap`/`BTreeMap` require `String` keys.
