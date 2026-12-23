//! A sequence of requests with a chosen clock against `RateLimiter`, compared with a plain token bucket per key (the limiter
//! itself stores one timestamp per key). Properties:
//! * while every key fits in the table, each answer and each waiting time equals the model's;
//! * the table never grows past `max_keys` plus the shared bucket;
//! * with more keys than fit, one instant never lets more through than all buckets hold, and one key never gets more than
//!   its own bucket plus the shared one.
#![no_main]

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use libfuzzer_sys::arbitrary::{Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use steelwake_auth::{RateLimitConfig, RateLimiter};

/// Near-collisions on purpose: the same text as another kind of key, and pairs that concatenate to the same text.
const NAMES: [&str; 8] = ["", "a", "b", "ab", "ba", "127.0.0.1", "::1", "\0"];
const MAX_STEPS: usize = 2_000;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Key {
    Custom(String),
    Subject(String, String),
    Client(IpAddr),
}

struct Bucket {
    /// Nanoseconds of credit; one request costs `interval`.
    credit: u128,
    at: u64,
    accepted: u128,
}

fn name(u: &mut Unstructured<'_>) -> Result<String> {
    let pick = u.arbitrary::<u8>()?;
    Ok(match NAMES.get(usize::from(pick)) {
        Some(known) => (*known).to_owned(),
        None => format!("k{pick}"),
    })
}

fn key(u: &mut Unstructured<'_>) -> Result<Key> {
    Ok(match u.arbitrary::<u8>()? % 4 {
        0 => Key::Custom(name(u)?),
        1 => Key::Subject(name(u)?, name(u)?),
        2 => Key::Client(IpAddr::V4(Ipv4Addr::from(u32::from(u.arbitrary::<u8>()?)))),
        _ => Key::Client(IpAddr::V6(Ipv6Addr::from(u128::from(u.arbitrary::<u8>()?)))),
    })
}

fn run(u: &mut Unstructured<'_>) -> Result<()> {
    let [small_burst, short_window, small_table] = u.arbitrary::<[bool; 3]>()?;
    let max_requests = u.int_in_range(1..=if small_burst { 8 } else { 1_000_000 })?;
    let window_ms = u.int_in_range(1..=if short_window { 100 } else { 86_400_000 })?;
    let mut config = RateLimitConfig::new(max_requests, window_ms);
    config.max_keys = u.int_in_range(1..=if small_table { 4 } else { 1_000 })?;
    let limiter = RateLimiter::new(&config).expect("the settings are in range");

    let max = u128::from(max_requests);
    let window = window_ms * 1_000_000;
    let interval = window.div_ceil(u64::from(max_requests));
    let step = u128::from(interval);
    let start = u.arbitrary::<u64>()? >> 1;
    let mut now = start;
    let mut accepted_now: u128 = 0;
    let mut buckets: HashMap<Key, Bucket> = HashMap::new();

    for _ in 0..MAX_STEPS {
        if u.is_empty() {
            break;
        }
        let pause = match u.arbitrary::<u8>()? % 9 {
            0..=2 => 0,
            3 => 1,
            4 => interval - 1,
            5 => interval,
            6 => u64::from(u.arbitrary::<u32>()?),
            7 => window,
            _ => window.saturating_mul(u64::from(u.arbitrary::<u8>()?)),
        };
        if pause > 0 {
            accepted_now = 0;
            now = now.saturating_add(pause);
            if now > u64::MAX - (u64::MAX >> 3) {
                break; // centuries of uptime: the timestamps saturate there
            }
        }
        let key = key(u)?;
        let answer = match &key {
            Key::Custom(text) => limiter.fuzz_custom(text, now),
            Key::Subject(issuer, subject) => limiter.fuzz_subject(issuer, subject, now),
            Key::Client(ip) => limiter.fuzz_client(*ip, now),
        };
        assert!(limiter.fuzz_tracked() <= config.max_keys + 1, "the table outgrew max_keys");

        let bucket = buckets.entry(key.clone()).or_insert(Bucket { credit: step * max, at: now, accepted: 0 });
        bucket.credit = (bucket.credit + u128::from(now - bucket.at)).min(step * max);
        bucket.at = now;
        let expected = if bucket.credit >= step {
            bucket.credit -= step;
            Ok(())
        } else {
            Err(u64::try_from(step - bucket.credit).expect("at most one interval"))
        };
        if answer.is_ok() {
            bucket.accepted += 1;
            accepted_now += 1;
        }
        let accepted = bucket.accepted;
        if buckets.len() <= config.max_keys {
            assert_eq!(answer, expected, "{key:?} at {now}, {config:?}");
        } else {
            let tables = u128::try_from(config.max_keys).expect("fits") + 1;
            assert!(accepted_now <= tables * max, "one instant let {accepted_now} requests through, {config:?}");
            let regained = u128::from(now - start) / step;
            assert!(accepted <= 2 * (max + regained), "{key:?} got {accepted} requests, {config:?}");
        }
    }
    Ok(())
}

fuzz_target!(|data: &[u8]| {
    let _ = run(&mut Unstructured::new(data)); // `Err` only means that the input ended
});
