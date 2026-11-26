# ADR 0021 — Security audit approach

Status: accepted

## Decision
* **Pin the transport's behaviour with tests instead of re-implementing it.** HTTP framing is `hyper`'s job. `crates/steelwake-core/tests/wire_attacks.rs` sends smuggling and malformed-message attempts over a real socket and asserts the safe outcomes (4xx and close, or chunked framing, never a second request leaked from a body). Where `hyper` is more tolerant than a strict reading of the RFC (`Transfer-Encoding: chunked, chunked`, `identity, chunked`), the test records the observed behaviour and `docs/threat-model.md` states the residual risk (a disagreeing front proxy) instead of the test pretending the server refuses it.
* **Fuzzing is property-based smoke, not coverage-guided.** `cargo-fuzz` needs a nightly toolchain; the libFuzzer targets in `fuzz/` were added later and complement these suites. `proptest` suites (`crates/steelwake-core/tests/fuzz_smoke.rs`, and one per plugin for cron, object keys and the OIDC callback) check: no panic, no 5xx, error answers never echo the input. A deliberate sabotage of one property confirmed that it executes. Coverage-guided fuzzing remains a recorded gap.
* **Dependency audit = `cargo deny check advisories`** (RustSec database); `cargo-audit` is not installed. **No advisory is suppressed.** When the SQLite adapter's dependency tripped RUSTSEC-2026-0459, the adapter was excluded from the workspace instead of adding an ignore (ADR 0020); that decision belongs to the maintainers.
* **Secrets:** pattern scan of the tree (Python, not `grep`: the local `grep` wrapper had silently returned nothing the first time) plus canary tests in the adapters. `.gitignore` re-allows the two throwaway fixture directories that its own `*.pem`/`*.key` rules would otherwise exclude from a future commit.

## Consequences
* A `hyper` upgrade that changes framing behaviour fails `wire_attacks.rs` and forces a conscious decision.
* The threat model was written by the project's authors; an independent human review is still required before release.
