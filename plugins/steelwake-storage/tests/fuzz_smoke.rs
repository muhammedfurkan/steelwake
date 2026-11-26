//! Property-based fuzz smoke for object-key validation (not coverage-guided fuzzing): arbitrary text never panics, and a
//! key that is accepted can never escape its prefix or carry a character the policy forbids.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use proptest::prelude::*;
use steelwake_storage::validate_key;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5000))]

    #[test]
    fn accepted_keys_are_safe(key in "\\PC{0,200}") {
        if validate_key(&key).is_ok() {
            prop_assert!(!key.is_empty() && key.len() <= 1024);
            prop_assert!(!key.starts_with('/') && !key.ends_with('/'));
            prop_assert!(key.split('/').all(|s| !s.is_empty() && s != "." && s != ".."), "{key:?}");
            prop_assert!(!key.chars().any(|c| c.is_control() || "\\{}^%`]\">[~#|*?".contains(c)), "{key:?}");
        }
    }

    #[test]
    fn path_like_keys_with_traversal_tricks_are_refused(
        parts in proptest::collection::vec(prop_oneof![Just(".."), Just("."), Just(""), Just("a"), Just("%2e%2e"), Just("..\\\\x"), Just("b c")], 1..6),
    ) {
        let key = parts.join("/");
        if validate_key(&key).is_ok() {
            prop_assert!(parts.iter().all(|p| !matches!(*p, ".." | "." | "" | "%2e%2e")), "{key:?}");
        }
    }
}
