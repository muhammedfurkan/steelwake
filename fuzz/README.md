# Fuzz targets (libFuzzer, nightly only)

Separate crate with its own `[workspace]`, so it never affects the stable workspace gate.

```bash
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz
cd fuzz
cargo +nightly fuzz run http_request -- -max_total_time=120   # HTTP/1 request pipeline
cargo +nightly fuzz run jwt_verify   -- -max_total_time=120   # JWT verification
cargo +nightly fuzz run storage_key  -- -max_total_time=120   # storage key validation
cargo +nightly fuzz run rate_limit   -- -max_total_time=120   # rate limiter against a token bucket model
cargo +nightly fuzz run revocation   -- -max_total_time=120   # revocation list against a list that never forgets
```

`rate_limit` and `revocation` set the clock themselves through methods that exist only under `cfg(fuzzing)`, which `cargo fuzz` sets.

`corpus/` holds a small set of seed inputs per target (libFuzzer grows it while fuzzing; do not commit the grown corpus). The longest run so far was one hour for each of the first three targets (2026-12-23, about 238 million runs in total, no crash); that is **not** a repeated fuzzing campaign. `rate_limit` and `revocation` ran for about six minutes each: coverage stopped growing within three.
Crashing inputs would appear under `fuzz/artifacts/`; none is open. The `revocation` target found one case, documented at `RevocationList::revoke_subject`.
