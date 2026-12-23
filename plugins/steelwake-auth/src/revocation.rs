//! Token revocation: refuse a token before it expires (logout, a stolen token, a disabled account).
//!
//! A JWT is valid on its own until `exp`, so revoking one needs state that is looked up on every authenticated request.
//! [`Revocations`] is that lookup. [`RevocationList`] keeps it in this process; an application with several instances
//! implements the trait over a store they share (a database or Redis).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures_util::future::BoxFuture;
use steelwake_core::{AppError, Flow, HookRequest, Result, codes};

use crate::jwt::{JwtVerifier, MAX_LEEWAY_SECS, MAX_LIFETIME_SECS, now_secs};
use crate::principal::Principal;
use crate::rbac::{TokenSource, verified_principal};
use crate::{CHALLENGE_INVALID_TOKEN, deny_undeclared};

/// Decides whether a verified token has been revoked. Called for every request that presents a valid token.
///
/// **Fail closed:** return an error (for example [`AppError::overloaded`]) when the store cannot answer; the request is
/// then refused with that error. Bound the lookup with a timeout.
pub trait Revocations: Send + Sync + 'static {
    /// `Ok(true)` refuses the token with `401`. [`Principal::token_id`], [`Principal::subject`] and
    /// [`Principal::issued_at`] identify what to look up.
    fn is_revoked<'a>(&'a self, principal: &'a Principal) -> BoxFuture<'a, Result<bool>>;
}

#[derive(Debug, Default)]
struct Entries {
    /// `jti` → when the entry can be forgotten.
    tokens: HashMap<String, u64>,
    /// Subject → tokens issued up to this time are revoked.
    subjects: HashMap<String, u64>,
}

/// Revocations kept in this process, bounded in size.
///
/// * **Other instances do not see them and a restart forgets them.** Implement [`Revocations`] over a shared store when
///   either matters.
/// * An entry is dropped once every token it could match has expired. The exception is a token without an `iat` claim, see
///   [`RevocationList::revoke_subject`].
/// * A full list refuses new revocations with `503` instead of forgetting old ones: handle that error, do not ignore it.
#[derive(Debug)]
pub struct RevocationList {
    max_entries: usize,
    entries: Mutex<Entries>,
}

impl RevocationList {
    /// An empty list for at most `max_entries` revocations.
    ///
    /// # Errors
    /// `SWK-E004` if `max_entries` is 0.
    pub fn new(max_entries: usize) -> Result<Self> {
        if max_entries == 0 {
            return Err(AppError::from_code(
                &codes::INVALID_CONFIG,
                "A revocation list needs room for at least one entry.",
            ));
        }
        Ok(Self {
            max_entries,
            entries: Mutex::default(),
        })
    }

    /// Revokes the token `principal` was verified from.
    ///
    /// # Errors
    /// `400` if the token has no `jti` (revoke the subject instead); `503` if the list is full.
    pub fn revoke(&self, principal: &Principal) -> Result<()> {
        let id = principal.token_id.as_deref().ok_or_else(|| {
            AppError::bad_request("The token has no ID, so it cannot be revoked on its own.")
        })?;
        self.revoke_token(id, principal.expires_at)
    }

    /// Revokes the token with this `jti`; `expires_at` is its `exp` (as in [`crate::IssuedToken::expires_at`]).
    ///
    /// # Errors
    /// `503` if the list is full.
    pub fn revoke_token(&self, token_id: &str, expires_at: u64) -> Result<()> {
        self.revoke_token_at(token_id, expires_at, now_secs())
    }

