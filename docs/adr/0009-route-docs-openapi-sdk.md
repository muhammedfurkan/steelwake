# ADR 0009 — Route documentation, OpenAPI 3.1, TypeScript SDK, compatibility

Status: accepted

## Decision
* **Explicit metadata, no inference.** `RouteDoc` (operation id, summary, tags, security, typed path
  params, query struct, JSON body, responses, declared error codes) is attached with
  `App::document` / `Module::document` to an already-registered route. The descriptor graph carries the
  resolved documentation and the pruned component schemas, so generation needs no running app.
  Documentation for a missing route is `SWK-E016`; bad or duplicate documentation `SWK-E017`;
  colliding schema names `SWK-E018`, all before listen.
* **Undocumented routes stay honest.** They appear in the spec as `x-steelwake-undocumented: true` with a
  deterministic fallback operation id and no schemas; wildcard routes (inexpressible in OpenAPI) are
  omitted from `paths` and listed in `x-steelwake-unrepresentable`. The SDK generates nothing for either.
* **Deterministic output.** All maps are sorted (`serde_json` default map), operations are keyed by
  method, `to_pretty_json` ends with a newline; generating twice is byte-identical (tested).
* **Errors:** declared codes become responses referencing a shared RFC 9457 `Problem` schema
  (matches `AppError::render`; `debug_cause` is dev-only and not documented).
* **Endpoint:** `App::openapi(path, options, allow_in_production)` serves the document built once at
  build time. `ServerConfig::production` (also `ServerSettings`) disables it unless allowed (it is then
  not registered, so a request gets the normal 404). Offline export uses `App::describe` +
  `openapi::generate` (the generator binary in `examples/crud`).
* **TypeScript SDK:** `sdk::typescript` turns the document into interfaces and a `fetch` client
  (`AbortSignal`, injectable `fetch`, `encodeURIComponent` for path params, `URLSearchParams` for
  queries, `ApiError` carrying the problem document). Unsupported shapes become `unknown` plus a warning,
  never `any`. `write_generated` refuses to overwrite files lacking the generated marker.
* **Compatibility checker** (`compat::diff`): removed operations/success statuses/properties, retyping,
  newly required properties/parameters/bodies, enum narrowing and tightened constraints are *breaking*;
  additions and loosening are compatible. It is direction-agnostic (request vs response) and does not
  understand `oneOf`/`allOf`; documented as over-reporting rather than proving safety.
* **Independent verification** is a script (`scripts/verify-sdk.sh`, CI job `sdk`): regenerate (drift =
  failure), `openapi-spec-validator` (Python), `tsc --strict` with `types: []`, and a live Node round trip
  against the real example server.

## Consequences
Request/response types are separate Rust types, so the TS `interface` of a type is used in both
directions: `readOnly`/`writeOnly` flags exist in the schema but TS does not make them optional.
`scripts/verify-sdk.sh` needs python3, node and npm (installed under `target/verify`, nothing global).
