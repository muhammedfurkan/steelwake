# ADR 0007 — Typed configuration loading and diagnostics

Status: accepted

## Decision
* **Precedence:** defaults < files (in call order) < environment `PREFIX_*` < explicit `set()` overrides,
  merged **per leaf**, so a file can set `server.b` while the environment sets `server.c`.
* **Environment mapping:** `PREFIX_A__B_C` → `a.b_c` (`__` nests, names lowercased). Names with an
  empty or non-`[A-Za-z0-9_]` segment, or that make one key both a value and a table, are `SWK-E024`.
* **Type-driven parsing:** env values stay strings until the target type asks for a number, bool or
  `A,B` list (own `Deserializer` over the merged tree, `node.rs`). A `String` field never turns
  `"12345"` into a number. Trade-off: an empty env value for `Option<T>` is a parse error, not `None`.
* **Strict by default:** unknown keys are `SWK-E023` (found with `serde_ignored`; free-form map fields
  accept any key). `strict(false)` ignores them. A stray `PREFIX_*` variable is therefore an error in
  strict mode, by design.
* **Isolation:** the loader reads nothing implicitly. Environments come from `env_vars()` or an
  explicit read-only `process_env()` snapshot; `.env` is opt-in (`dotenv_str/file`) and real variables
  win. No `set_var`, no global state (and `unsafe` is forbidden anyway).
* **Diagnostics:** `SWK-E020` source unreadable/unparsable, `E021` invalid value, `E022` missing
  (with a file/env hint), `E023` unknown key, `E024` malformed name. They are sorted, deduplicated and
  JSON-serialisable. Every one carries the *source* of the offending leaf. File line numbers come from
  the TOML parser's spans (`toml::de::DeTable`); a source without a position reports `line: null`.
  All unknown keys are reported, plus the first value problem (serde stops at the first type error).
* **No values in diagnostics:** env parse errors name the expected type only; serde's echo of the
  offending text (`string "…"`, `unknown variant`) is stripped; provenance records origins, not values.
  `Secret<T>` is `[REDACTED]` in `Debug`, `Display` and `Serialize`; only `expose()` reaches the value.
* **Server settings:** `ServerSettings` (durations in ms) is the file/env view of `ServerConfig`;
  `into_config()` validates and fails as `SWK-E004` before listen.
* `defaults()` takes a JSON object; building it by serialising a type that holds `Secret` fields would
  put `[REDACTED]` in as the default, so that is documented as unsupported.

## Dependencies (verified 2026-11-26 with `cargo info`)
`toml` 1.2.3 (MSRV 1.85), `serde_path_to_error` 0.1.20 (1.61), `serde_ignored` 0.1.14. All MIT/Apache-2.0;
`cargo deny check` passes.

## Consequences
The CLI and `doctor` (the CLI) can print `Loaded::sources()` and `ConfigErrors::to_json()` without
risk of leaking values. Multi-error reporting for *value* problems is limited to the first one.
