//! Argon2id passwords: format, limits, rehash policy and backpressure.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::time::{Duration, Instant};

use steelwake_auth::{PasswordConfig, Passwords};

fn light() -> PasswordConfig {
    PasswordConfig {
        memory_kib: 8 * 1024,
        iterations: 1,
        ..PasswordConfig::default()
    }
}

#[tokio::test]
async fn hashes_are_phc_argon2id_with_unique_salts_and_verify_correctly() {
    let passwords = Passwords::new(PasswordConfig::default()).unwrap();
    let hash = passwords.hash("correct horse battery").await.unwrap();
    assert!(
        hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
        "{hash}"
    );
    assert!(!hash.contains("correct horse"));
    let again = passwords.hash("correct horse battery").await.unwrap();
    assert_ne!(hash, again, "a fresh random salt for every hash");
    assert!(
        passwords
            .verify("correct horse battery", &hash)
            .await
            .unwrap()
    );
    assert!(
        !passwords
            .verify("correct horse batterz", &hash)
            .await
            .unwrap()
    );
    assert!(!passwords.verify("", &hash).await.unwrap());
    assert!(
        !passwords
            .verify("Correct horse battery", &hash)
            .await
            .unwrap()
    );
    // Unicode and long-but-allowed passwords work byte-exactly.
    let unicode = "pässwörd-🔑-日本語";
    let hash = passwords.hash(unicode).await.unwrap();
    assert!(passwords.verify(unicode, &hash).await.unwrap());
    assert!(!passwords.verify("passwörd-🔑-日本語", &hash).await.unwrap());
    let longest = "x".repeat(256);
    let hash = passwords.hash(&longest).await.unwrap();
    assert!(passwords.verify(&longest, &hash).await.unwrap());
    // One byte different is a different password.
    assert!(
        !passwords
            .verify(&format!("{}y", &longest[..255]), &hash)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn input_size_is_bounded_before_any_work_is_done() {
    let passwords = Passwords::new(light()).unwrap();
    assert_eq!(
        passwords.hash("short").await.unwrap_err().status().as_u16(),
        422
    );
    assert_eq!(
        passwords
            .hash(&"x".repeat(257))
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        422
    );
    assert_eq!(
        passwords
            .hash(&"x".repeat(10_000_000))
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        422
    );
    let hash = passwords.hash("long enough password").await.unwrap();
    // An over-long password is still never accepted, even if its first `max_len` bytes are the real password.
    assert!(
        !passwords
            .verify(&"x".repeat(10_000_000), &hash)
            .await
            .unwrap()
    );
    let exact = "p".repeat(256);
    let hash = passwords.hash(&exact).await.unwrap();
    assert!(passwords.verify(&exact, &hash).await.unwrap());
    assert!(!passwords.verify(&format!("{exact}p"), &hash).await.unwrap());
}

#[tokio::test]
async fn an_over_long_password_costs_as_much_as_a_wrong_one_so_timing_does_not_leak() {
    let passwords = Passwords::new(light()).unwrap();
    let hash = passwords.hash("long enough password").await.unwrap();
    // Best of a few runs: scheduler noise only ever adds time.
    let mut wrong = Duration::MAX;
    let mut over_long = Duration::MAX;
    for _ in 0..5 {
        let started = Instant::now();
        assert!(!passwords.verify("another password", &hash).await.unwrap());
        wrong = wrong.min(started.elapsed());
        let started = Instant::now();
        assert!(!passwords.verify(&"x".repeat(300), &hash).await.unwrap());
        over_long = over_long.min(started.elapsed());
    }
    assert!(
        over_long * 2 > wrong,
        "an over-long password must burn comparable work: {over_long:?} vs {wrong:?}"
    );
}

#[tokio::test]
async fn stored_hashes_that_are_foreign_malformed_or_too_expensive_are_errors_not_passes() {
    let passwords = Passwords::new(light()).unwrap();
    let salt_and_hash = "$c29tZXNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g";
    for stored in [
        "".to_owned(),
        "plaintext-password".to_owned(),
        "$2b$12$abcdefghijklmnopqrstuuABCDEFGHIJKLMNOPQRSTUVWXYZ012345".to_owned(),
        format!("$argon2i$v=19$m=65536,t=2,p=1{salt_and_hash}"),
        format!("$argon2d$v=19$m=65536,t=2,p=1{salt_and_hash}"),
        format!("$argon2id$v=19$m=65536,t=2,p=1{}", &salt_and_hash[..8]),
        // Cost beyond the caps: a stored hash must not be able to demand 4 GiB or 1000 passes.
        format!("$argon2id$v=19$m=4194304,t=2,p=1{salt_and_hash}"),
        format!("$argon2id$v=19$m=65536,t=1000,p=1{salt_and_hash}"),
        format!("$argon2id$v=19$m=65536,t=2,p=200{salt_and_hash}"),
    ] {
        let result = passwords.verify("whatever password", &stored).await;
        assert!(result.is_err(), "{stored:?} -> {result:?}");
        assert_eq!(result.unwrap_err().status().as_u16(), 500);
    }
    assert!(passwords.needs_rehash("plaintext-password"));
    assert!(
        passwords.needs_rehash("$2b$12$abcdefghijklmnopqrstuuABCDEFGHIJKLMNOPQRSTUVWXYZ012345")
    );
}

#[tokio::test]
async fn needs_rehash_follows_the_current_settings() {
    let weak = Passwords::new(light()).unwrap();
    let strong = Passwords::new(PasswordConfig::default()).unwrap();
    let old = weak.hash("a long enough password").await.unwrap();
    let current = strong.hash("a long enough password").await.unwrap();
    assert!(
        strong.needs_rehash(&old),
        "made with less memory and fewer passes"
    );
    assert!(!strong.needs_rehash(&current));
    assert!(
        !weak.needs_rehash(&current),
        "stronger than required is fine"
    );
    // An old hash still verifies with the new settings (parameters are read from the hash).
    assert!(strong.verify("a long enough password", &old).await.unwrap());
}

#[tokio::test]
async fn a_full_hashing_queue_answers_503_instead_of_piling_up() {
    let passwords = Passwords::new(PasswordConfig {
        memory_kib: 64 * 1024,
        iterations: 3,
        max_concurrent: 1,
        queue_timeout_ms: 5,
        ..PasswordConfig::default()
    })
    .unwrap();
    let tasks: Vec<_> = (0..4)
        .map(|i| {
            let passwords = passwords.clone();
            tokio::spawn(async move { passwords.hash(&format!("password number {i}")).await })
        })
        .collect();
    let mut ok = 0;
    let mut shed = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(_) => ok += 1,
            Err(error) => {
                assert_eq!(error.status().as_u16(), 503, "{error:?}");
                shed += 1;
            }
        }
    }
    assert!(ok >= 1, "someone must have been served");
    assert!(
        shed >= 1,
        "with one slot and a 5 ms queue, concurrent callers are shed ({ok} ok, {shed} shed)"
    );
    // The service recovers once the burst is over.
    assert!(passwords.hash("after the burst").await.is_ok());
}

