# ADR 0015 — Authentication, authorization and HTTP edge policy (`steelwake-auth`) and two core additions

Status: accepted

## Decision
### Core additions (additive; no existing behaviour changed)
* `steelwake::PeerAddr(SocketAddr)`: the network server puts the TCP peer in the request extensions; `steelwake-testing` does the same for in-process
  requests (default `127.0.0.1:49152`, `RequestBuilder::peer("ip:port")` to choose; it is an error on a real-socket request, whose peer cannot be spoofed).
* `App::outer_layer(layer)` / `OuterService`: a Tower layer around the **whole** pipeline (request ID, routing, `404`/`405`/automatic `OPTIONS`, overload, hooks, handler).
  Route layers and hooks never see unrouted requests, so a CORS preflight for a `GET`-only route or an unknown path could not be answered there. First added = outermost; the
  layer's service must be infallible (`Error = Infallible`). The type-erased stack is built once at `build`; `AppService` stays `Clone`, and `TestClient`/`TestServer` go through it.
* `AppError::into_problem_response(request_id)`: renders the safe public problem+json for code that answers outside the pipeline (edge layers).

### `steelwake-auth`
* **JWT** (`jsonwebtoken` 9.3, `ring`; no `use_pem`, see below). `JwtVerifier` and `JwtIssuer` are separate types, so a verifying service holds no signing key.
  Algorithms are an **explicit required allow-list** (HS256/384/512, RS256, ES256, ES384, EdDSA; there is no `none`); a verifier allows either symmetric or asymmetric algorithms, never both;
  the token's algorithm must be allowed *and* equal the algorithm the selected key was registered with. Exact `iss`; `aud` must contain a configured audience; `exp`, `nbf`, `sub`, `iss`, `aud` required;
  skew ≤ 120 s (default 30); lifetime (`exp − iat`, or `exp − now` when `iat` is missing) ≤ `max_token_lifetime_secs` (default 1 h, ≤ 30 d); `iat` in the future is refused; `crit` headers refused; tokens ≤ 8 KiB.
  Claims: `roles` (array) and `scope` (space-separated), vocabulary = visible ASCII ≤ 128 bytes, ≤ 64 each. HMAC secrets ≥ 32 bytes.
* **Rotation policy.** Keys are a `KeySet` of `kid`-labelled keys; `kid` selects the key, no `kid` is accepted only while exactly one key is active; `VerificationKey::retire_at` ends a key's grace period;
  `JwtVerifier::replace_keys` swaps the whole set atomically at run time (an invalid replacement is refused and the old set stays). Issuance signs with one key and stamps its `kid`.
* **Failure handling.** `Rejection` reasons are logged at `debug` only. The client sees `401` with `WWW-Authenticate: Bearer error="invalid_token"` (or `invalid_request` for a malformed/ambiguous header: two
  `Authorization` headers, `Bearer` followed by anything but one space, a non-token68 token). Presented-but-bad credentials are **always** `401`, also on public routes; they never degrade to anonymous.
  Another scheme (`Basic`) counts as "no bearer credentials". Tokens are not accepted from the query string; a cookie source (`TokenSource::bearer_or_cookie`) is opt-in, refuses the same cookie twice, and the bearer header wins.
* **Typed `Principal`** (extractor; `401` if absent) with roles and scopes. Ownership checks stay in the application.
* **RBAC, deny by default.** `install(app, verifier, source)` adds a root `on_request` hook (`authenticate`) and a root `pre_parsing` hook (`deny_undeclared`). A route is reachable only if a hook in its own scope called
  `require(Access…)` or `public()`; otherwise `403` and a `warn` naming the path. `Access` = ANDed `any_role`/`all_roles`/`any_scope`/`all_scopes`; `401` without a principal, `403` (no role names in the body) when unsatisfied.
  Authorisation runs before the body is read. Sibling modules never inherit each other's rules (hooks of siblings do not run: tested with admin/billing/posts).
* **Passwords** (`argon2` 0.5, Argon2id v19, PHC strings, 16-byte random salt): OWASP floor defaults (19 MiB, t = 2, p = 1), validated and capped (≤ 1 GiB, t ≤ 10, p ≤ 16); work runs on the blocking pool behind a semaphore with a queue timeout
  (`503` when full); passwords outside `min_len..=max_len` (default 8..=256, ≤ 1024) are refused before hashing (`verify` returns `false` without any work); stored hashes that are not Argon2id, lack a salt/digest or exceed the caps are `500`, never a pass;
  `needs_rehash`; `verify_dummy` for the unknown-user branch.
