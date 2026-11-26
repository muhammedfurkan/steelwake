# ADR 0011 — Agent manifest v1

Status: accepted

## Decision
* **Source of truth.** The manifest is derived from the `AppDescriptor` (the declared registrations),
  never from scanning source. `steelwake_core::manifest::Manifest::from_descriptor` runs no factory and opens no
  socket; a test proves a provider factory is not called. The project binary gains a `manifest`
  subcommand (`steelwake::cli`) that prints the *unsealed* manifest.
* **Two stages.** The app knows routes, modules, providers, plugins, schemas and error codes. The CLI adds what only the
  project directory knows: package name, tests (a textual scan of `#[test]`/`#[tokio::test]`, so macro-generated
  tests are missed; `module_id` is inferred from the file name) and a source fingerprint. It then seals the manifest.
* **Determinism.** Canonical JSON (keys sorted at every depth, two-space indent, trailing newline), no timestamps,
  warnings/tests/errors sorted. `fingerprint.descriptor` = SHA-256 of the canonical content without the fingerprint;
  `fingerprint.source` = SHA-256 over sorted `path NUL sha256(file)` lines of `Cargo.toml`, `Cargo.lock`, `steelwake.toml`,
  `build.rs`, `src/**`, `tests/**` (symlinks skipped, `target`/`.git`/`.steelwake`/`node_modules` skipped, bounded count and size);
  `generated_revision` = first 12 hex of SHA-256(descriptor, source). New dependency: `sha2` 0.10 (RustCrypto, MIT/Apache).
* **Freshness** is computed on read, never stored: stale if the schema major differs, the content no longer matches its
  descriptor fingerprint (hand-edited), the framework version differs, or the current source fingerprint differs
  (deliberately conservative: a comment edit is a change). Dependencies outside the project directory (including Steelwake
  itself) are not hashed; `check --trust` regenerates and compares the descriptor fingerprint to catch such drift.
* **Trust boundary.** `manifest generate` and `manifest check --trust` compile and run the project, so they require
  `--trust` (exit 2 otherwise, nothing executed). `manifest show` and `manifest check` only read files: the static fallback.
* **Redaction.** Only type labels and declared metadata are recorded, never values. Registration sites (`file:line` from
  `#[track_caller]`) are normalised: relative paths pass through, absolute/`..`/drive paths become `external:<file>:line`.
  Paths are relative to the Cargo workspace root. Tests assert a `Secret` canary, a `.env` canary, the home directory,
  the project and checkout paths never appear.
* **What the manifest does not know** is `null` plus a warning: `hooks` (not in the descriptor, `MAN-W001`), module source
  locations (`MAN-W002`), auth/schemas/statuses of undocumented routes (`MAN-W003`, one per route), test heuristics (`MAN-W004`).
* **Bounded inspection.** `manifest::page` (default 50, max 200 items, 256 KiB per page, cursor `o<offset>`) is shared by
  `steelwake manifest show --section …`; the MCP server (ADR 0012) reuses it.
* **Output.** `.steelwake/manifest.json`, written atomically (temp file + rename, symlink-safe parent chain); an existing file
  that does not parse as a manifest is never overwritten. JSON Schema: `docs/schemas/manifest-v1.schema.json` (hand-written,
  strict, validated against by tests, with negative controls).
* **Compatibility.** `schema_version` is `MAJOR.MINOR` (now `1.0`). Readers reject another MAJOR; a MINOR only adds optional
  fields, which readers of an older MINOR must ignore (the Rust reader does; the shipped schema describes exactly 1.0).

## Consequences
The manifest of a project is only as complete as its documentation (`RouteDoc`). Hooks and module files are unknown until
the descriptor records them (a future minor version). The trust flag is per command, not a persistent workspace setting;
the MCP mutation tools (ADR 0012) need their own trusted-workspace gate.
