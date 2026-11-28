//! Strict percent-decoding for path parameters.
//!
//! Decoding happens exactly once, per parameter, after routing on the raw
//! path. Malformed escapes and bytes that could smuggle path structure past
//! routing or authorisation (`/`, `\`, NUL, control characters) are rejected. A wildcard capture is also rejected
//! if, once decoded, it contains a `.` or `..` path segment (`%2e%2e` included).

use std::fmt;

/// Why a path parameter could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DecodeError {
    /// `%` not followed by two hexadecimal digits.
    MalformedEscape,
    /// The decoded bytes are not valid UTF-8.
    InvalidUtf8,
    /// The decoded value contains `/`, `\`, NUL or a control character.
    ForbiddenByte,
    /// A wildcard capture contains a `.` or `..` path segment once decoded.
    DotSegment,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MalformedEscape => "malformed percent-escape",
            Self::InvalidUtf8 => "decoded value is not valid UTF-8",
            Self::ForbiddenByte => "decoded value contains a forbidden byte",
            Self::DotSegment => "decoded wildcard contains a `.` or `..` path segment",
        })
    }
}

impl std::error::Error for DecodeError {}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn forbidden(byte: u8) -> bool {
    byte == b'/' || byte == b'\\' || byte < 0x20 || byte == 0x7f
}

/// Whether a (decoded) wildcard capture has a `.` or `..` segment.
fn has_dot_segment(value: &str) -> bool {
    value
        .split('/')
        .any(|segment| segment == "." || segment == "..")
}

