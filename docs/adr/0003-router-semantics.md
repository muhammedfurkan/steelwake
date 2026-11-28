# ADR 0003 — Router ambiguity and URI handling

Status: accepted

## Decision
* Engine: `matchit` 0.9 (one pattern → one `PathEntry` holding a per-method table). Method is matched
  *after* the path, so unknown path = 404, known path + wrong method = 405 with a deterministic
  `Allow` (canonical order GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS, TRACE, CONNECT, extensions;
  HEAD implied by GET, OPTIONS always present).
* Patterns: `/users/{id}`, terminal `{*rest}`. Parameter names `[A-Za-z_][A-Za-z0-9_]*`, unique per
  pattern; a parameter must be a whole segment. Static segments are restricted to ASCII unreserved
  and sub-delimiter characters; `%`, `{`, `}`, whitespace and non-ASCII are rejected at registration
  (**patterns are matched against the raw path; write literal characters, never encodings**).
* Precedence static > parameter > wildcard is matchit's. Two patterns that overlap ambiguously
  (`/a/{x}` vs `/a/{y}`) fail at `build` with `SWK-E003`; exact duplicate method+path fails at
  registration with `SWK-E002`. Nothing is overwritten silently.
* Trailing slash is distinct (`/a` ≠ `/a/`). The query string never participates in matching.
* **Matching uses the raw path; there is no normalisation and no double decoding.** An encoded
  static segment (`/%75sers`) does not match `/users`.
* Each parameter value is decoded **once**, after routing (`percent.rs`): malformed `%XX`,
  invalid UTF-8, and decoded `/`, `\`, NUL or control characters are rejected with `SWK-E101` (400).
  Wildcard captures may contain *literal* `/` (that is their purpose) but never an encoded one.
  A wildcard capture that contains a `.` or `..` segment once decoded (`/files/../x`,
  `/files/%2e%2e/x`, `/files/a/%2E/b`) is rejected the same way (`SWK-E101`, 400); names that merely
  contain dots (`.hidden`, `a..b`, `...`) are fine. There is no opt-out. A single-segment `{param}` is
  not affected: it has no separator to climb with. This removes the cheapest traversal, not the
  need for care: decoded values are **never** to be used as filesystem paths without the caller's
  own sanitisation (documented requirement for any future static-file plugin), because symlinks,
  absolute-path replacement by `Path::join`, platform-specific names and double encoding by an
  upstream proxy are not this layer's to catch.
* HEAD: explicit HEAD route wins; otherwise the GET handler answers with body dropped and
  `Content-Length` preserved. OPTIONS: explicit route wins; otherwise `204` + `Allow` for matched
  paths only (CORS preflight is a separate, later concern).
* Request target must be origin-form (`/…`); `*` and absolute-form targets get 400.

## Consequences
Proxy consistency: a front proxy that normalises `//`, `/./`, or decodes `%2F` before forwarding can
disagree with Steelwake; deployments should reject or pass such paths verbatim. Revisit if a rewriting
use-case appears (would need an opt-in policy and an ADR).
