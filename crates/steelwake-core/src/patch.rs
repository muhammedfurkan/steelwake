//! A field of a `PATCH` body that can be left out, set to `null` or given a value.

use serde::{Deserialize, Deserializer};

/// A field of a `PATCH` body with three distinct states.
///
/// | JSON                 | State                        | Typical meaning       |
/// |----------------------|------------------------------|-----------------------|
/// | the key is missing   | [`Patch::Absent`]            | keep the stored value |
/// | `"field": null`      | [`Patch::Null`]              | clear the value       |
/// | `"field": "text"`    | [`Patch::Value`]`("text")`   | replace the value     |
///
/// `Option<T>` cannot express this: serde reads a missing key and an explicit `null` as the same
/// `None`. Declare the field with `#[serde(default)]` (the `Schema` derive refuses a `Patch` field
/// without it, because serde would then reject a missing key while the schema called it optional).
///
/// The schema marks the property as optional and nullable, so the generated `OpenAPI` document and
/// TypeScript client describe the field as `name?: T | null`.
///
/// `Patch` only deserializes. It is meant for request bodies; a response type should use `Option<T>`.
///
/// ```
/// use serde::Deserialize;
/// use steelwake_core::Patch;
///
/// #[derive(Deserialize)]
/// struct UserPatch {
///     #[serde(default)]
///     nickname: Patch<String>,
/// }
///
/// let stored = Some("ada".to_owned());
/// let keep: UserPatch = serde_json::from_str("{}").unwrap();
/// let clear: UserPatch = serde_json::from_str(r#"{"nickname":null}"#).unwrap();
/// let set: UserPatch = serde_json::from_str(r#"{"nickname":"lovelace"}"#).unwrap();
/// assert_eq!(keep.nickname.apply(stored.clone()), Some("ada".to_owned()));
/// assert_eq!(clear.nickname.apply(stored.clone()), None);
/// assert_eq!(set.nickname.apply(stored), Some("lovelace".to_owned()));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Patch<T> {
    /// The key was not in the body.
    #[default]
    Absent,
    /// The key was present with the value `null`.
    Null,
    /// The key was present with a value.
    Value(T),
}

impl<T> Patch<T> {
    /// Whether the key was missing from the body.
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// Applies the patch to a stored, nullable value: [`Patch::Absent`] keeps it, [`Patch::Null`]
    /// clears it and [`Patch::Value`] replaces it.
    #[must_use]
    pub fn apply(self, current: Option<T>) -> Option<T> {
        match self {
            Self::Absent => current,
            Self::Null => None,
            Self::Value(value) => Some(value),
        }
    }

    /// `None` when the key was missing, `Some(None)` for `null` and `Some(Some(value))` for a value.
    #[must_use]
    pub fn into_option(self) -> Option<Option<T>> {
        match self {
            Self::Absent => None,
            Self::Null => Some(None),
            Self::Value(value) => Some(Some(value)),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Patch<T> {
    /// Reached only when the key is present: `null` becomes [`Patch::Null`], anything else a value.
    /// A missing key never calls this; `#[serde(default)]` supplies [`Patch::Absent`].
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Patch;

    #[derive(Debug, serde::Deserialize)]
    struct Body {
        #[serde(default)]
        field: Patch<String>,
    }

    fn parse(json: &str) -> Patch<String> {
        serde_json::from_str::<Body>(json)
            .expect("valid body")
            .field
    }

    #[test]
    fn the_three_states_are_distinct() {
        assert_eq!(parse("{}"), Patch::Absent);
        assert_eq!(parse(r#"{"field":null}"#), Patch::Null);
        assert_eq!(parse(r#"{"field":"x"}"#), Patch::Value("x".to_owned()));
    }

    #[test]
    fn a_wrong_type_is_an_error_not_null() {
        assert!(serde_json::from_str::<Body>(r#"{"field":1}"#).is_err());
    }

    #[test]
    fn the_default_is_absent() {
        assert!(Patch::<u8>::default().is_absent());
    }

    #[test]
    fn apply_and_into_option() {
        let stored = Some(5_u8);
        assert_eq!(Patch::Absent.apply(stored), Some(5));
        assert_eq!(Patch::Null.apply(stored), None);
        assert_eq!(Patch::Value(7).apply(stored), Some(7));
        assert_eq!(Patch::<u8>::Absent.into_option(), None);
        assert_eq!(Patch::<u8>::Null.into_option(), Some(None));
        assert_eq!(Patch::Value(1_u8).into_option(), Some(Some(1)));
    }
}
