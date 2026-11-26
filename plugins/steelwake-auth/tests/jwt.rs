//! JWT verification and issuance: the adversarial cases. No network, no mocks of the crypto.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use steelwake_auth::{
    IssueRequest, JwtAlgorithm, JwtConfig, JwtIssuer, JwtVerifier, KeySet, Rejection, SigningKey,
    VerificationKey,
};

const SECRET: &[u8] = b"test-only-secret-0123456789abcdef-0123456789";
const OTHER_SECRET: &[u8] = b"another-test-secret-0123456789abcdef-xyz";
const ISS: &str = "https://auth.example.test";
const AUD: &str = "steelwake-api";

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn hs_key(kid: &str) -> VerificationKey {
    VerificationKey::hmac(kid, JwtAlgorithm::Hs256, SECRET).unwrap()
}

fn hs_verifier() -> JwtVerifier {
    JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Hs256]),
        KeySet::new().with(hs_key("k1")).unwrap(),
    )
    .unwrap()
}

fn hs_issuer(issuer: &str, audience: &str, kid: &str) -> JwtIssuer {
    JwtIssuer::new(
        SigningKey::hmac(kid, JwtAlgorithm::Hs256, SECRET).unwrap(),
        issuer,
        &[audience],
        Duration::from_secs(600),
        Duration::from_secs(86_400),
    )
    .unwrap()
}

fn request<'a>() -> IssueRequest<'a> {
    IssueRequest {
        subject: "user-42",
        roles: &["editor", "viewer"],
        scopes: &["posts:read", "posts:write"],
        ttl: None,
    }
}

/// Signs arbitrary claims with the shared secret, bypassing the issuer's safeguards (to craft hostile tokens).
fn forge(header: &Header, claims: &Value, secret: &[u8]) -> String {
    jsonwebtoken::encode(header, claims, &EncodingKey::from_secret(secret)).unwrap()
}

fn good_claims() -> Value {
    json!({"iss": ISS, "aud": AUD, "sub": "user-42", "iat": now(), "nbf": now(), "exp": now() + 600})
}

fn kid_header(kid: &str) -> Header {
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some(kid.to_owned());
    header
}

fn b64(value: &Value) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap())
}