/// Decodes one path parameter value. `allow_raw_slash` is true for wildcard
/// captures, whose literal `/` separators are legitimate (an *encoded* slash is
/// still rejected) and which must not contain a `.` or `..` segment.
pub(crate) fn decode_param_into(
    raw: &str,
    allow_raw_slash: bool,
    dest: &mut String,
) -> Result<(), DecodeError> {
    let bytes = raw.as_bytes();
    if !bytes.contains(&b'%') {
        // Fast path: no escapes, so only raw-byte policy applies.
        // Input is &str, so it is already valid UTF-8.
        if bytes
            .iter()
            .any(|&b| forbidden(b) && !(allow_raw_slash && b == b'/'))
        {
            return Err(DecodeError::ForbiddenByte);
        }
        if allow_raw_slash && has_dot_segment(raw) {
            return Err(DecodeError::DotSegment);
        }
        raw.clone_into(dest);
        return Ok(());
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let hi = bytes
                .get(i + 1)
                .copied()
                .and_then(hex)
                .ok_or(DecodeError::MalformedEscape)?;
            let lo = bytes
                .get(i + 2)
                .copied()
                .and_then(hex)
                .ok_or(DecodeError::MalformedEscape)?;
            let decoded = (hi << 4) | lo;
            // Encoded separators are never allowed, even in wildcards.
            if forbidden(decoded) {
                return Err(DecodeError::ForbiddenByte);
            }
            out.push(decoded);
            i += 3;
        } else {
            if forbidden(b) && !(allow_raw_slash && b == b'/') {
                return Err(DecodeError::ForbiddenByte);
            }
            out.push(b);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).map_err(|_| DecodeError::InvalidUtf8)?;
    if allow_raw_slash && has_dot_segment(&decoded) {
        return Err(DecodeError::DotSegment);
    }
    *dest = decoded;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_param(raw: &str, allow_raw_slash: bool) -> Result<String, DecodeError> {
        let mut result = String::new();
        decode_param_into(raw, allow_raw_slash, &mut result)?;
        Ok(result)
    }

    #[test]
    fn decodes_plain_and_escaped() {
        assert_eq!(decode_param("abc", false).unwrap(), "abc");
        assert_eq!(decode_param("a%20b", false).unwrap(), "a b");
        assert_eq!(decode_param("caf%C3%A9", false).unwrap(), "café");
        assert_eq!(decode_param("café", false).unwrap(), "café");
    }

    #[test]
    fn decodes_exactly_once() {
        // %2525 is the literal text "%25", not "%".
        assert_eq!(decode_param("%2525", false).unwrap(), "%25");
    }

    #[test]
    fn rejects_malformed_escapes() {
        for bad in ["%", "%2", "%zz", "a%2", "%g0", "%0"] {
            assert_eq!(
                decode_param(bad, false),
                Err(DecodeError::MalformedEscape),
                "{bad}"
            );
        }
    }

    #[test]
    fn rejects_encoded_separators_and_nul() {
        for bad in ["%2f", "%2F", "%5c", "%5C", "%00", "%0a", "a%2Fb", "%7f"] {
            assert_eq!(
                decode_param(bad, false),
                Err(DecodeError::ForbiddenByte),
                "{bad}"
            );
            assert_eq!(
                decode_param(bad, true),
                Err(DecodeError::ForbiddenByte),
                "{bad}"
            );
        }
    }

    #[test]
    fn rejects_invalid_utf8() {
        assert_eq!(decode_param("%ff", false), Err(DecodeError::InvalidUtf8));
        assert_eq!(decode_param("%C3", false), Err(DecodeError::InvalidUtf8));
    }

    #[test]
    fn raw_slash_only_allowed_for_wildcards() {
        assert_eq!(decode_param("a/b", true).unwrap(), "a/b");
        assert_eq!(decode_param("a/b", false), Err(DecodeError::ForbiddenByte));
        assert_eq!(decode_param("a\\b", true), Err(DecodeError::ForbiddenByte));
    }

    #[test]
    fn wildcards_reject_dot_segments_raw_or_encoded() {
        for bad in [
            ".",
            "..",
            "./a",
            "../a",
            "a/.",
            "a/..",
            "a/./b",
            "a/../b",
            "%2e",
            "%2E%2e",
            "%2e%2e/%2e%2e/etc/passwd",
            ".%2e",
            "a/%2e%2E/b",
            "a/.%2E",
        ] {
            assert_eq!(
                decode_param(bad, true),
                Err(DecodeError::DotSegment),
                "{bad}"
            );
        }
    }

    #[test]
    fn wildcards_keep_names_that_merely_contain_dots() {
        for fine in [
            "a.b",
            ".hidden",
            "...",
            "a/...",
            "a/b.",
            "a/.b/c",
            "..a",
            "a..",
            "%2e%2ea",
            "a/%2e%2e%2e",
        ] {
            assert!(decode_param(fine, true).is_ok(), "{fine}");
        }
    }

    #[test]
    fn single_segment_parameters_are_not_wildcards() {
        // The dot-segment rule is the wildcard's: a single segment has no separators to climb with.
        assert_eq!(decode_param("..", false).unwrap(), "..");
        assert_eq!(decode_param("%2e", false).unwrap(), ".");
    }

    mod properties {
        use super::*;
        use proptest::prelude::*;

        fn is_unreserved(b: u8) -> bool {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
        }

        /// Percent-encodes every byte that is not unreserved.
        fn encode(input: &str) -> String {
            let mut out = String::new();
            for &b in input.as_bytes() {
                if is_unreserved(b) {
                    out.push(b as char);
                } else {
                    out.push_str(&format!("%{b:02X}"));
                }
            }
            out
        }

        proptest! {
            #[test]
            fn never_panics_on_arbitrary_input(input in ".{0,64}", wildcard in any::<bool>()) {
                let _ = decode_param(&input, wildcard);
            }

            #[test]
            fn accepted_values_never_contain_separators_or_controls(input in "[%0-9a-fA-F/\\\\a-z.]{0,32}") {
                if let Ok(value) = decode_param(&input, false) {
                    prop_assert!(!value.contains('/') && !value.contains('\\'));
                    prop_assert!(value.bytes().all(|b| b >= 0x20 && b != 0x7f));
                }
            }

            #[test]
            fn an_accepted_wildcard_never_has_a_dot_segment(input in "[%0-9a-fA-F/a-z.]{0,32}") {
                if let Ok(value) = decode_param(&input, true) {
                    prop_assert!(value.split('/').all(|segment| segment != "." && segment != ".."));
                }
            }

            #[test]
            fn unreserved_text_is_identity(input in "[A-Za-z0-9._~-]{0,32}") {
                prop_assert_eq!(decode_param(&input, false).unwrap(), input);
            }

            #[test]
            fn encode_then_decode_roundtrips_when_no_forbidden_bytes(input in "[^/\\\\\\x00-\\x1f\\x7f]{0,24}") {
                prop_assert_eq!(decode_param(&encode(&input), false).unwrap(), input);
            }

            #[test]
            fn decoding_is_not_applied_twice(input in "[A-Za-z0-9._~-]{1,16}") {
                // "%25" + text decodes to "%" + text exactly once, never to a further-decoded value.
                let once = decode_param(&format!("%25{input}"), false).unwrap();
                prop_assert_eq!(once, format!("%{input}"));
            }
        }
    }
}