#[tokio::test]
async fn the_dummy_verification_does_real_work_and_never_passes() {
    let passwords = Passwords::new(PasswordConfig::default()).unwrap();
    let real = passwords.hash("some real password").await.unwrap();
    let started = Instant::now();
    assert!(!passwords.verify_dummy("some real password").await.unwrap());
    let dummy = started.elapsed();
    let started = Instant::now();
    assert!(passwords.verify("some real password", &real).await.unwrap());
    let real_time = started.elapsed();
    // Same order of magnitude (a loose bound: this documents the intent, it is not a timing-attack proof).
    assert!(
        dummy > real_time / 10 && dummy < real_time * 10,
        "dummy {dummy:?} vs real {real_time:?}"
    );
}

#[test]
fn configuration_is_validated_field_by_field() {
    type Tweak = Box<dyn Fn(&mut PasswordConfig)>;
    let cases: Vec<(&str, Tweak)> = vec![
        (
            "auth.password.memory_kib",
            Box::new(|c| c.memory_kib = 1024),
        ),
        (
            "auth.password.memory_kib",
            Box::new(|c| c.memory_kib = 2 * 1024 * 1024),
        ),
        ("auth.password.iterations", Box::new(|c| c.iterations = 0)),
        ("auth.password.iterations", Box::new(|c| c.iterations = 11)),
        (
            "auth.password.parallelism",
            Box::new(|c| c.parallelism = 17),
        ),
        (
            "auth.password.max_concurrent",
            Box::new(|c| c.max_concurrent = 0),
        ),
        (
            "auth.password.queue_timeout_ms",
            Box::new(|c| c.queue_timeout_ms = 0),
        ),
        ("auth.password.min_len", Box::new(|c| c.min_len = 4)),
        ("auth.password.max_len", Box::new(|c| c.max_len = 4000)),
        (
            "auth.password.max_len",
            Box::new(|c| {
                c.min_len = 20;
                c.max_len = 10;
            }),
        ),
    ];
    for (path, tweak) in cases {
        let mut config = PasswordConfig::default();
        tweak(&mut config);
        let error = config.validate().unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{path}");
        assert!(
            error.issues().iter().any(|i| i.path == path),
            "{path}: {:?}",
            error.issues()
        );
    }
    assert!(serde_json::from_str::<PasswordConfig>(r#"{"memory":1}"#).is_err());
    assert!(PasswordConfig::default().validate().is_ok());
}
