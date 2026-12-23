# Steelwake

**Simple by design. Powerful by Rust.** A backend framework for Rust on Hyper, Tokio and Tower.

> **Status: 0.2 developer preview. Experimental, not production-ready; the API can change between 0.x releases.** The name has had
> a desk review only (no legal trademark clearance), the code was reviewed by four independent AI sessions but never by a human or
> third-party auditor, and Windows is only covered by CI. What was verified, on which platform
> and against which real service, is in the [feature matrix](feature-matrix.md) and the [verification status](verification-status.md).

## Where to start

* New to Steelwake: [Getting started](guide/01-getting-started.md), then [Modules and services](guide/02-modules-and-services.md).
* Coming from another framework: [Axum](migration/from-axum.md), [Fastify](migration/from-fastify.md), [Fiber](migration/from-fiber.md).
* Something returned a `SWK-…` code: the [error code reference](errors.md).
* How it fits together: [Architecture](architecture.md) and the [decision records](adr/index.md).
* Rust API reference (rustdoc for every crate): [`api/steelwake/index.html`](api/steelwake/index.html) (part of the published site).

## What is in the box

A router with typed extractors, modules and scoped providers, hooks and Tower layers, typed configuration, RFC 9457 errors with stable
codes, schema validation and OpenAPI 3.1 generation, a TypeScript SDK generator, an agent manifest and a read-only-by-default MCP server,
and adapters for PostgreSQL, Redis, authentication (JWT/RBAC), WebSocket/SSE, telemetry, a durable queue, S3-compatible storage, SMTP
and OpenID Connect. The SQLite adapter exists but is excluded from the workspace (see [ADR 0020](adr/0020-optional-adapters.md)).

## Licence

MIT (see [ADR 0024](adr/0024-licence-mit.md)).

```{toctree}
:caption: User guide
:maxdepth: 2

Getting started <guide/01-getting-started>
Modules and services <guide/02-modules-and-services>
Schemas and OpenAPI <guide/03-schema-and-openapi>
CLI and MCP <guide/04-cli-and-mcp>
```

```{toctree}
:caption: Migrating
:maxdepth: 2

From Axum <migration/from-axum>
From Fastify <migration/from-fastify>
From Fiber <migration/from-fiber>
```

```{toctree}
:caption: Reference
:maxdepth: 2

Architecture <architecture>
Error codes <errors>
Threat model <threat-model>
Benchmarks <benchmarks>
```

```{toctree}
:caption: Project
:maxdepth: 2

Feature matrix <feature-matrix>
Verification status <verification-status>
Versioning and stability <stability>
Changelog <changelog>
Security policy <security>
Contributing <contributing>
```

```{toctree}
:caption: Architecture decisions
:maxdepth: 2

Decision records <adr/index>
ADR 0001 — Toolchain, dependencies, licence <adr/0001-toolchain-dependencies-license>
ADR 0002 — Runtime, HTTP adapter and request pipeline <adr/0002-runtime-http-pipeline>
ADR 0003 — Router ambiguity and URI handling <adr/0003-router-semantics>
ADR 0004 — Root-scope providers, extractor model and naming <adr/0004-di-root-scope-and-naming>
ADR 0005 — Feature policy <adr/0005-feature-policy>
ADR 0006 — Modules, scoped providers, plugins, hooks and Tower layers <adr/0006-modules-scopes-hooks-layers>
ADR 0007 — Typed configuration loading and diagnostics <adr/0007-configuration-loading>
ADR 0008 — Schema model, validation and derive macros <adr/0008-schema-validation-derives>
ADR 0009 — Route documentation, OpenAPI 3.1, TypeScript SDK, compatibility <adr/0009-route-docs-openapi-sdk>
ADR 0010 — `steelwake` CLI, scaffolding and licence allowance <adr/0010-cli-scaffolding>
ADR 0011 — Agent manifest v1 <adr/0011-agent-manifest>
ADR 0012 — MCP stdio server (`steelwake mcp serve`) <adr/0012-mcp-stdio-server>
ADR 0013 — PostgreSQL plugin (`steelwake-postgres`) <adr/0013-postgres-plugin>
ADR 0014 — Redis plugin (`steelwake-redis`) <adr/0014-redis-plugin>
ADR 0015 — Authentication, authorization and HTTP edge policy (`steelwake-auth`) and two core additions <adr/0015-auth-and-http-edge>
ADR 0016 — WebSocket/SSE (`steelwake-realtime`), TLS, HTTP/2, write-stall protection and TLS for the data plugins <adr/0016-realtime-tls-http2>
ADR 0017 — Observability and health (`steelwake-telemetry`) and a per-request span in core <adr/0017-telemetry>
ADR 0018 — Durable queue and scheduler (`steelwake-queue`) <adr/0018-queue-scheduler>
ADR 0019 — S3-compatible storage (`steelwake-storage`) and SMTP email (`steelwake-email`) <adr/0019-storage-email>
ADR 0020 — Optional adapters: what exists, what is deferred, and why (SQLite, OpenID Connect, MySQL, SeaORM, GraphQL, gRPC, AI) <adr/0020-optional-adapters>
ADR 0021 — Security audit approach <adr/0021-security-audit>
ADR 0022 — Hot-path contention: per-connection shutdown signals and a counter for admission <adr/0022-hot-path-contention>
ADR 0023 — Rename the framework from its first working title to "Gunwale" <adr/0023-rename-to-gunwale>
ADR 0024 — Licence: MIT <adr/0024-licence-mit>
ADR 0025 — Name, trademark, package and domain review <adr/0025-name-review>
ADR 0026 — Rename the framework from "Gunwale" to "Steelwake" <adr/0026-rename-to-steelwake>
ADR 0027 — Request-path performance <adr/0027-request-path-performance>
ADR 0028 — Error path, connection state and what did not help <adr/0028-error-path-and-connection-state>
ADR 0029 — HTTP/1.1 connection loop with Hyper as the fallback <adr/0029-http1-connection-loop>
ADR 0030 — Request headers built on demand <adr/0030-lazy-request-headers>
ADR 0031 — Two experiments that did not pay: an inline request ID and io_uring <adr/0031-allocation-and-io-uring-experiments>
ADR 0032 — Rate limits and token revocation in `steelwake-auth` <adr/0032-rate-limits-and-revocation>
```
