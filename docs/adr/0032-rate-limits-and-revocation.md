# ADR 0032 — Rate limits and token revocation in `steelwake-auth`

Status: accepted (extends ADR 0015; additive)

## Context
ADR 0015 left rate limiting and token revocation to the application. The threat model names the consequences: sustained login attempts can fill
the password-hashing gate for everyone, a flood of `begin()` calls can fill the OpenID Connect pending table, and a stolen token works until `exp`.

## Decision
### `RateLimiter`
* **GCRA, one timestamp per key.** `RateLimitConfig { max_requests, window_ms, max_keys }`: a burst of `max_requests`, regained evenly over the window.
  A refused request costs nothing. Over the limit: `429` `SWK-E160` with `Retry-After`.
* **Hooks and a direct call.** `per_client()` (address from `ClientInfo` with `ProxyLayer`, otherwise the TCP peer; an IPv6 client is its /64),
  `per_principal()` (issuer and subject, anonymous callers by address) and `check(key)` for anything else. Nothing is limited by default.
* **In process only.** Each instance allows the full limit. A limit across instances belongs at the proxy; a shared store on every request was judged too
  much latency and failure behaviour to hide behind a hook.
* **Bounded memory.** At most `max_keys` buckets (default 65 536). A full table first drops idle keys (at most one search per second); after that new keys share one
  overflow bucket. Refusing new keys would let a flood lock everybody out, and admitting them would switch the limit off.
* Keys are kept as randomly seeded 64-bit hashes, not as text.

### Revocation
* **`Revocations`**, a trait with one asynchronous lookup per authenticated request. An error refuses the request with that error (fail closed).
* **`RevocationList`**, the in-process implementation: by token (`jti`) until the token has expired, or by subject for every token issued until now. Bounded; a full list
  refuses new revocations (`503`) instead of forgetting old ones. It is lost on restart and not shared, so several instances need their own `Revocations` over a shared store.
* `install_with_revocations` / `authenticate_with_revocations` next to the unchanged `install` / `authenticate`. A revoked token is an ordinary `401` `invalid_token`.
* `Principal::issued_at` (the `iat` claim). A token without `iat` counts as issued before a subject revocation.

## Consequences
* No new dependencies and no new error codes.
* A subject revocation has a resolution of one second: a token issued in the same second is revoked too. A token from an issuer whose clock is ahead can carry a later `iat` and survive.
* A full `RevocationList` forgets a subject 30 days (the longest token lifetime) plus clock skew after the revocation. A token **without `iat`** whose `exp` lies beyond that is
  refused as too long-lived until then and accepted afterwards. `JwtIssuer` always writes `iat`; another issuer must do so too. The `revocation` fuzz target found this; it is
  documented rather than fixed, because keeping such entries forever would let the list fill up for good.
* The check runs once per request. Open WebSocket and SSE sessions are not closed when their token is revoked; `max_lifetime_ms` bounds them.
* Not provided: shared rate limits, a ready-made Redis or PostgreSQL `Revocations`, refresh tokens.
