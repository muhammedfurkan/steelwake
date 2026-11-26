# ADR 0026 — Rename the framework from "Gunwale" to "Steelwake"

Status: accepted (maintainer decision, 2026-11-26) · public contract change · supersedes the name in ADR 0023

## Decision
The name **Gunwale** is replaced by **Steelwake** (steel, and the wake a vessel leaves behind). Nothing had been released, so the change is
mechanical.

Reason: the review in ADR 0025 found businesses and a package with the name Gunwale, among them a UK software-services business, and
several taken namespaces (GitHub user, Docker Hub namespace, `gunwale.com`, `gunwale.net`). Renaming is cheapest before the first release.

## How the replacement name was chosen
About a hundred candidates were screened on 2026-11-26 against crates.io, npm, PyPI, RubyGems, GitHub accounts and web searches.
Names with a same-name software product or company, names containing "Rust" (the Rust Foundation trademark policy restricts it), and
names that clash with an existing Rust web framework (the `Iron*` family) were dropped. For **Steelwake** the checks found:

* crates.io, npm, PyPI, RubyGems: no package named `steelwake`.
* Web search: no software, framework, company or trademark with the name.
* Domains (RDAP, one moment in time): `steelwake.dev` and `steelwake.io` showed no registration; `steelwake.com` is registered and
  shows a nearly empty page.
* GitHub: a user named `steelwake` does not exist at the time of the check; Docker Hub shows no repositories under that name.

**This is not a trademark clearance and not legal advice.** The official registers (USPTO, EUIPO, UK IPO, WIPO, TürkPatent) still
have to be searched by the maintainer or counsel before anything is published or reserved; see the checklist in ADR 0025.

## What changed (one mechanical change)
* Crates: `gunwale` → `steelwake`, `gunwale-core` → `steelwake-core`, and likewise `-macros`, `-cli`, `-testing`, `-auth`, `-postgres`,
  `-redis`, `-realtime`, `-telemetry`, `-queue`, `-storage`, `-email`, `-oidc`, `-sqlite`; Rust paths `gunwale_*` → `steelwake_*`;
  directories and file names renamed to match (`gunwale.toml` → `steelwake.toml`).
* CLI binary `gunwale` → `steelwake`.
* Environment variables `GUNWALE_*` → `STEELWAKE_*`.
* **Stable error-code prefixes** `GWL-`, `GWLC-`, `GWLM-`, `GWLST-`, `GWLEM-`, `GWLOI-`, `GWLRT-` → `SWK-`, `SWKC-`, `SWKM-`, `SWKST-`,
  `SWKEM-`, `SWKOI-`, `SWKRT-` (numbers unchanged). `docs/errors.md`, the OpenAPI and manifest fixtures and the SDK output were
  regenerated. There were no released consumers.
* Metric names `gunwale_*` → `steelwake_*`, the `x-gunwale-undocumented` extension → `x-steelwake-undocumented`.
* Docs (English and Turkish), templates, benchmark apps, scripts and CI use the new name. The recorded raw benchmark data keeps its
  measurements; the server label was renamed.
* The GitHub repository was renamed to `steelwake`; the Pages site moves to `/steelwake/`.

## Consequences
* Old error codes and `GUNWALE_*` variables are gone with no compatibility shim (nothing was released).
* TLS test fixtures were regenerated because the client certificate carried the old name.
* ADR 0023 and ADR 0025 keep the old name on purpose: they are the record of how the earlier name was chosen and rejected.