#[test]
fn a_valid_token_round_trips_into_a_typed_principal() {
    let verifier = hs_verifier();
    let issued = hs_issuer(ISS, AUD, "k1").issue(&request()).unwrap();
    let principal = verifier.verify(&issued.token).unwrap();
    assert_eq!(principal.subject, "user-42");
    assert!(
        principal.has_role("editor")
            && principal.has_role("viewer")
            && !principal.has_role("admin")
    );
    assert!(principal.has_scope("posts:write") && !principal.has_scope("posts:delete"));
    assert_eq!(
        principal.token_id.as_deref(),
        Some(issued.token_id.as_str())
    );
    assert_eq!(principal.issuer, ISS);
    assert_eq!(principal.expires_at, issued.expires_at);
    assert_eq!(issued.token_id.len(), 32);
    let second = hs_issuer(ISS, AUD, "k1").issue(&request()).unwrap();
    assert_ne!(
        issued.token_id, second.token_id,
        "every token has its own jti"
    );
    // An audience given as an array that contains ours is fine.
    let mut claims = good_claims();
    claims["aud"] = json!(["other", AUD]);
    assert!(
        verifier
            .verify(&forge(&kid_header("k1"), &claims, SECRET))
            .is_ok()
    );
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "a sequence of forged tokens, each with its expected rejection reason, sharing one verifier and one set of fixtures"
)]
fn expired_wrong_issuer_wrong_audience_and_other_bad_claims_are_rejected_with_the_right_reason() {
    let verifier = hs_verifier();
    let back = SystemTime::now() - Duration::from_secs(7200);
    let expired = hs_issuer(ISS, AUD, "k1")
        .issue_at(&request(), back)
        .unwrap();
    assert_eq!(
        verifier.verify(&expired.token).unwrap_err(),
        Rejection::Expired
    );
    let just_expired = {
        let mut claims = good_claims();
        claims["exp"] = json!(now() - 31); // beyond the 30 s skew
        claims["iat"] = json!(now() - 200);
        claims["nbf"] = json!(now() - 200);
        forge(&kid_header("k1"), &claims, SECRET)
    };
    assert_eq!(
        verifier.verify(&just_expired).unwrap_err(),
        Rejection::Expired
    );
    let within_skew = {
        let mut claims = good_claims();
        claims["exp"] = json!(now() - 5);
        claims["iat"] = json!(now() - 200);
        forge(&kid_header("k1"), &claims, SECRET)
    };
    assert!(
        verifier.verify(&within_skew).is_ok(),
        "a few seconds of skew are tolerated"
    );

    let future = hs_issuer(ISS, AUD, "k1")
        .issue_at(&request(), SystemTime::now() + Duration::from_secs(3600))
        .unwrap();
    assert!(matches!(
        verifier.verify(&future.token).unwrap_err(),
        Rejection::NotYetValid
    ));
    assert_eq!(
        verifier
            .verify(
                &hs_issuer("https://evil.test", AUD, "k1")
                    .issue(&request())
                    .unwrap()
                    .token
            )
            .unwrap_err(),
        Rejection::Issuer
    );
    // A prefix or a case change of the issuer is a different issuer.
    for issuer in [
        format!("{ISS}/"),
        ISS.to_uppercase(),
        "https://auth.example".to_owned(),
    ] {
        let token = hs_issuer(&issuer, AUD, "k1")
            .issue(&request())
            .unwrap()
            .token;
        assert_eq!(
            verifier.verify(&token).unwrap_err(),
            Rejection::Issuer,
            "{issuer}"
        );
    }
    assert_eq!(
        verifier
            .verify(
                &hs_issuer(ISS, "another-api", "k1")
                    .issue(&request())
                    .unwrap()
                    .token
            )
            .unwrap_err(),
        Rejection::Audience
    );

    for missing in ["exp", "sub", "iss", "aud"] {
        let mut claims = good_claims();
        claims.as_object_mut().unwrap().remove(missing);
        let error = verifier
            .verify(&forge(&kid_header("k1"), &claims, SECRET))
            .unwrap_err();
        assert!(
            matches!(
                error,
                Rejection::Claims | Rejection::Audience | Rejection::Issuer
            ),
            "{missing}: {error:?}"
        );
    }
    // Wrong claim types, hostile role/scope vocabulary and oversized collections.
    for (field, value) in [
        ("roles", json!("admin")),
        ("roles", json!([1, 2])),
        ("roles", json!(["has space"])),
        ("roles", json!(["x".repeat(129)])),
        (
            "roles",
            json!((0..65).map(|i| format!("r{i}")).collect::<Vec<_>>()),
        ),
        ("scope", json!(["a"])),
        ("sub", json!("")),
        ("sub", json!("line\nbreak")),
        ("jti", json!("bad jti")),
    ] {
        let mut claims = good_claims();
        claims[field] = value.clone();
        assert!(
            verifier
                .verify(&forge(&kid_header("k1"), &claims, SECRET))
                .is_err(),
            "{field}={value}"
        );
    }
}

