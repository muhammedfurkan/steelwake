# ADR 0004 — Root-scope providers, extractor model and naming

Status: accepted (DI scopes extended by ADR 0006)

## Decision
* **Providers (first slice):** `App::provide(T)` / `provide_arc(Arc<T>)` register typed singletons
  keyed by `TypeId` with the Rust type name as the diagnostic label. Duplicate registration is an
  error (`SWK-E007`), never an overwrite. The registry is frozen at build; lookups take no lock.
  ADR 0006 adds module scopes, exports, factories with declared dependencies and cycle detection on
  the same keys.
* **Requirements are declared by extractors** (`FromRequestParts::requirements`), collected per
  handler at build, so a missing provider fails **before listen** (`SWK-E006`, naming each route).
  This is what makes A05's "missing dependency fails before listen" achievable without reflection.
* **Extractor ordering is enforced by the type system** : arguments before the last must be
  `FromRequestParts`; only the last may be a body consumer (`FromRequest<ViaRequest>`). A parts-only
  type also works in the last slot through a blanket `FromRequest<ViaParts>`. Two body consumers or a
  misplaced one fail to compile, with a `#[diagnostic::on_unimplemented]` message; snapshots live in
  `crates/steelwake-core/tests/compile/fail`.
* **Vocabulary:** `Body<T>` is the *typed JSON body extractor* ; the raw wire
  body type is `HttpBody`. `Service<T>` wraps `Arc<T>`. `Json<T>` is a *response* wrapper only (no
  parallel extractor). `Result<T, E = AppError>` is the crate alias. `State<T>` is deferred (see ADR 0006)
  because it must be a view over the same registry, not a second DI concept.
* `Context` derefs to `RequestHead` (everything except the body) so parts-only extractors cannot touch
  the body by construction.
* `#[steelwake::main]` is **not** provided (`#[tokio::main]` is used instead); it will arrive
  with the macros crate and compile tests.

## Consequences
Handlers are plain async functions with owned values and `Send` futures; closures work too. Anything
that implements `FromRequestParts` is a first-class extractor, including future `Principal`/`State`.
