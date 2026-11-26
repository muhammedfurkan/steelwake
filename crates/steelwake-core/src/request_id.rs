//! Request ID validation and generation.
//!
//! IDs are correlation handles, not secrets or security tokens. Client-supplied
//! values are accepted only if short and drawn from a conservative charset, so
//! they are safe to echo in headers and logs; otherwise a fresh ID is generated.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use http::HeaderMap;

/// Header carrying the request ID in both directions.
pub(crate) const HEADER: &str = "x-request-id";
const MAX_LEN: usize = 128;

/// Generates unique, hard-to-guess-by-accident IDs without extra dependencies.
pub(crate) struct RequestIdGenerator {
    state: RandomState,
    counter: AtomicU64,
}

impl RequestIdGenerator {
    pub(crate) fn new() -> Self {
        Self {
            state: RandomState::new(),
            counter: AtomicU64::new(0),
        }
    }

    /// 32 lowercase hex digits, formatted on the stack so that the only allocation is the shared string itself.
    pub(crate) fn next(&self) -> Arc<str> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let a = self.state.hash_one(n);
        let b = self.state.hash_one(a ^ n.rotate_left(32));
        let mut buffer = [b'0'; 32];
        for (half, value) in [a, b].into_iter().enumerate() {
            for digit in 0..16 {
                buffer[half * 16 + digit] = HEX[((value >> (60 - 4 * digit)) & 0xf) as usize];
            }
        }
        std::str::from_utf8(&buffer).map_or_else(|_| Arc::from("0".repeat(32)), Arc::from)
    }
}

/// Returns the client's request ID if it is valid.
pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Arc<str>> {
    let value = headers.get(HEADER)?.to_str().ok()?;
    is_valid(value).then(|| Arc::from(value))
}

fn is_valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_table() {
        assert!(is_valid("abc-123_X.y"));
        assert!(!is_valid(""));
        assert!(!is_valid("has space"));
        assert!(!is_valid("semi;colon"));
        assert!(!is_valid("new\nline"));
        assert!(!is_valid(&"a".repeat(MAX_LEN + 1)));
        assert!(is_valid(&"a".repeat(MAX_LEN)));
    }

    #[test]
    fn generated_ids_are_unique_and_valid() {
        let generator = RequestIdGenerator::new();
        let a = generator.next();
        let b = generator.next();
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(is_valid(&a));
        // The stack formatting must agree with the formatting it replaced.
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
    }
}