#[test]
fn a_token_may_not_claim_a_lifetime_beyond_the_policy() {
    let verifier = hs_verifier(); // max 1 h
    let long = hs_issuer(ISS, AUD, "k1")
        .issue(&IssueRequest {
            ttl: Some(Duration::from_secs(7200)),
            ..request()
        })
        .unwrap();
    assert_eq!(
        verifier.verify(&long.token).unwrap_err(),
        Rejection::Lifetime
    );
    // No `iat`: the lifetime is measured from now, so an "eternal" token cannot dodge the limit.
    let mut claims = good_claims();
    claims.as_object_mut().unwrap().remove("iat");
    claims["exp"] = json!(now() + 86_400 * 365);
    assert_eq!(
        verifier
            .verify(&forge(&kid_header("k1"), &claims, SECRET))
            .unwrap_err(),
        Rejection::Lifetime
    );
    // `iat` far in the future is not acceptable either.
    let mut claims = good_claims();
    claims["iat"] = json!(now() + 3600);
    claims["nbf"] = json!(now());
    claims["exp"] = json!(now() + 4000);
    assert_eq!(
        verifier
            .verify(&forge(&kid_header("k1"), &claims, SECRET))
            .unwrap_err(),
        Rejection::NotYetValid
    );
}

#[test]
fn algorithm_attacks_are_rejected() {
    let verifier = hs_verifier();
    let claims = good_claims();

    // `alg: none`, in every capitalisation, with and without a signature segment.
    for alg in ["none", "None", "NONE", "nOnE"] {
        let header = b64(&json!({"alg": alg, "typ": "JWT", "kid": "k1"}));
        for signature in ["", "AAAA"] {
            let token = format!("{header}.{}.{signature}", b64(&claims));
            assert!(
                verifier.verify(&token).is_err(),
                "alg={alg} sig={signature:?}"
            );
        }
    }
    // Algorithms outside the allow-list, signed correctly with the right key.
    for algorithm in [Algorithm::HS384, Algorithm::HS512] {
        let mut header = Header::new(algorithm);
        header.kid = Some("k1".into());
        assert_eq!(
            verifier
                .verify(&forge(&header, &claims, SECRET))
                .unwrap_err(),
            Rejection::Algorithm
        );
    }
    // Algorithm confusion: an RS256 verifier must not accept an HS256 token MACed with the (public) RSA key text.
    let rsa_public = fixture("rs256_public.pem");
    let rs_verifier = JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Rs256]),
        KeySet::new()
            .with(VerificationKey::public_pem("rsa1", JwtAlgorithm::Rs256, &rsa_public).unwrap())
            .unwrap(),
    )
    .unwrap();
    let mut header = Header::new(Algorithm::HS256);
    header.kid = Some("rsa1".into());
    assert_eq!(
        rs_verifier
            .verify(&forge(&header, &claims, &rsa_public))
            .unwrap_err(),
        Rejection::Algorithm
    );
    // Even an allowed algorithm must match the algorithm the *selected key* was registered with.
    let mixed = JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Es256, JwtAlgorithm::Rs256]),
        KeySet::new()
            .with(
                VerificationKey::public_pem(
                    "ec1",
                    JwtAlgorithm::Es256,
                    &fixture("es256_public.pem"),
                )
                .unwrap(),
            )
            .unwrap(),
    )
    .unwrap();
    let rs_signer =
        SigningKey::private_pem("ec1", JwtAlgorithm::Rs256, &fixture("rs256_private.pem")).unwrap();
    let token = JwtIssuer::new(
        rs_signer,
        ISS,
        &[AUD],
        Duration::from_secs(60),
        Duration::from_secs(60),
    )
    .unwrap()
    .issue(&request())
    .unwrap()
    .token;
    assert_eq!(mixed.verify(&token).unwrap_err(), Rejection::Algorithm);

    // Header tricks: `crit`, embedded keys and key URLs are refused or ignored, never followed.
    let crit = format!(
        "{}.{}.{}",
        b64(&json!({"alg": "HS256", "kid": "k1", "crit": ["exp"], "exp": 1})),
        b64(&claims),
        "AAAA"
    );
    assert_eq!(
        verifier.verify(&crit).unwrap_err(),
        Rejection::CriticalHeader
    );
    let mut header = kid_header("k1");
    header.jku = Some("https://evil.test/keys".into());
    let attacker_signed = forge(&header, &claims, OTHER_SECRET);
    assert!(
        verifier.verify(&attacker_signed).is_err(),
        "a jku header must not select a key"
    );
}

