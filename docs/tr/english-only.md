# İngilizce kaynaklar

Aşağıdaki sayfalar yalnızca İngilizce olarak var. Bağlantılar İngilizce kitaba gider.

## Referans ve proje sayfaları

* [Error codes](../errors.html): `SWK-E…` hata kodlarının referansı.
* [Verification status](../verification-status.html): neyin hangi platformda ve hangi gerçek servise karşı doğrulandığı.
* [Changelog](../changelog.html)
* [Contributing](../contributing.html)
* [Rust API reference](../api/steelwake/index.html): her crate için rustdoc.

## Architecture decision records (ADR)

[Decision records](../adr/index.html) sayfası tüm kayıtların dizinidir.

* [ADR 0001 — Toolchain, dependencies, licence](../adr/0001-toolchain-dependencies-license.html)
* [ADR 0002 — Runtime, HTTP adapter and request pipeline](../adr/0002-runtime-http-pipeline.html)
* [ADR 0003 — Router ambiguity and URI handling](../adr/0003-router-semantics.html)
* [ADR 0004 — Root-scope providers, extractor model and naming](../adr/0004-di-root-scope-and-naming.html)
* [ADR 0005 — Feature policy](../adr/0005-feature-policy.html)
* [ADR 0006 — Modules, scoped providers, plugins, hooks and Tower layers](../adr/0006-modules-scopes-hooks-layers.html)
* [ADR 0007 — Typed configuration loading and diagnostics](../adr/0007-configuration-loading.html)
* [ADR 0008 — Schema model, validation and derive macros](../adr/0008-schema-validation-derives.html)
* [ADR 0009 — Route documentation, OpenAPI 3.1, TypeScript SDK, compatibility](../adr/0009-route-docs-openapi-sdk.html)
* [ADR 0010 — `steelwake` CLI, scaffolding and licence allowance](../adr/0010-cli-scaffolding.html)
* [ADR 0011 — Agent manifest v1](../adr/0011-agent-manifest.html)
* [ADR 0012 — MCP stdio server (`steelwake mcp serve`)](../adr/0012-mcp-stdio-server.html)
* [ADR 0013 — PostgreSQL plugin (`steelwake-postgres`)](../adr/0013-postgres-plugin.html)
* [ADR 0014 — Redis plugin (`steelwake-redis`)](../adr/0014-redis-plugin.html)
* [ADR 0015 — Authentication, authorization and HTTP edge policy (`steelwake-auth`) and two core additions](../adr/0015-auth-and-http-edge.html)
* [ADR 0016 — WebSocket/SSE (`steelwake-realtime`), TLS, HTTP/2, write-stall protection and TLS for the data plugins](../adr/0016-realtime-tls-http2.html)
* [ADR 0017 — Observability and health (`steelwake-telemetry`) and a per-request span in core](../adr/0017-telemetry.html)
* [ADR 0018 — Durable queue and scheduler (`steelwake-queue`)](../adr/0018-queue-scheduler.html)
* [ADR 0019 — S3-compatible storage (`steelwake-storage`) and SMTP email (`steelwake-email`)](../adr/0019-storage-email.html)
* [ADR 0020 — Optional adapters: what exists, what is deferred, and why (SQLite, OpenID Connect, MySQL, SeaORM, GraphQL, gRPC, AI)](../adr/0020-optional-adapters.html)
* [ADR 0021 — Security audit approach](../adr/0021-security-audit.html)
* [ADR 0022 — Hot-path contention: per-connection shutdown signals and a counter for admission](../adr/0022-hot-path-contention.html)
* [ADR 0023 — Rename the framework from its first working title to "Gunwale"](../adr/0023-rename-to-gunwale.html)
* [ADR 0024 — Licence: MIT](../adr/0024-licence-mit.html)
* [ADR 0025 — Name, trademark, package and domain review](../adr/0025-name-review.html)
* [ADR 0026 — Rename the framework from "Gunwale" to "Steelwake"](../adr/0026-rename-to-steelwake.html)
* [ADR 0027 — Request-path performance](../adr/0027-request-path-performance.html)
* [ADR 0028 — Error path, connection state and what did not help](../adr/0028-error-path-and-connection-state.html)
* [ADR 0029 — HTTP/1.1 connection loop with Hyper as the fallback](../adr/0029-http1-connection-loop.html)
* [ADR 0030 — Request headers built on demand](../adr/0030-lazy-request-headers.html)
* [ADR 0031 — Two experiments that did not pay: an inline request ID and io_uring](../adr/0031-allocation-and-io-uring-experiments.html)