    /// Revokes every token issued to `subject` until now ("log out everywhere", a disabled account). A token without an `iat`
    /// claim counts as issued before now. Times have a resolution of one second, so a token issued in this same second is
    /// revoked too. If another service issues the tokens and its clock is ahead,
    /// a token it issued just before the revocation can carry a later `iat` and survive. This does not stop the subject from obtaining a new token.
    ///
    /// When the list needs room it forgets a subject 30 days (the longest token lifetime) plus clock skew after the revocation.
    /// A token without `iat` whose `exp` lies beyond that is refused as too long-lived until then, and accepted afterwards. Tokens
    /// from [`crate::JwtIssuer`] always carry `iat`; make sure that any other issuer sets it too.
    ///
    /// # Errors
    /// `503` if the list is full.
    pub fn revoke_subject(&self, subject: &str) -> Result<()> {
        self.revoke_subject_at(subject, now_secs())
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        // Every update is a single insert or a retain, so a poisoned lock still guards a consistent list.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes sure one more entry fits.
    fn make_room(&self, entries: &mut Entries, now: u64) -> Result<()> {
        if entries.tokens.len() + entries.subjects.len() < self.max_entries {
            return Ok(());
        }
        entries.tokens.retain(|_, forget_at| *forget_at > now);
        entries
            .subjects
            .retain(|_, cutoff| subject_entry_ends(*cutoff) > now);
        if entries.tokens.len() + entries.subjects.len() < self.max_entries {
            return Ok(());
        }
        tracing::error!(target: "steelwake_auth", max_entries = self.max_entries, "revocation list is full; revocation refused");
        Err(AppError::overloaded())
    }

    fn revoke_token_at(&self, token_id: &str, expires_at: u64, now: u64) -> Result<()> {
        // A verifier accepts an expired token for up to its leeway.
        let forget_at = expires_at.saturating_add(MAX_LEEWAY_SECS + 1);
        if forget_at <= now {
            return Ok(());
        }
        let mut entries = self.lock();
        if !entries.tokens.contains_key(token_id) {
            self.make_room(&mut entries, now)?;
        }
        let slot = entries.tokens.entry(token_id.to_owned()).or_default();
        *slot = forget_at.max(*slot);
        Ok(())
    }

    fn revoke_subject_at(&self, subject: &str, now: u64) -> Result<()> {
        let mut entries = self.lock();
        if !entries.subjects.contains_key(subject) {
            self.make_room(&mut entries, now)?;
        }
        let slot = entries.subjects.entry(subject.to_owned()).or_default();
        *slot = now.max(*slot);
        Ok(())
    }

    fn contains(&self, principal: &Principal) -> bool {
        let entries = self.lock();
        principal
            .token_id
            .as_ref()
            .is_some_and(|id| entries.tokens.contains_key(id))
            || entries
                .subjects
                .get(&principal.subject)
                .is_some_and(|cutoff| principal.issued_at.is_none_or(|iat| iat <= *cutoff))
    }
}

/// Access with an explicit clock for `fuzz/fuzz_targets/revocation.rs`. `cargo fuzz` sets `cfg(fuzzing)`; no other build has this.
#[cfg(fuzzing)]
#[doc(hidden)]
#[allow(missing_docs, clippy::missing_errors_doc)]
impl RevocationList {
    pub fn fuzz_revoke_token(&self, token_id: &str, expires_at: u64, now: u64) -> Result<()> {
        self.revoke_token_at(token_id, expires_at, now)
    }

    pub fn fuzz_revoke_subject(&self, subject: &str, now: u64) -> Result<()> {
        self.revoke_subject_at(subject, now)
    }

    pub fn fuzz_contains(&self, principal: &Principal) -> bool {
        self.contains(principal)
    }