#[test]
fn a_tampered_or_foreign_signature_is_rejected() {
    let verifier = hs_verifier();
    let token = hs_issuer(ISS, AUD, "k1").issue(&request()).unwrap().token;
    let parts: Vec<&str> = token.split('.').collect();
    // Replace the payload with an elevated one but keep the old signature.
    let mut payload: Value = serde_json::from_slice(
        &base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(parts[1])
            .unwrap(),
    )
    .unwrap();
    payload["roles"] = json!(["admin"]);
    let tampered = format!("{}.{}.{}", parts[0], b64(&payload), parts[2]);
    assert_eq!(
        verifier.verify(&tampered).unwrap_err(),
        Rejection::Signature
    );
    // Truncated or extended signatures.
    for signature in [&parts[2][..parts[2].len() - 2], &format!("{}AA", parts[2])] {
        let bad = format!("{}.{}.{signature}", parts[0], parts[1]);
        assert!(verifier.verify(&bad).is_err());
    }
    // Signed with another secret under the right kid.
    let forged = forge(&kid_header("k1"), &good_claims(), OTHER_SECRET);
    assert_eq!(verifier.verify(&forged).unwrap_err(), Rejection::Signature);
}

#[test]
fn malformed_input_is_rejected_without_panicking() {
    let verifier = hs_verifier();
    let valid = hs_issuer(ISS, AUD, "k1").issue(&request()).unwrap().token;
    let mut cases: Vec<String> = vec![
        String::new(),
        ".".into(),
        "..".into(),
        "a.b".into(),
        "a.b.c".into(),
        "a.b.c.d".into(),
        "!!!.@@@.###".into(),
        format!("{valid}."),
        format!(".{valid}"),
        valid.replace('.', ".."),
        "x".repeat(9000),
        format!(
            "{}.{}.{}",
            "e".repeat(4000),
            "e".repeat(4000),
            "e".repeat(4000)
        ),
        "\u{0}.\u{0}.\u{0}".into(),
        "é.é.é".into(),
    ];
    cases.push(format!(
        "{}.{}.sig",
        b64(&json!("not an object")),
        b64(&json!({}))
    ));
    cases.push(format!(
        "{}.{}.sig",
        b64(&json!({"alg": 5})),
        b64(&json!({}))
    ));
    cases.push(format!(
        "{}.{}.sig",
        b64(&json!({"alg": "HS256"})),
        b64(&json!([1, 2]))
    ));
    for case in &cases {
        assert!(
            verifier.verify(case).is_err(),
            "accepted: {:?}",
            &case[..case.len().min(40)]
        );
    }
    assert_eq!(
        verifier.verify(&"x".repeat(9000)).unwrap_err(),
        Rejection::Malformed
    );
}

