//! Property-based fuzz smoke for the callback boundary (not coverage-guided fuzzing): whatever the browser sends as the
//! callback query or binding, `complete` never panics, answers `400 SWKOI-001` for anything that is not a live sign-in of this
//! client, and never contacts the provider (the issuer below is unreachable on purpose).

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use proptest::prelude::*;
use steelwake_oidc::{Oidc, OidcConfig};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1500))]

    #[test]
    fn arbitrary_callbacks_are_refused_without_a_provider_call(query in "\\PC{0,300}", binding in "\\PC{0,80}") {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let outcome = runtime.block_on(async {
            let oidc = Oidc::connect(&OidcConfig::new("http://127.0.0.1:1", "client", "https://app.example.test/cb")).unwrap();
            oidc.complete(&query, &binding).await
        });
        let error = outcome.expect_err("no sign-in was started, nothing can succeed");
        prop_assert_eq!(error.code(), "SWKOI-001");
    }
}
