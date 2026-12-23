//! The authenticated caller, as a typed value.

use std::collections::BTreeSet;

use steelwake_core::{AppError, FromRequestParts, RequestHead, Result};

/// Who is calling: the outcome of a verified token. Handlers take it as an extractor argument
/// (`async fn me(principal: Principal)`); a request without a verified identity never reaches such a handler (`401`).
///
/// It carries no token. Roles and scopes come from the token's `roles` array and space-separated `scope` claim.
/// Ownership checks ("may this user read *this* record?") stay in the application: compare [`Principal::subject`]
/// with the record's owner.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Principal {
    /// The token's `sub` claim.
    pub subject: String,
    /// The token's `roles` claim.
    pub roles: BTreeSet<String>,
    /// The token's `scope` claim, split on spaces.
    pub scopes: BTreeSet<String>,
    /// The token's `jti` claim, if present.
    pub token_id: Option<String>,
    /// The verified issuer.
    pub issuer: String,
    /// The token's `iat` claim (seconds since the Unix epoch), if present.
    pub issued_at: Option<u64>,
    /// Expiry as seconds since the Unix epoch.
    pub expires_at: u64,
}

impl Principal {
    /// Builds a principal by hand (tests, service accounts).
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            roles: BTreeSet::new(),
            scopes: BTreeSet::new(),
            token_id: None,
            issuer: String::new(),
            issued_at: None,
            expires_at: u64::MAX,
        }
    }

    /// Whether the principal has `role`.
    pub fn has_role(&self, role: &str) -> bool {
        self.roles.contains(role)
    }

    /// Whether the principal has `scope`.
    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.contains(scope)
    }
}

/// Accepts the token claim vocabulary: visible ASCII without spaces, at most 128 bytes.
pub(crate) fn valid_label(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|b| b.is_ascii_graphic())
}

impl FromRequestParts for Principal {
    async fn from_request_parts(head: &mut RequestHead) -> Result<Self> {
        head.extensions()
            .get::<Principal>()
            .cloned()
            .ok_or_else(|| AppError::unauthorized(crate::CHALLENGE))
    }
}
