# Architecture

Steelwake is a small core (`steelwake-core`) behind a facade crate (`steelwake`), plus opt-in adapters that register providers. Nothing is
discovered at run time: routes, modules, providers and hooks are declared explicitly, validated at `build`, and frozen before the
first request.

## Design principles
* **One vocabulary:** `App`, `Module`, `Plugin`, `Context`, `Response`, `AppError`, `Result`, `State`, `Body`, `Path`, `Query`, `Service`.
* **Explicit and predictable:** registration is declarative, request order is documented, there is no reflection, global service locator or hidden network call.
* **Typed handlers and `Context` handlers share one pipeline.** Plain `async fn` handlers; macros are optional, except the schema derives.
* **Small core, additive features.** No custom HTTP parser, crypto, async runtime, ORM or queue protocol: Hyper, `httparse`, Tokio, Tower, rustls (`ring`), sqlx. The one piece of HTTP/1.1 framing Steelwake owns is a small connection loop for the plain request; everything else is Hyper's ([ADR 0029](adr/0029-http1-connection-loop.md)).
* **Fail at startup, not in production:** missing providers, dependency cycles, duplicate routes and invalid configuration are reported by `build` before the server listens.
* **No panic on user input**, bounded everything (bodies, headers, queues, in-flight requests, timeouts), sanitised errors.
* **Derived metadata:** the OpenAPI document, the TypeScript SDK and the agent manifest are generated from the registrations, deterministically and without secrets.

## Request lifecycle

```text
TCP / TLS accept
  -> HTTP/1.1: the lean connection loop for plain requests, Hyper for everything else (and for the rest of a
     connection once Hyper has taken it over); HTTP/2: Hyper
  -> AppService, one Tower service
       1. request id and admission control (load shedding, 503 + Retry-After)
       2. route resolution (404, 405, OPTIONS, HEAD)
       3. hooks: on_request, pre_parsing, pre_handler
       4. extractors: Path, Query, Body, Service
       5. handler, under a deadline and a panic guard
       6. hooks: on_send, on_response
       7. error rendering (RFC 9457 problem+json)
  -> Response
```

The in-process test client (`steelwake-testing`) calls the same `AppService`, so tests and the real server share one pipeline.
Details and the reasons for each choice are in the decision records ([ADR 0002](adr/0002-runtime-http-pipeline.md), [ADR 0006](adr/0006-modules-scopes-hooks-layers.md)).

## Workspace

| Crate | Role |
|---|---|
| `steelwake` | Facade and prelude; feature flags select optional parts (`server`, `tls`, ...). |
| `steelwake-core` | App, router, context, extractors, responses, errors, modules/plugins/providers, hooks, configuration, limits, OpenAPI and manifest generation. |
| `steelwake-macros` | `Schema` and `Validate` derives. |
| `steelwake-cli` | The `steelwake` command: scaffolding, inspection, generation, agent manifest, MCP server. |
| `steelwake-testing` | In-process client and real-socket test server. |
| `steelwake-postgres`, `steelwake-redis` | Database and cache adapters (pool, transactions, readiness, TLS). |
| `steelwake-auth` | JWT, RBAC, passwords, CORS, CSRF, trusted proxies; **denies by default** any route without an access rule. |
| `steelwake-realtime` | WebSocket and Server-Sent Events with bounded queues. |
| `steelwake-telemetry` | Tracing spans, health endpoints, OTLP export. |
| `steelwake-queue` | Durable PostgreSQL job queue and cron scheduler. |
| `steelwake-storage`, `steelwake-email`, `steelwake-oidc` | S3-compatible storage, SMTP, OpenID Connect relying party. |

`plugins/steelwake-sqlite` exists but is not a workspace member (see [ADR 0020](adr/0020-optional-adapters.md)).

## Scoping and dependency injection
A **module** groups routes under a prefix and owns its providers. A provider is visible in its module and descendants; siblings
cannot see it unless the module `export`s it. Factories declare their dependencies in their argument types, so the dependency graph
is known and checked at `build`. See [Modules and services](guide/02-modules-and-services.md).

## Errors
Every error is an RFC 9457 `application/problem+json` response with a stable code (`SWK-E…`, see the [error reference](errors.md)),
a request id, and field-level issues for validation failures. Codes are never reused or renumbered; changing a public contract needs an ADR.
