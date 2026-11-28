//! Request ID validation and generation.
//!
//! IDs are correlation handles, not secrets or security tokens. Client-supplied
//! values are accepted only if short and drawn from a conservative charset, so
//! they are safe to echo in headers and logs; otherwise a fresh ID is generated.

use std::cell::Cell;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use http::{HeaderMap, HeaderName};

/// Header carrying the request ID in both directions.
pub(crate) const HEADER: &str = "x-request-id";
/// [`HEADER`] as a name, built at compile time rather than on every response.
pub(crate) const HEADER_NAME: HeaderName = HeaderName::from_static(HEADER);

/// Hands each thread its own number, so that counting needs no shared counter.
static THREADS: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// This thread's number (0 until first use) and how many IDs it has generated.
    static LOCAL: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}
const MAX_LEN: usize = 128;

/// Generates unique, hard-to-guess-by-accident IDs without extra dependencies.
pub(crate) struct RequestIdGenerator {
    state: RandomState,
}

impl RequestIdGenerator {
    pub(crate) fn new() -> Self {
        Self {
            state: RandomState::new(),
        }
    }

    /// 32 lowercase hex digits, formatted on the stack so that the only allocation is the shared string itself.
    pub(crate) fn next(&self) -> Arc<str> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        const PAIRS: [[u8; 2]; 256] = {
            let mut table = [[0; 2]; 256];
            let mut i = 0;
            while i < table.len() {
                table[i] = [HEX[i >> 4], HEX[i & 15]];
                i += 1;
            }
            table
        };
        // (thread number, per-thread count) is unique across the process; the keyed hash makes the ID unpredictable.
        // Every request used to bump one shared counter, a cache line all cores fought over.
        let n = LOCAL.with(|local| {
            let (mut thread, count) = local.get();
            if thread == 0 {
                thread = THREADS.fetch_add(1, Ordering::Relaxed);
            }
            local.set((thread, count.wrapping_add(1)));
            (thread << 40) | (count & ((1 << 40) - 1))
        });
        let a = self.state.hash_one(n);
        let b = self.state.hash_one(a ^ n.rotate_left(32));
        let mut buffer = [b'0'; 32];
        for (pair, byte) in buffer
            .chunks_exact_mut(2)
            .zip(a.to_be_bytes().into_iter().chain(b.to_be_bytes()))
        {
            pair.copy_from_slice(&PAIRS[usize::from(byte)]);
        }
        std::str::from_utf8(&buffer).map_or_else(|_| Arc::from("0".repeat(32)), Arc::from)
    }
}

/// Returns the client's request ID if it is valid.
pub(crate) fn from_headers(headers: &HeaderMap) -> Option<Arc<str>> {
    let value = headers.get(HEADER)?.to_str().ok()?;
    is_valid(value).then(|| Arc::from(value))
}

/// [`from_headers`] for the raw value of the header (used by the HTTP/1 connection loop, which is part of `server`).
#[cfg(feature = "server")]
pub(crate) fn from_value(value: &[u8]) -> Option<Arc<str>> {
    let value = std::str::from_utf8(value).ok()?;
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
