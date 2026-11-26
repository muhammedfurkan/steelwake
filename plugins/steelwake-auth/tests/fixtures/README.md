Throwaway key pairs generated with `openssl genpkey` only for these tests (ES256 x2, ES384, Ed25519, RS256) and one SEC1 `EC PRIVATE KEY` (converted from the ES256 key) used to check it is refused.
They protect nothing and are not used anywhere else. Never reuse them.
