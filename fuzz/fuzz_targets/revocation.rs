//! Revocations, time passing and token checks in any order against `RevocationList`, compared with a list that never forgets.
//! Properties:
//! * a revoked token that some verifier configuration still accepts is refused, whatever was forgotten in between. Left out
//!   (found by this target, documented at `RevocationList::revoke_subject`): a token without `iat` that expires too late to be
//!   accepted at the time its subject is revoked, and becomes acceptable after the entry is forgotten;
//! * nothing is refused that was not revoked;
//! * the list stays within `max_entries`, and says it is full (`503`) only when that many entries are still needed.
#![no_main]

use std::collections::HashMap;

use libfuzzer_sys::arbitrary::{Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use steelwake_auth::{Principal, RevocationList};

const NAMES: [&str; 6] = ["", "a", "b", "ab", "A", "a "];
const MAX_STEPS: usize = 2_000;
/// The loosest settings `JwtConfig::validate` allows.
const LEEWAY: u64 = 120;
const LIFETIME: u64 = 30 * 86_400;

fn name(u: &mut Unstructured<'_>) -> Result<String> {
    let pick = u.arbitrary::<u8>()?;
    Ok(match NAMES.get(usize::from(pick)) {
        Some(known) => (*known).to_owned(),
        None => format!("n{pick}"),
    })
}

fn span(u: &mut Unstructured<'_>) -> Result<u64> {
    Ok(match u.arbitrary::<u8>()? % 8 {
        0 => 0,
        1 => 1,
        2 => u.int_in_range(LEEWAY - 2..=LEEWAY + 2)?,
        3 => u.int_in_range(2 * LEEWAY - 2..=2 * LEEWAY + 2)?,
        4 => u.int_in_range(LIFETIME - 2..=LIFETIME + 2)?,
        5 => LIFETIME + u.int_in_range(LEEWAY - 2..=2 * LEEWAY + 2)?,
        6 => u64::from(u.arbitrary::<u16>()?),
        _ => u64::from(u.arbitrary::<u32>()?),
    })
}

/// A time before or after `now`.
fn moment(u: &mut Unstructured<'_>, now: u64) -> Result<u64> {
    let span = span(u)?;
    Ok(if u.arbitrary()? { now.saturating_add(span) } else { now.saturating_sub(span) })
}

/// Whether a verifier with the loosest settings accepts these times (`JwtVerifier::verify`).
fn verifies(issued_at: Option<u64>, expires_at: u64, now: u64) -> bool {
    let issued = issued_at.unwrap_or(now);
    expires_at.saturating_add(LEEWAY) >= now
        && issued <= now + LEEWAY
        && expires_at.saturating_sub(issued) <= LIFETIME + LEEWAY
}

fn run(u: &mut Unstructured<'_>) -> Result<()> {
    let max_entries = u.int_in_range(1..=6)?;
    let list = RevocationList::new(max_entries).expect("not empty");
    let mut now: u64 = 1_800_000_000;
    // Everything that was ever revoked: token -> latest expiry, subject -> latest revocation.
    let mut tokens: HashMap<String, u64> = HashMap::new();
    let mut subjects: HashMap<String, u64> = HashMap::new();

    for _ in 0..MAX_STEPS {
        if u.is_empty() {
            break;
        }
        let needed = |tokens: &HashMap<String, u64>, subjects: &HashMap<String, u64>| {
            tokens.values().filter(|exp| exp.saturating_add(LEEWAY) >= now).count()
                + subjects.values().filter(|cutoff| **cutoff + LIFETIME + 2 * LEEWAY >= now).count()
        };
        match u.arbitrary::<u8>()? % 5 {
            0 => now += span(u)?,
            1 => {
                let (id, expires_at) = (name(u)?, moment(u, now)?);
                match list.fuzz_revoke_token(&id, expires_at, now) {
                    Ok(()) => {
                        let latest = tokens.entry(id).or_default();
                        *latest = expires_at.max(*latest);
                    }
                    Err(error) => {
                        assert_eq!(error.status().as_u16(), 503);
                        assert_eq!(needed(&tokens, &subjects), max_entries, "refused with room left");
                    }
                }
            }
            2 => {
                let subject = name(u)?;
                match list.fuzz_revoke_subject(&subject, now) {
                    Ok(()) => {
                        subjects.insert(subject, now);
                    }
                    Err(error) => {
                        assert_eq!(error.status().as_u16(), 503);
                        assert_eq!(needed(&tokens, &subjects), max_entries, "refused with room left");
                    }
                }
            }
            _ => {
                let mut token = Principal::new(name(u)?);
                token.token_id = if u.arbitrary()? { Some(name(u)?) } else { None };
                token.issued_at = if u.arbitrary()? { Some(moment(u, now)?) } else { None };
                token.expires_at = moment(u, now)?;
                let by_id = token.token_id.as_ref().and_then(|id| tokens.get(id));
                let by_subject = subjects
                    .get(&token.subject)
                    .is_some_and(|cutoff| token.issued_at.is_none_or(|iat| iat <= *cutoff));
                let too_long_lived_then = token.issued_at.is_none()
                    && subjects
                        .get(&token.subject)
                        .is_some_and(|cutoff| token.expires_at > cutoff + LIFETIME + LEEWAY);
                let refused = list.fuzz_contains(&token);
                if verifies(token.issued_at, token.expires_at, now)
                    && (by_id.is_some_and(|exp| token.expires_at <= *exp) || (by_subject && !too_long_lived_then))
                {
                    assert!(refused, "a revoked token is accepted at {now}: {token:?}, subjects {subjects:?}");
                }
                if refused {
                    assert!(by_id.is_some() || by_subject, "refused but never revoked: {token:?}");
                }
            }
        }
        assert!(list.fuzz_len() <= max_entries, "the list outgrew max_entries");
    }
    Ok(())
}

fuzz_target!(|data: &[u8]| {
    let _ = run(&mut Unstructured::new(data)); // `Err` only means that the input ended
});