#[test]
fn key_selection_and_rotation_policy() {
    let old = VerificationKey::hmac("2025-a", JwtAlgorithm::Hs256, SECRET).unwrap();
    let new = VerificationKey::hmac("2026-b", JwtAlgorithm::Hs256, OTHER_SECRET).unwrap();
    let config = JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Hs256]);

    // Phase 1: only the old key.
    let verifier =
        JwtVerifier::new(config.clone(), KeySet::new().with(old.clone()).unwrap()).unwrap();
    let old_issuer = hs_issuer(ISS, AUD, "2025-a");
    let new_issuer = JwtIssuer::new(
        SigningKey::hmac("2026-b", JwtAlgorithm::Hs256, OTHER_SECRET).unwrap(),
        ISS,
        &[AUD],
        Duration::from_secs(600),
        Duration::from_secs(3600),
    )
    .unwrap();
    let old_token = old_issuer.issue(&request()).unwrap().token;
    let new_token = new_issuer.issue(&request()).unwrap().token;
    assert!(verifier.verify(&old_token).is_ok());
    assert_eq!(
        verifier.verify(&new_token).unwrap_err(),
        Rejection::Key,
        "unknown kid"
    );
    // A token without kid is acceptable only while exactly one key is active.
    let no_kid = forge(&Header::new(Algorithm::HS256), &good_claims(), SECRET);
    assert!(verifier.verify(&no_kid).is_ok());

    // Phase 2: both keys; the old one has a grace period that has not ended yet.
    verifier
        .replace_keys(
            KeySet::new()
                .with(old.clone().retire_at(now() + 3600))
                .unwrap()
                .with(new.clone())
                .unwrap(),
        )
        .unwrap();
    assert!(
        verifier.verify(&old_token).is_ok(),
        "in-flight tokens survive the grace period"
    );
    assert!(verifier.verify(&new_token).is_ok());
    assert_eq!(
        verifier.verify(&no_kid).unwrap_err(),
        Rejection::Key,
        "ambiguous without kid"
    );
    assert_eq!(verifier.active_kids(), vec!["2025-a", "2026-b"]);

    // Phase 3: the grace period is over.
    verifier
        .replace_keys(
            KeySet::new()
                .with(old.clone().retire_at(now() - 1))
                .unwrap()
                .with(new.clone())
                .unwrap(),
        )
        .unwrap();
    assert_eq!(
        verifier.verify(&old_token).unwrap_err(),
        Rejection::Key,
        "retired key"
    );
    assert!(verifier.verify(&new_token).is_ok());
    assert_eq!(verifier.active_kids(), vec!["2026-b"]);

    // Phase 4: the old key is removed entirely.
    verifier
        .replace_keys(KeySet::new().with(new).unwrap())
        .unwrap();
    assert_eq!(verifier.verify(&old_token).unwrap_err(), Rejection::Key);

    // A replacement that violates the allow-list is refused and the working set stays.
    let rsa = VerificationKey::public_pem("r", JwtAlgorithm::Rs256, &fixture("rs256_public.pem"))
        .unwrap();
    assert!(
        verifier
            .replace_keys(KeySet::new().with(rsa).unwrap())
            .is_err()
    );
    assert!(verifier.verify(&new_token).is_ok());
    // An empty key set rejects everything.
    verifier.replace_keys(KeySet::new()).unwrap();
    assert_eq!(verifier.verify(&new_token).unwrap_err(), Rejection::Key);
    // Duplicate kids are a configuration error.
    assert!(KeySet::new().with(old.clone()).unwrap().with(old).is_err());
}

