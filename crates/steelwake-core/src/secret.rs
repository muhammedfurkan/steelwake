//! A wrapper that keeps sensitive values out of logs, diagnostics and serialised output.

use std::fmt;

use http::HeaderMap;
use http::header::HeaderName;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The text shown instead of a secret.
pub const REDACTED: &str = "[REDACTED]";

/// A sensitive value. `Debug`, `Display` and `Serialize` print `[REDACTED]`; the value is only
/// reachable through [`Secret::expose`], so every use is greppable.
///
/// It deserialises transparently, so `Secret<String>` reads from a config file or environment
/// variable like a plain `String`. It deliberately has no `PartialEq` or `Hash`, so a secret cannot
/// be compared or used as a map key by accident (comparison is not constant-time).
#[derive(Default)]
pub struct Secret<T>(T);

impl<T> Secret<T> {
    /// Wraps a value.
    pub fn new(value: T) -> Self {
        Self(value)
    }

    /// The wrapped value. Do not log it.
    pub fn expose(&self) -> &T {
        &self.0
    }

    /// Unwraps the value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Secret({REDACTED})")
    }
}

impl<T> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl<T> Serialize for Secret<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(REDACTED)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Secret<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self)
    }
}

impl<T: Clone> Clone for Secret<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// Headers whose values are credentials, in `Debug` output.
fn is_credential_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
    )
}

/// `Debug` for a header map that shows names but not the values of credential headers (`Authorization`,
/// `Proxy-Authorization`, `Cookie`, `Set-Cookie`, and any value marked sensitive). Applied when formatting only:
/// nothing is marked or copied while a request is read.
pub(crate) struct RedactedHeaders<'a>(pub(crate) &'a HeaderMap);

impl fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for (name, value) in self.0 {
            if is_credential_header(name) || value.is_sensitive() {
                map.entry(name, &format_args!("<redacted>"));
            } else {
                map.entry(name, value);
            }
        }
        map.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn credential_headers_print_as_redacted_and_others_as_they_are() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", HeaderValue::from_static("Bearer tok-123"));
        headers.insert("proxy-authorization", HeaderValue::from_static("Basic abc"));
        headers.append("cookie", HeaderValue::from_static("sid=s3cret"));
        headers.append("cookie", HeaderValue::from_static("other=v4lue"));
        headers.insert("set-cookie", HeaderValue::from_static("sid=n3w; HttpOnly"));
        headers.insert("x-custom", HeaderValue::from_static("visible"));
        let mut flagged = HeaderValue::from_static("flagged-value");
        flagged.set_sensitive(true);
        headers.insert("x-flagged", flagged);
        let shown = format!("{:?}", RedactedHeaders(&headers));
        for secret in [
            "tok-123",
            "Basic abc",
            "s3cret",
            "v4lue",
            "n3w",
            "flagged-value",
        ] {
            assert!(!shown.contains(secret), "{secret} leaked: {shown}");
        }
        assert!(
            shown.contains("visible") && shown.contains("authorization"),
            "{shown}"
        );
        assert_eq!(shown.matches("<redacted>").count(), 6, "{shown}");
    }
}
