//! Arbitrary token text against an HS256 verifier. Properties: no panic; a token that is not one of the three
//! dot-separated base64url segments is never accepted; the verifier never accepts without the shared secret, which the
//! fuzzer does not know, so any `Ok` must come from a structure that really verifies (reported as a crash to look at).
#![no_main]

use std::sync::OnceLock;

use libfuzzer_sys::fuzz_target;
use steelwake_auth::{JwtAlgorithm, JwtConfig, JwtVerifier, KeySet, VerificationKey};

fn verifier() -> &'static JwtVerifier {
    static VERIFIER: OnceLock<JwtVerifier> = OnceLock::new();
    VERIFIER.get_or_init(|| {
        let key = VerificationKey::hmac("k1", JwtAlgorithm::Hs256, b"fuzz-secret-0123456789abcdef-0123456789")
            .expect("key");
        JwtVerifier::new(
            JwtConfig::new("https://auth.example.test", &["steelwake-api"], &[JwtAlgorithm::Hs256]),
            KeySet::new().with(key).expect("key set"),
        )
        .expect("verifier")
    })
}

fuzz_target!(|data: &[u8]| {
    let token = String::from_utf8_lossy(data);
    if let Ok(principal) = verifier().verify(&token) {
        panic!("accepted a token the fuzzer cannot have signed: {principal:?}");
    }
});
