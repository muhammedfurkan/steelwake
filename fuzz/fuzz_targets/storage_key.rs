//! Object-key validation. Properties: no panic, and an accepted key obeys every rule the documentation states
//! (1..=1024 bytes, no leading or trailing `/`, no empty, `.` or `..` segment, no control or reserved characters).
#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(key) = std::str::from_utf8(data) else { return };
    if steelwake_storage::validate_key(key).is_ok() {
        assert!(!key.is_empty() && key.len() <= 1024);
        assert!(!key.starts_with('/') && !key.ends_with('/'));
        assert!(key.split('/').all(|s| !s.is_empty() && s != "." && s != ".."));
        assert!(!key.chars().any(|c| c.is_control() || "\\{}^%`]\"[><~#|*?".contains(c)), "bad character accepted: {key:?}");
    }
});