    pub fn fuzz_len(&self) -> usize {
        let entries = self.lock();
        entries.tokens.len() + entries.subjects.len()
    }
}

/// When the last token issued at `cutoff` can no longer verify, whatever the verifier's settings.
fn subject_entry_ends(cutoff: u64) -> u64 {
    cutoff.saturating_add(MAX_LIFETIME_SECS + 2 * MAX_LEEWAY_SECS + 1)
}

impl Revocations for RevocationList {
    fn is_revoked<'a>(&'a self, principal: &'a Principal) -> BoxFuture<'a, Result<bool>> {
        let revoked = self.contains(principal);
        Box::pin(async move { Ok(revoked) })
    }
}

/// [`crate::authenticate`] plus a revocation check: a revoked token answers `401` like any other invalid one, also on
/// public routes, and an error from `revocations` refuses the request.
pub fn authenticate_with_revocations(
    verifier: Arc<JwtVerifier>,
    source: TokenSource,
    revocations: Arc<dyn Revocations>,
) -> impl Fn(HookRequest) -> BoxFuture<'static, Result<Flow>> + Send + Sync + 'static {
    move |mut request: HookRequest| {
        let verified = verified_principal(&verifier, &source, &request);
        let revocations = Arc::clone(&revocations);
        Box::pin(async move {
            if let Some(principal) = verified? {
                if revocations.is_revoked(&principal).await? {
                    tracing::debug!(target: "steelwake_auth", reason = "revoked", "token rejected");
                    return Err(AppError::unauthorized(CHALLENGE_INVALID_TOKEN));
                }
                request.extensions_mut().insert(principal);
            }
            request.proceed()
        })
    }
}

/// [`crate::install`] with a revocation check on every authenticated request.
///
/// ```
/// use std::sync::Arc;
/// use steelwake_auth::{Principal, RevocationList};
/// use steelwake_core::{Result, Service};
///
/// /// `POST /logout`, with the list registered as a provider (`app.provide_arc(list)`).
/// async fn logout(principal: Principal, Service(list): Service<RevocationList>) -> Result<&'static str> {
///     list.revoke(&principal)?;
///     Ok("bye")
/// }
/// ```
///
/// # Errors
/// If a [`JwtVerifier`] provider is already registered.
pub fn install_with_revocations(
    app: &mut steelwake_core::App,
    verifier: JwtVerifier,
    source: TokenSource,
    revocations: Arc<dyn Revocations>,
) -> Result<Arc<JwtVerifier>> {
    let verifier = Arc::new(verifier);
    app.provide_arc(Arc::clone(&verifier))?;
    app.on_request(authenticate_with_revocations(
        Arc::clone(&verifier),
        source,
        revocations,
    ));
    app.pre_parsing(deny_undeclared());
    Ok(verifier)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)] // test code: failing loudly is the point

    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn caller(subject: &str, token_id: Option<&str>, issued_at: Option<u64>) -> Principal {
        let mut p = Principal::new(subject);
        p.token_id = token_id.map(str::to_owned);
        p.issued_at = issued_at;
        p.expires_at = NOW + 60;
        p
    }

    #[test]
    fn a_token_is_revoked_by_id_only() {
        let list = RevocationList::new(10).unwrap();
        list.revoke_token_at("t1", NOW + 60, NOW).unwrap();
        assert!(list.contains(&caller("ada", Some("t1"), Some(NOW))));
        assert!(!list.contains(&caller("ada", Some("t2"), Some(NOW))));
        assert!(!list.contains(&caller("ada", None, None)));
        assert_eq!(
            list.revoke(&caller("ada", None, None))
                .unwrap_err()
                .status()
                .as_u16(),
            400
        );
    }

    #[test]
    fn a_subject_loses_every_token_issued_until_now() {
        let list = RevocationList::new(10).unwrap();
        list.revoke_subject_at("ada", NOW).unwrap();
        assert!(list.contains(&caller("ada", Some("old"), Some(NOW - 5))));
        assert!(list.contains(&caller("ada", None, Some(NOW))));
        assert!(list.contains(&caller("ada", None, None)), "no iat: refused");
        assert!(!list.contains(&caller("ada", None, Some(NOW + 1))));
        assert!(!list.contains(&caller("grace", None, Some(NOW - 5))));
        // An older revocation arriving late never reopens the window.
        list.revoke_subject_at("ada", NOW - 100).unwrap();
        assert!(list.contains(&caller("ada", None, Some(NOW - 5))));
    }

    #[test]
    fn a_full_list_refuses_instead_of_forgetting() {
        let list = RevocationList::new(2).unwrap();
        list.revoke_token_at("t1", NOW + 60, NOW).unwrap();
        list.revoke_subject_at("ada", NOW).unwrap();
        let error = list.revoke_token_at("t2", NOW + 60, NOW).unwrap_err();
        assert_eq!(error.status().as_u16(), 503);
        list.revoke_token_at("t1", NOW + 90, NOW).unwrap(); // already listed: no new entry
        assert!(list.contains(&caller("x", Some("t1"), Some(NOW))));
        // t1 (exp + leeway) is over, ada's entry is not.
        let later = NOW + 90 + MAX_LEEWAY_SECS + 1;
        list.revoke_token_at("t2", later + 60, later).unwrap();
        assert!(list.contains(&caller("ada", None, Some(NOW))));
        assert!(list.revoke_token_at("t3", later + 60, later).is_err());
        // An expired token needs no entry, even on a full list.
        list.revoke_token_at("t4", NOW, later).unwrap();
        // ada's entry ends after the longest possible token lifetime.
        let end = subject_entry_ends(NOW);
        list.revoke_token_at("t5", end + 60, end).unwrap();
        assert_eq!(list.lock().subjects.len(), 0);
        assert!(RevocationList::new(0).is_err());
    }
}