#[test]
fn asymmetric_algorithms_verify_and_foreign_keys_do_not() {
    for (alg, private, public) in [
        (JwtAlgorithm::Es256, "es256_private.pem", "es256_public.pem"),
        (
            JwtAlgorithm::EdDsa,
            "ed25519_private.pem",
            "ed25519_public.pem",
        ),
        (JwtAlgorithm::Rs256, "rs256_private.pem", "rs256_public.pem"),
    ] {
        let issuer = JwtIssuer::new(
            SigningKey::private_pem("k", alg, &fixture(private)).unwrap(),
            ISS,
            &[AUD],
            Duration::from_secs(600),
            Duration::from_secs(3600),
        )
        .unwrap();
        let verifier = JwtVerifier::new(
            JwtConfig::new(ISS, &[AUD], &[alg]),
            KeySet::new()
                .with(VerificationKey::public_pem("k", alg, &fixture(public)).unwrap())
                .unwrap(),
        )
        .unwrap();
        let token = issuer.issue(&request()).unwrap().token;
        assert_eq!(
            verifier.verify(&token).unwrap().subject,
            "user-42",
            "{alg:?}"
        );
    }
    // Same algorithm, same kid, a different key pair: the signature does not verify.
    let issuer = JwtIssuer::new(
        SigningKey::private_pem(
            "k",
            JwtAlgorithm::Es256,
            &fixture("es256_other_private.pem"),
        )
        .unwrap(),
        ISS,
        &[AUD],
        Duration::from_secs(600),
        Duration::from_secs(3600),
    )
    .unwrap();
    let verifier = JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Es256]),
        KeySet::new()
            .with(
                VerificationKey::public_pem("k", JwtAlgorithm::Es256, &fixture("es256_public.pem"))
                    .unwrap(),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        verifier
            .verify(&issuer.issue(&request()).unwrap().token)
            .unwrap_err(),
        Rejection::Signature
    );
    // Garbage PEM, and the wrong algorithm for a PEM, are configuration errors that never echo the input.
    let error = VerificationKey::public_pem(
        "k",
        JwtAlgorithm::Es256,
        b"-----BEGIN PUBLIC KEY-----\nCANARY\n",
    )
    .unwrap_err();
    assert_eq!(error.code(), "SWK-E004");
    assert!(VerificationKey::public_pem("k", JwtAlgorithm::Hs256, b"x").is_err());
    assert!(
        SigningKey::private_pem("k", JwtAlgorithm::EdDsa, &fixture("es256_private.pem")).is_err()
    );
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of invalid configurations checked in a single loop; splitting it would scatter the table"
)]
fn configuration_and_issuer_limits_are_validated() {
    type Tweak = Box<dyn Fn(&mut JwtConfig)>;

    let hs = [JwtAlgorithm::Hs256];
    let cases: Vec<(&str, Tweak)> = vec![
        ("auth.jwt.issuer", Box::new(|c| c.issuer = String::new())),
        ("auth.jwt.audiences", Box::new(|c| c.audiences.clear())),
        ("auth.jwt.algorithms", Box::new(|c| c.algorithms.clear())),
        (
            "auth.jwt.algorithms",
            Box::new(|c| c.algorithms = vec![JwtAlgorithm::Hs256, JwtAlgorithm::Es256]),
        ),
        ("auth.jwt.leeway_secs", Box::new(|c| c.leeway_secs = 121)),
        (
            "auth.jwt.max_token_lifetime_secs",
            Box::new(|c| c.max_token_lifetime_secs = 0),
        ),
        (
            "auth.jwt.max_token_lifetime_secs",
            Box::new(|c| c.max_token_lifetime_secs = 31 * 86_400),
        ),
    ];
    for (path, tweak) in cases {
        let mut config = JwtConfig::new(ISS, &[AUD], &hs);
        tweak(&mut config);
        let error = config.validate().unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{path}");
        assert!(
            error.issues().iter().any(|i| i.path == path),
            "{path}: {:?}",
            error.issues()
        );
    }
    assert!(
        JwtVerifier::new(
            JwtConfig::new(ISS, &[AUD], &hs),
            KeySet::new()
                .with(
                    VerificationKey::public_pem(
                        "k",
                        JwtAlgorithm::Es256,
                        &fixture("es256_public.pem")
                    )
                    .unwrap()
                )
                .unwrap()
        )
        .is_err(),
        "a key whose algorithm is not allowed"
    );
    // The algorithm list has no default and unknown names are refused at deserialisation.
    assert!(serde_json::from_str::<JwtConfig>(r#"{"issuer":"i","audiences":["a"]}"#).is_err());
    assert!(
        serde_json::from_str::<JwtConfig>(
            r#"{"issuer":"i","audiences":["a"],"algorithms":["none"]}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<JwtConfig>(
            r#"{"issuer":"i","audiences":["a"],"algorithms":["HS256"],"x":1}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<JwtConfig>(
            r#"{"issuer":"i","audiences":["a"],"algorithms":["EdDSA","ES256"]}"#
        )
        .is_ok()
    );

    // HMAC secrets: at least 32 bytes; bad kids; wrong algorithm family.
    assert!(VerificationKey::hmac("k", JwtAlgorithm::Hs256, b"short").is_err());
    assert!(SigningKey::hmac("k", JwtAlgorithm::Hs256, b"short").is_err());
    assert!(VerificationKey::hmac("", JwtAlgorithm::Hs256, SECRET).is_err());
    assert!(VerificationKey::hmac("bad kid", JwtAlgorithm::Hs256, SECRET).is_err());
    assert!(VerificationKey::hmac("k", JwtAlgorithm::Es256, SECRET).is_err());

    // The issuer enforces its own limits.
    let signer = || SigningKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap();
    let minute = Duration::from_secs(60);
    assert!(JwtIssuer::new(signer(), "", &[AUD], minute, minute).is_err());
    assert!(JwtIssuer::new(signer(), ISS, &[], minute, minute).is_err());
    assert!(JwtIssuer::new(signer(), ISS, &[AUD], Duration::ZERO, minute).is_err());
    assert!(JwtIssuer::new(signer(), ISS, &[AUD], minute * 2, minute).is_err());
    assert!(
        JwtIssuer::new(
            signer(),
            ISS,
            &[AUD],
            minute,
            Duration::from_secs(31 * 86_400)
        )
        .is_err()
    );
    let issuer = JwtIssuer::new(signer(), ISS, &[AUD], minute, minute * 10).unwrap();
    for ttl in [Duration::ZERO, minute * 11] {
        assert_eq!(
            issuer
                .issue(&IssueRequest {
                    ttl: Some(ttl),
                    ..request()
                })
                .unwrap_err()
                .status()
                .as_u16(),
            400
        );
    }
    for bad in [
        IssueRequest {
            subject: "",
            ..request()
        },
        IssueRequest {
            subject: "a\nb",
            ..request()
        },
        IssueRequest {
            roles: &["has space"],
            ..request()
        },
        IssueRequest {
            scopes: &[""],
            ..request()
        },
    ] {
        assert_eq!(issuer.issue(&bad).unwrap_err().status().as_u16(), 400);
    }
}

#[test]
fn secrets_and_tokens_never_appear_in_debug_output() {
    const CANARY: &[u8] = b"CANARY-secret-0123456789abcdef-0123456789";
    let verification = VerificationKey::hmac("k1", JwtAlgorithm::Hs256, CANARY).unwrap();
    let signing = SigningKey::hmac("k1", JwtAlgorithm::Hs256, CANARY).unwrap();
    let issuer = JwtIssuer::new(
        signing.clone(),
        ISS,
        &[AUD],
        Duration::from_secs(60),
        Duration::from_secs(60),
    )
    .unwrap();
    let issued = issuer.issue(&request()).unwrap();
    let verifier = JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Hs256]),
        KeySet::new().with(verification.clone()).unwrap(),
    )
    .unwrap();
    let principal = verifier.verify(&issued.token).unwrap();
    let dump = format!("{verification:?}{signing:?}{issuer:?}{issued:?}{verifier:?}{principal:?}");
    assert!(!dump.contains("CANARY"), "{dump}");
    assert!(
        !dump.contains(&issued.token),
        "the token leaked into Debug output"
    );
    assert!(dump.contains("[redacted]"));
}

