# ADR 0025 — Name, trademark, package and domain review

Status: **decided: rename** (review dated 2026-11-26, decision recorded in [ADR 0026](0026-rename-to-steelwake.md)) · supersedes the search claims in ADR 0023

This is a desk review from public registries and web searches. It is **not a trademark clearance and not legal advice**: the official
trademark registers cannot be searched from the tooling used here, and an empty search result is not evidence that a mark is free.
Nothing was reserved, registered or published; every crate is `publish = false`.

## Correction to ADR 0023
ADR 0023 said that web searches found no software or business called Gunwale. That was too strong. The searches below found
several businesses and one software package with the same name. The rename itself stands until the maintainer decides otherwise.

## Findings (2026-11-26)

### Package registries
| Registry | Result |
|---|---|
| crates.io | No crate named `gunwale` or `gunwale-*`; a search for the word returns nothing |
| npm | No package `gunwale`, `gunwale-cli` or `@gunwale/core`; a search returns nothing |
| PyPI | No project `gunwale` or `gunwale-sdk` |
| Homebrew | No formula `gunwale` |
| RubyGems | **`gunwale` exists** (version 0.8.1, a CSV-to-database import tool, MIT, about 4 000 downloads, repository `packfiles/gunwale`). Different language and purpose, same name |
| Docker Hub | The namespace **`gunwale` is taken** (three personal repositories) |

### Accounts and domains
| Item | Result |
|---|---|
| GitHub | The user `gunwale` is **taken** (personal account created in 2013, no product visible). Seven more accounts have similar names. The project lives under a personal account for now |
| `gunwale.com` | **Registered** since 2004; shows a registrar "coming soon" page |
| `gunwale.net` | **Registered** in 2023, behind Cloudflare (returns 403); a directory lists it as the website of a UK company named Gunwale Limited |
| `.dev`, `.io`, `.org`, `.app`, `.co`, `.ai`, `.tech`, `.eu` | RDAP reports no registration. This is a lookup at one moment, not a reservation |
| `.rs`, `.com.tr`, `.cloud` | Not checked (no RDAP answer or rate limited) |

### Businesses using the name (third-party directory listings, not verified)
* Gunwale Limited, Weston-super-Mare, UK (business-support services; website `gunwale.net`).
* "GunWale", Nottingham, UK, described as building mobile and web applications (1–10 employees). It may be the same business as the previous entry; this was not confirmed.
* Gunwale LLC, El Dorado Hills, California.
* Gunwale, Inc. and Gunwale Marine, Inc., Florida, listed as inactive.

A software-services business using the same word is the finding that matters most: it overlaps with class 42 (software
development) and, depending on the jurisdiction, can support an objection even without a registration.

### Trademark registers
Not searched. The USPTO, EUIPO, UK IPO, WIPO and TürkPatent databases need an interactive search; web searches returned no record
for the word, which proves nothing.

## Assessment
The package names on crates.io and npm are free, so nothing technical blocks a later publication. The name itself carries a
**moderate risk**: same-name software services exist (at least in the UK), a same-name package exists in another ecosystem, and the
GitHub and Docker Hub namespaces and the two most common domains are taken. A renaming costs a mechanical change today (ADR 0023
was one) and a breaking change for every user after the first release.

## Options for the maintainer
1. **Keep the name.** Run the official searches below first; if the UK software business turns out to be active in developer tools
   or has a registered mark in classes 9 or 42, treat that as a stop. Keep using a personal or differently named GitHub organisation
   (for example `gunwale-rs`) and publish under the `gunwale-*` crate names.
2. **Rename again** before any publication. Cheapest now.
3. **Defer.** Keep the repository private or unpublished and decide with counsel.

## Checks that only the maintainer or counsel can finish
- [ ] Search the word mark `GUNWALE` (and close variants such as `GUNNEL`, `GUNWHALE`) in classes 9, 35 and 42 at the USPTO, EUIPO, UK IPO, the WIPO Global Brand Database and TürkPatent, and record the results here with the date.
- [ ] Check the UK companies above (Companies House record, website, what they sell) and decide whether they are a conflict.
- [ ] Decide which GitHub organisation and domain to use; register the domain only after the trademark checks.
- [ ] Re-run the registry lookups on the day anything is reserved or published.
- [ ] Record the decision below.

## Decision
The maintainer chose option 2 on 2026-11-26: the framework is renamed to Steelwake ([ADR 0026](0026-rename-to-steelwake.md)). The checklist above still
applies to the new name before anything is published. Until then nothing is published, no crate or package name is reserved, and no
domain is registered.
