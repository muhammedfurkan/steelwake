//! A wrapper that keeps sensitive values out of logs, diagnostics and serialised output.

use std::fmt;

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
