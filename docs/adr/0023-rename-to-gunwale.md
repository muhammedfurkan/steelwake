# ADR 0023 — Rename the framework from its first working title to "Gunwale"

Status: accepted (maintainer decision, 2026-11-26) · public contract change

## Decision
The first working title is replaced by **Gunwale** (the top edge of a boat's side; nautical, like many Rust project names).

Reason: a trademark and registry review of the working title found existing filings and businesses using the same name in software classes (9 and 42).
On 2026-11-26 crates.io, npm and PyPI had no package by that name. **A later review (ADR 0025) found same-name businesses, a RubyGems package and taken GitHub, Docker Hub and domain names, so the first search result recorded here was too optimistic.**
**This is not a trademark clearance and not legal advice.** Nothing was reserved, registered or published; every crate is `publish = false`.
Before anything is reserved, run an official trademark search (USPTO, EUIPO, TürkPatent, UK IPO; classes 9 and 42) and re-check registries and domains on the day.

## What changed (one mechanical change)
* Crates: the framework crate becomes `gunwale`, its `-core` crate `gunwale-core`, and likewise `-macros`, `-cli`, `-testing`, `-auth`, `-postgres`, `-redis`, `-realtime`, `-telemetry`, `-queue`, `-storage`, `-email`, `-oidc`, `-sqlite`; Rust paths become `gunwale_*`; directories renamed to match.
* CLI binary `gunwale`; project file `gunwale.toml`.
* Environment variables: the `GUNWALE_*` prefix (configuration prefix, test-service overrides, external-service test variables).
* **Stable error-code prefixes** `VEY-`, `VEYC-`, `VEYM-`, `VEYST-`, `VEYEM-`, `VEYOI-`, `VEYRT-` → `GWL-`, `GWLC-`, `GWLM-`, `GWLST-`, `GWLEM-`, `GWLOI-`, `GWLRT-` (numbers unchanged). `docs/errors.md`, the OpenAPI and manifest fixtures and the SDK output were regenerated or rewritten accordingly. Anything that matched on the old codes (clients, dashboards, alerts) must be updated; there were no released consumers.
* Docs, templates, benchmark apps, scripts and CI use the new name. The recorded raw benchmark data keeps its measurements; the server label was renamed.

## Consequences
* Old error codes and the old environment variables are gone with no compatibility shim (nothing was released).
* The TLS test fixtures were regenerated because the client certificate carried the old name.