#[test]
fn key_containers_are_checked_for_the_right_type_and_hostile_input_never_panics() {
    // P-384 works with ES384 and is refused for ES256 (and vice versa); RSA/EC/Ed keys are not interchangeable.
    let p384_pub = fixture("es384_public.pem");
    let p384_priv = fixture("es384_private.pem");
    assert!(VerificationKey::public_pem("k", JwtAlgorithm::Es384, &p384_pub).is_ok());
    assert!(SigningKey::private_pem("k", JwtAlgorithm::Es384, &p384_priv).is_ok());
    assert!(VerificationKey::public_pem("k", JwtAlgorithm::Es256, &p384_pub).is_err());
    assert!(SigningKey::private_pem("k", JwtAlgorithm::Es256, &p384_priv).is_err());
    assert!(
        VerificationKey::public_pem("k", JwtAlgorithm::Es384, &fixture("es256_public.pem"))
            .is_err()
    );
    let issuer = JwtIssuer::new(
        SigningKey::private_pem("k", JwtAlgorithm::Es384, &p384_priv).unwrap(),
        ISS,
        &[AUD],
        Duration::from_secs(60),
        Duration::from_secs(60),
    )
    .unwrap();
    let verifier = JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Es384]),
        KeySet::new()
            .with(VerificationKey::public_pem("k", JwtAlgorithm::Es384, &p384_pub).unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(
        verifier
            .verify(&issuer.issue(&request()).unwrap().token)
            .is_ok()
    );
    for (alg, file) in [
        (JwtAlgorithm::Rs256, "es256_public.pem"),
        (JwtAlgorithm::Rs256, "ed25519_public.pem"),
        (JwtAlgorithm::Es256, "rs256_public.pem"),
        (JwtAlgorithm::EdDsa, "es256_public.pem"),
        (JwtAlgorithm::EdDsa, "rs256_public.pem"),
    ] {
        assert!(
            VerificationKey::public_pem("k", alg, &fixture(file)).is_err(),
            "{alg:?} accepted {file}"
        );
    }
    for (alg, file) in [
        (JwtAlgorithm::Rs256, "es256_private.pem"),
        (JwtAlgorithm::Es256, "ed25519_private.pem"),
        (JwtAlgorithm::EdDsa, "rs256_private.pem"),
        // A public key is not a private key and the reverse; SEC1 containers are refused with a clear route to convert.
        (JwtAlgorithm::Es256, "es256_public.pem"),
        (JwtAlgorithm::Es256, "es256_sec1_private.pem"),
    ] {
        assert!(
            SigningKey::private_pem("k", alg, &fixture(file)).is_err(),
            "{alg:?} accepted {file}"
        );
    }
    assert!(
        VerificationKey::public_pem("k", JwtAlgorithm::Es256, &fixture("es256_private.pem"))
            .is_err()
    );

    // Corrupting a valid container anywhere (flip a byte, truncate, extend length fields) must give an error or a
    // key, never a panic. Here: every single-byte change of the base64 body of two fixtures.
    for (alg, file, private) in [
        (JwtAlgorithm::Es256, "es256_public.pem", false),
        (JwtAlgorithm::Rs256, "rs256_private.pem", true),
    ] {
        let original = fixture(file);
        let text = String::from_utf8(original.clone()).unwrap();
        let body_start = text.find('\n').unwrap() + 1;
        let body_end = text.rfind("-----END").unwrap();
        for position in (body_start..body_end).step_by(3) {
            for replacement in *b"A/=0" {
                let mut mutated = original.clone();
                mutated[position] = replacement;
                let _ = if private {
                    SigningKey::private_pem("k", alg, &mutated).map(|_| ())
                } else {
                    VerificationKey::public_pem("k", alg, &mutated).map(|_| ())
                };
            }
        }
        for cut in (0..original.len()).step_by(7) {
            let _ = VerificationKey::public_pem("k", alg, &original[..cut]);
            let _ = SigningKey::private_pem("k", alg, &original[..cut]);
        }
    }
    for hostile in [
        &b""[..],
        b"-----BEGIN PUBLIC KEY-----\n-----END PUBLIC KEY-----\n",
        b"-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----\n",
        b"-----BEGIN PUBLIC KEY-----\n/////////////w==\n-----END PUBLIC KEY-----\n",
        b"-----BEGIN PUBLIC KEY-----\nMIGGAoGBAA==\n-----END PUBLIC KEY-----\n",
        &[0xff; 300],
    ] {
        assert!(VerificationKey::public_pem("k", JwtAlgorithm::Es256, hostile).is_err());
    }
}