* **CORS** (`CorsLayer`, outer layer). Default deny. Exact origins (`scheme://host[:port]`, compared case-insensitively), or the single entry `*` only without credentials; `*` with credentials, `*` mixed with others, `null`, paths,
  userinfo, `TRACE`/`CONNECT` and wildcard header lists are configuration errors. Preflights are answered at the edge (also for unknown paths); a disallowed preflight is `403` with no CORS headers; allowed ones echo only the exact origin and the validated subset of requested headers.
  Actual responses (including `404`/`405`) get `Access-Control-Allow-Origin`, credentials and expose headers when allowed; `Vary: Origin` is always added so caches key on it.
* **Trusted proxies** (`ProxyLayer`, outer layer; `ClientInfo` extractor). Only a peer inside the explicit CIDR list may speak for the client; rightmost-untrusted `X-Forwarded-For`; malformed entries, > 32 hops or > 2 KiB make the whole header untrusted
  (the peer is reported); `X-Forwarded-Proto` is believed only from trusted peers; from any other peer `X-Forwarded-For/-Proto/-Host`, `X-Real-IP` and `Forwarded` are **removed** so nothing downstream can be fooled. IPv4-mapped IPv6 peers are normalised. An empty list trusts nobody; `Forwarded` (RFC 7239) is not parsed.
* **CSRF** (`CsrfLayer`, outer layer): no secret to manage — Origin / Referer / Fetch-Metadata verification on unsafe methods (OWASP's recommended defence for modern browsers), applied by default only to requests that carry a `Cookie` (pure bearer clients are not exposed). `Sec-Fetch-Site: cross-site` and
  (by default) `same-site` are refused unless the Origin is explicitly listed; otherwise the Origin (or Referer's origin) must be listed or have the same host[:port] as `Host`; `null`, mismatches and "neither header" are `403`. `SetCookie` builds `Set-Cookie` with `Secure; HttpOnly; SameSite=Lax; Path=/` by default and refuses
  injection characters, `SameSite=None` without `Secure`, and `__Host-`/`__Secure-` names that break their rules.
* **No custom crypto.** Signatures: `jsonwebtoken`/`ring`. Hashing: `argon2`. Randomness: `getrandom` (`jti`, edge request IDs) and the `argon2`/`password-hash` OS RNG.
* **`jsonwebtoken` without `use_pem`.** Its PEM support pulls `simple_asn1` → `time`, and `time` < 0.3.47 has RUSTSEC-2026-0009 (stack-exhaustion DoS) while 0.3.47 needs rustc 1.88 (MSRV is 1.85). `cargo deny` failed once the old `time` was pinned, so PEM
  handling is a 100-line bounds-checked DER reader (`pem.rs`) that only locates the key bytes in a `PUBLIC KEY` (SPKI) / `PRIVATE KEY` (PKCS#8) container and checks it holds the right key type (RSA, P-256, P-384, Ed25519); `ring` does everything cryptographic. Keys are operator-supplied configuration,
  and the reader is exercised by fixtures, wrong-type and mutation tests. `time` is no longer in the dependency graph.

## Consequences
* Not provided: OAuth/OIDC (state/PKCE/nonce, callback allowlist), token revocation/denylist, refresh-token storage, rate limiting, JWKS fetching, `Forwarded` header parsing, TLS. OAuth/OIDC was deferred in this ADR and added later (ADR 0020).
* `require`/`public` must be declared per scope: forgetting one closes the route (`403`), which is the point, but the failure is only visible at request time (a `warn` is logged). A build-time check would need a route-descriptor extension (not done).
* Authorisation of `pre_parsing` default-deny runs after path/query/header extractors, so a malformed path parameter on an undeclared route answers `400` before `403`; declared routes authorise in `on_request`, before anything is parsed.
* The CORS layer cannot see which route matched, so its policy is global; per-route CORS is not offered.
* `Passwords` copies the password into the blocking task as a `String` and does not zeroize it (no `zeroize` dependency); the memory is not scrubbed.
* Key rotation is process-local: `replace_keys` must be called by the application (for example from a timer that reads a secret store); this crate does not fetch keys.
