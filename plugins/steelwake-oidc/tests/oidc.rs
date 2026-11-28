//! The relying party against an in-process provider double (see `support`). These tests show what is enforced; they do not
//! show that any particular real provider (Google, Microsoft, Keycloak, …) works.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use steelwake_core::{App, AppError, Service};
use steelwake_oidc::{IdTokenAlg, Identity, Oidc, OidcConfig};
use steelwake_testing::TestClient;
use support::{Idp, REDIRECT_URI, TestKey, now};
use tracing_subscriber::fmt::MakeWriter;

// ---- log capture (one global subscriber per test binary) ------------------------------------------------------------

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}
impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}
fn capture() -> Capture {
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let sink = Capture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(sink.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .finish();
            tracing::subscriber::set_global_default(subscriber).expect("one global subscriber");
            sink
        })
        .clone()
}

type ConfigTweak = Box<dyn Fn(&mut OidcConfig)>;
type ClaimEdit = Box<dyn Fn(&mut serde_json::Map<String, serde_json::Value>) + Send + Sync>;
type DiscoveryEdit = Box<dyn Fn(&mut serde_json::Value) + Send + Sync>;

// ---- helpers ------------------------------------------------------------------------------------------------------

struct Env {
    idp: Arc<Idp>,
    oidc: Oidc,
}

async fn env_with(secret: Option<&str>, configure: impl FnOnce(&mut OidcConfig)) -> Env {
    capture();
    let idp = Idp::start("client-abc", secret).await;
    let mut config = OidcConfig::new(&idp.issuer, "client-abc", REDIRECT_URI);
    if let Some(secret) = secret {
        config = config.with_client_secret(secret);
    }
    config.http_timeout_ms = 2_000;
    configure(&mut config);
    let oidc = Oidc::connect(&config).unwrap();
    Env { idp, oidc }
}

async fn env() -> Env {
    env_with(None, |_| {}).await
}

impl Env {
    /// begin → "browser" authorizes → complete with the right binding.
    async fn login(&self) -> Result<Identity, AppError> {
        let request = self.oidc.begin().await?;
        let (code, state) = self.idp.authorize(&request.url);
        self.oidc
            .complete(&Idp::callback(&code, &state), &request.binding)
            .await
    }

    /// Runs a login with a claim tweak and returns the error code (panics if it succeeds).
    async fn rejected_with(
        &self,
        edit: impl Fn(&mut serde_json::Map<String, serde_json::Value>) + Send + Sync + 'static,
    ) -> String {
        self.idp.edit_claims(edit);
        let error = self.login().await.expect_err("the token must be rejected");
        assert_eq!(error.status().as_u16(), 401, "{error:?}");
        error.code().to_owned()
    }
}

// ---- configuration ------------------------------------------------------------------------------------------------

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of invalid configurations checked in a single loop; splitting it would scatter the table"
)]
fn configuration_is_validated_and_secrets_are_redacted() {
    let ok = || {
        OidcConfig::new(
            "https://accounts.example.test",
            "client",
            "https://app.example.test/cb",
        )
    };
    ok().validate().unwrap();
    OidcConfig::new(
        "http://127.0.0.1:9000",
        "client",
        "http://localhost:3000/cb",
    )
    .validate()
    .unwrap();

    let cases: Vec<(&str, OidcConfig)> = vec![
        (
            "http issuer on a public host",
            OidcConfig::new("http://accounts.example.test", "c", REDIRECT_URI),
        ),
        (
            "issuer with a query",
            OidcConfig::new("https://a.example.test/?x=1", "c", REDIRECT_URI),
        ),
        (
            "issuer with credentials",
            OidcConfig::new("https://u:p@a.example.test", "c", REDIRECT_URI),
        ),
        (
            "no scheme",
            OidcConfig::new("accounts.example.test", "c", REDIRECT_URI),
        ),
        (
            "empty client id",
            OidcConfig::new("https://a.example.test", "", REDIRECT_URI),
        ),
        (
            "client id with a space",
            OidcConfig::new("https://a.example.test", "a b", REDIRECT_URI),
        ),
        (
            "redirect with a fragment",
            OidcConfig::new(
                "https://a.example.test",
                "c",
                "https://app.example.test/cb#x",
            ),
        ),
        (
            "http redirect on a public host",
            OidcConfig::new("https://a.example.test", "c", "http://app.example.test/cb"),
        ),
        (
            "relative redirect",
            OidcConfig::new("https://a.example.test", "c", "/callback"),
        ),
    ];
    for (name, config) in cases {
        let error = config.validate().expect_err(name);
        assert_eq!(error.code(), "SWK-E004", "{name}");
    }
    let tweaks: Vec<(&str, ConfigTweak)> = vec![
        (
            "no openid scope",
            Box::new(|c| c.scopes = vec!["email".into()]),
        ),
        (
            "scope with a space",
            Box::new(|c| c.scopes = vec!["openid".into(), "a b".into()]),
        ),
        ("no algorithms", Box::new(|c| c.allowed_algorithms.clear())),
        ("skew too large", Box::new(|c| c.clock_skew_secs = 301)),
        (
            "zero max auth age",
            Box::new(|c| c.max_auth_age_secs = Some(0)),
        ),
        ("ttl too short", Box::new(|c| c.pending_ttl_secs = 5)),
        ("ttl too long", Box::new(|c| c.pending_ttl_secs = 7200)),
        ("zero pending", Box::new(|c| c.max_pending = 0)),
        (
            "jwks max age too short",
            Box::new(|c| c.jwks_max_age_secs = 5),
        ),
        (
            "jwks max age too long",
            Box::new(|c| c.jwks_max_age_secs = 7 * 86_400),
        ),
        ("timeout too short", Box::new(|c| c.http_timeout_ms = 10)),
        (
            "response limit too small",
            Box::new(|c| c.max_response_bytes = 10),
        ),
        (
            "host with a slash",
            Box::new(|c| c.extra_endpoint_hosts = vec!["a/b".into()]),
        ),
        (
            "empty secret",
            Box::new(|c| c.client_secret = Some(steelwake_core::Secret::new(String::new()))),
        ),
    ];
    for (name, tweak) in tweaks {
        let mut config = ok();
        tweak(&mut config);
        let error = config.validate().expect_err(name);
        assert_eq!(error.code(), "SWK-E004", "{name}");
    }
    // Unknown keys are rejected when loaded from configuration.
    let strict = serde_json::from_value::<OidcConfig>(json!({
        "issuer": "https://a.example.test", "client_id": "c", "redirect_uri": REDIRECT_URI, "surprise": 1
    }));
    assert!(strict.is_err());
    let loaded: OidcConfig = serde_json::from_value(json!({
        "issuer": "https://a.example.test", "client_id": "c", "redirect_uri": REDIRECT_URI,
        "client_secret": "super-secret-value", "allowed_algorithms": ["ES256"]
    }))
    .unwrap();
    assert!(
        !format!("{loaded:?}").contains("super-secret-value"),
        "the secret is redacted in Debug"
    );
    // `none` and HMAC algorithms cannot even be named.
    for bad in ["none", "HS256", "HS512"] {
        let parsed = serde_json::from_value::<OidcConfig>(json!({
            "issuer": "https://a.example.test", "client_id": "c", "redirect_uri": REDIRECT_URI, "allowed_algorithms": [bad]
        }));
        assert!(parsed.is_err(), "{bad} must not be a valid algorithm");
    }
}

// ---- the happy path and what goes on the wire -----------------------------------------------------------------------

#[tokio::test]
async fn a_public_client_signs_in_with_pkce_and_the_provider_sees_a_correct_request() {
    let env = env().await;
    let request = env.oidc.begin().await.unwrap();
    assert!(
        !format!("{request:?}").contains("state="),
        "Debug does not print the URL"
    );
    let (code, state) = env.idp.authorize(&request.url);
    assert_eq!(env.oidc.pending(), 1);
    let identity = env
        .oidc
        .complete(&Idp::callback(&code, &state), &request.binding)
        .await
        .unwrap();
    assert_eq!(identity.subject, "user-123");
    assert_eq!(identity.issuer, env.idp.issuer);
    assert_eq!(identity.email.as_deref(), Some("ada@example.test"));
    assert_eq!(identity.email_verified, Some(true));
    assert_eq!(identity.name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(env.oidc.pending(), 0);
    // Public client: client_id in the body, no Authorization header, the PKCE verifier (never sent to the browser).
    let (authorization, body) = env.idp.last_token_request.lock().unwrap().clone().unwrap();
    assert!(authorization.is_none());
    assert!(
        body.contains("client_id=client-abc")
            && body.contains("code_verifier=")
            && body.contains("grant_type=authorization_code")
    );
    assert!(!request.url.contains("code_verifier"));
    // Discovery and the key set were fetched once and cached for the next sign-in.
    env.login().await.unwrap();
    assert_eq!(env.idp.hits("discovery"), 1);
    assert_eq!(env.idp.hits("jwks"), 1);
    assert_eq!(env.idp.hits("token"), 2);
}

#[tokio::test]
async fn a_confidential_client_authenticates_with_basic_and_never_puts_the_secret_in_a_url_or_body()
{
    let env = env_with(Some("s3cret/with+odd:chars"), |_| {}).await;
    env.login().await.unwrap();
    let (authorization, body) = env.idp.last_token_request.lock().unwrap().clone().unwrap();
    assert!(authorization.unwrap().starts_with("Basic "));
    assert!(!body.contains("s3cret") && !body.contains("client_secret"));
}

#[tokio::test]
async fn max_auth_age_is_requested_and_enforced() {
    let env = env_with(None, |c| c.max_auth_age_secs = Some(300)).await;
    let request = env.oidc.begin().await.unwrap();
    assert!(request.url.contains("max_age=300"));
    // Fresh authentication passes.
    env.idp.edit_claims(|c| {
        c.insert("auth_time".into(), json!(now() - 10));
    });
    let (code, state) = env.idp.authorize(&request.url);
    let identity = env
        .oidc
        .complete(&Idp::callback(&code, &state), &request.binding)
        .await
        .unwrap();
    assert!(identity.auth_time.is_some());
    // Too old, and missing, are rejected.
    assert_eq!(
        env.rejected_with(|c| {
            c.insert("auth_time".into(), json!(now() - 3600));
        })
        .await,
        "SWKOI-004"
    );
    assert_eq!(
        env.rejected_with(|c| {
            c.remove("auth_time");
        })
        .await,
        "SWKOI-004"
    );
}

// ---- state, binding, replay -----------------------------------------------------------------------------------------

#[tokio::test]
async fn a_state_works_once_even_when_the_sign_in_then_fails() {
    let logs = capture();
    let env = env().await;
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    let query = Idp::callback(&code, &state);
    env.oidc.complete(&query, &request.binding).await.unwrap();
    let replay = env
        .oidc
        .complete(&query, &request.binding)
        .await
        .unwrap_err();
    assert_eq!(
        (replay.status().as_u16(), replay.code()),
        (400, "SWKOI-001")
    );
    assert_eq!(
        env.idp.hits("token"),
        1,
        "the replay never reached the provider"
    );

    // A failed attempt (the token is rejected) also consumes the state: an attacker cannot retry it.
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    env.idp.edit_claims(|c| {
        c.insert("iss".into(), json!("https://evil.example.test"));
    });
    let query = Idp::callback(&code, &state);
    assert_eq!(
        env.oidc
            .complete(&query, &request.binding)
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        401
    );
    let again = env
        .oidc
        .complete(&query, &request.binding)
        .await
        .unwrap_err();
    assert_eq!(again.code(), "SWKOI-001");
    assert!(logs.text().contains("wrong issuer"));
}

#[tokio::test]
async fn unknown_missing_duplicated_and_oversized_callbacks_are_refused_without_calling_the_provider()
 {
    let env = env().await;
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    for (name, query) in [
        ("no state", format!("code={code}")),
        ("unknown state", format!("code={code}&state=nonsense")),
        ("empty query", String::new()),
        (
            "duplicate state",
            format!("code={code}&state={state}&state={state}"),
        ),
        (
            "duplicate code",
            format!("code={code}&code=other&state={state}"),
        ),
        (
            "oversized",
            format!("code={code}&state={state}&pad={}", "x".repeat(9_000)),
        ),
    ] {
        let error = env
            .oidc
            .complete(&query, &request.binding)
            .await
            .unwrap_err();
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (400, "SWKOI-001"),
            "{name}"
        );
    }
    assert_eq!(env.idp.hits("token"), 0);
    // The real sign-in is untouched by the junk and still works (the duplicate/oversized cases never consumed it).
    env.oidc
        .complete(&Idp::callback(&code, &state), &request.binding)
        .await
        .unwrap();
    // A callback without a code consumes the state but is refused.
    let request = env.oidc.begin().await.unwrap();
    let (_, state) = env.idp.authorize(&request.url);
    let error = env
        .oidc
        .complete(&format!("state={state}"), &request.binding)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "SWKOI-001");
}

#[tokio::test]
async fn a_callback_from_another_browser_is_refused_and_burns_the_state() {
    let logs = capture();
    let env = env().await;
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    let query = Idp::callback(&code, &state);
    // The attacker lured a victim to a callback with the attacker's code+state: the victim's browser has no binding.
    let error = env.oidc.complete(&query, "").await.unwrap_err();
    assert_eq!((error.status().as_u16(), error.code()), (400, "SWKOI-001"));
    // Other wrong bindings fail the same way (each needs its own sign-in: the first refusal burns the state).
    for wrong in [
        "not-the-binding",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    ] {
        let victim = env.oidc.begin().await.unwrap();
        let (code, state) = env.idp.authorize(&victim.url);
        let error = env
            .oidc
            .complete(&Idp::callback(&code, &state), wrong)
            .await
            .unwrap_err();
        assert_eq!((error.status().as_u16(), error.code()), (400, "SWKOI-001"));
    }
    assert_eq!(
        env.idp.hits("token"),
        0,
        "no code exchange for a callback that fails the binding"
    );
    let right = env
        .oidc
        .complete(&query, &request.binding)
        .await
        .unwrap_err();
    assert_eq!(
        right.code(),
        "SWKOI-001",
        "the state is gone: guessing the binding cannot be retried"
    );
    assert!(logs.text().contains("binding mismatch"));
}

#[tokio::test]
async fn an_expired_sign_in_is_refused() {
    let env = env_with(None, |c| c.pending_ttl_secs = 60).await;
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    env.oidc.age_pending(Duration::from_secs(61));
    let error = env
        .oidc
        .complete(&Idp::callback(&code, &state), &request.binding)
        .await
        .unwrap_err();
    assert_eq!(error.code(), "SWKOI-001");
    assert_eq!(env.idp.hits("token"), 0);
}

#[tokio::test]
async fn provider_errors_and_a_wrong_iss_parameter_are_handled_without_trusting_them() {
    let env = env().await;
    let request = env.oidc.begin().await.unwrap();
    let (_, state) = env.idp.authorize(&request.url);
    let denied = env
        .oidc
        .complete(
            &format!("error=access_denied&error_description=%3Cscript%3E&state={state}"),
            &request.binding,
        )
        .await
        .unwrap_err();
    assert_eq!(
        (denied.status().as_u16(), denied.code()),
        (403, "SWKOI-002")
    );
    assert!(
        !format!("{denied:?}").contains("script"),
        "the provider's text is not echoed"
    );
    assert_eq!(env.idp.hits("token"), 0);

    // RFC 9207: an `iss` that differs from the issuer we started with is a mix-up attempt.
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    let error = env
        .oidc
        .complete(
            &format!("code={code}&state={state}&iss=https%3A%2F%2Fevil.example.test"),
            &request.binding,
        )
        .await
        .unwrap_err();
    assert_eq!((error.status().as_u16(), error.code()), (401, "SWKOI-004"));
    // The correct `iss` is accepted.
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    let iss = url::form_urlencoded::byte_serialize(env.idp.issuer.as_bytes()).collect::<String>();
    env.oidc
        .complete(
            &format!("code={code}&state={state}&iss={iss}"),
            &request.binding,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn the_pending_table_is_bounded_and_expired_entries_make_room() {
    let env = env_with(None, |c| {
        c.max_pending = 3;
        c.pending_ttl_secs = 60;
    })
    .await;
    let mut first = None;
    for n in 0..3 {
        let request = env.oidc.begin().await.unwrap();
        if n == 0 {
            first = Some(request);
        }
    }
    let error = env.oidc.begin().await.unwrap_err();
    assert_eq!((error.status().as_u16(), error.code()), (503, "SWKOI-005"));
    assert_eq!(env.oidc.pending(), 3, "the flood did not grow the table");
    // Completing one frees a slot.
    let first = first.unwrap();
    let (code, state) = env.idp.authorize(&first.url);
    env.oidc
        .complete(&Idp::callback(&code, &state), &first.binding)
        .await
        .unwrap();
    env.oidc.begin().await.unwrap();
    assert_eq!(env.oidc.begin().await.unwrap_err().code(), "SWKOI-005");
    // Expired entries are purged when the table is full.
    env.oidc.age_pending(Duration::from_secs(61));
    env.oidc.begin().await.unwrap();
    assert_eq!(env.oidc.pending(), 1);
}

#[tokio::test]
async fn many_concurrent_sign_ins_each_get_their_own_result() {
    let env = Arc::new(env().await);
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..24 {
        let env = Arc::clone(&env);
        tasks.spawn(async move {
            let request = env.oidc.begin().await.unwrap();
            let (code, state) = env.idp.authorize(&request.url);
            let sub = format!("user-{n}");
            // The provider double mints the same `sub` for everyone, so check isolation through state/binding instead.
            let wrong = env
                .oidc
                .complete(&Idp::callback(&code, &state), "not-mine")
                .await;
            assert!(wrong.is_err());
            let request = env.oidc.begin().await.unwrap();
            let (code, state) = env.idp.authorize(&request.url);
            let identity = env
                .oidc
                .complete(&Idp::callback(&code, &state), &request.binding)
                .await
                .unwrap();
            (sub, identity.subject)
        });
    }
    let mut done = 0;
    while let Some(result) = tasks.join_next().await {
        result.unwrap();
        done += 1;
    }
    assert_eq!(done, 24);
    assert_eq!(env.oidc.pending(), 0);
    assert_eq!(
        env.idp.hits("discovery"),
        1,
        "one discovery fetch no matter how many callers raced for it"
    );
}

// ---- the token endpoint -----------------------------------------------------------------------------------------------

#[tokio::test]
async fn token_endpoint_failures_map_to_safe_errors() {
    use support::Mode;
    for (name, mode, status, code) in [
        ("rejected code", Mode::Status(400), 401, "SWKOI-004"),
        ("unauthorized client", Mode::Status(401), 401, "SWKOI-004"),
        ("provider outage", Mode::Status(503), 502, "SWKOI-003"),
        ("no id_token", Mode::NoIdToken, 401, "SWKOI-004"),
        ("huge response", Mode::Huge, 502, "SWKOI-003"),
        ("redirect is not followed", Mode::Redirect, 502, "SWKOI-003"),
        ("hang", Mode::Hang, 504, "SWKOI-006"),
    ] {
        let env = env_with(None, |c| c.http_timeout_ms = 400).await;
        *env.idp.token_mode.lock().unwrap() = mode;
        let started = std::time::Instant::now();
        let error = env.login().await.unwrap_err();
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (status, code),
            "{name}: {error:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{name}: bounded by the timeout"
        );
    }
}

#[tokio::test]
async fn the_code_is_rejected_when_pkce_would_not_verify_and_the_provider_enforces_one_use() {
    // The double checks the verifier against the challenge: a client that sent the wrong verifier could not sign in, and the
    // happy-path test above proves the real one is accepted. Here: the provider also refuses a replayed code.
    let env = env().await;
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    env.oidc
        .complete(&Idp::callback(&code, &state), &request.binding)
        .await
        .unwrap();
    let second = env.oidc.begin().await.unwrap();
    let (_, state2) = env.idp.authorize(&second.url);
    // Present the already-used code with the new (valid) state: the provider says invalid_grant → 401.
    let error = env
        .oidc
        .complete(&Idp::callback(&code, &state2), &second.binding)
        .await
        .unwrap_err();
    assert_eq!((error.status().as_u16(), error.code()), (401, "SWKOI-004"));
}

// ---- ID-token validation ----------------------------------------------------------------------------------------------

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of forged ID tokens, each breaking a different rule, checked against one provider double"
)]
async fn an_id_token_that_breaks_any_rule_is_refused() {
    let logs = capture();
    let env = env().await;
    // Baseline works.
    env.login().await.unwrap();

    let cases: Vec<(&str, &str, ClaimEdit)> = vec![
        (
            "wrong issuer",
            "wrong issuer",
            Box::new(|c| {
                c.insert("iss".into(), json!("https://evil.example.test"));
            }),
        ),
        (
            "issuer with a trailing slash",
            "wrong issuer",
            Box::new(|c| {
                c.insert(
                    "iss".into(),
                    json!(format!("{}/", c["iss"].as_str().unwrap())),
                );
            }),
        ),
        (
            "wrong audience",
            "wrong audience",
            Box::new(|c| {
                c.insert("aud".into(), json!("someone-else"));
            }),
        ),
        (
            "audience list without us",
            "wrong audience",
            Box::new(|c| {
                c.insert("aud".into(), json!(["a", "b"]));
            }),
        ),
        (
            "expired",
            "expired",
            Box::new(|c| {
                c.insert("exp".into(), json!(now() - 3600));
            }),
        ),
        (
            "expired just outside the skew",
            "expired",
            Box::new(|c| {
                c.insert("exp".into(), json!(now() - 120));
            }),
        ),
        (
            "not yet valid",
            "not yet valid",
            Box::new(|c| {
                c.insert("nbf".into(), json!(now() + 3600));
            }),
        ),
        (
            "issued in the future",
            "issued in the future",
            Box::new(|c| {
                c.insert("iat".into(), json!(now() + 3600));
            }),
        ),
        (
            "no exp",
            "missing claim",
            Box::new(|c| {
                c.remove("exp");
            }),
        ),
        (
            "no sub",
            "missing claim",
            Box::new(|c| {
                c.remove("sub");
            }),
        ),
        (
            "empty sub",
            "bad subject",
            Box::new(|c| {
                c.insert("sub".into(), json!(""));
            }),
        ),
        (
            "numeric sub",
            "bad subject",
            Box::new(|c| {
                c.insert("sub".into(), json!(42));
            }),
        ),
        (
            "nonce missing",
            "nonce mismatch",
            Box::new(|c| {
                c.remove("nonce");
            }),
        ),
        (
            "nonce from another sign-in",
            "nonce mismatch",
            Box::new(|c| {
                c.insert("nonce".into(), json!("another-flows-nonce"));
            }),
        ),
        (
            "several audiences without azp",
            "several audiences without azp",
            Box::new(|c| {
                c.insert("aud".into(), json!(["client-abc", "other"]));
            }),
        ),
        (
            "azp is someone else",
            "authorized party mismatch",
            Box::new(|c| {
                c.insert("azp".into(), json!("other"));
            }),
        ),
    ];
    for (name, reason, edit) in cases {
        let code = env.rejected_with(edit).await;
        assert_eq!(code, "SWKOI-004", "{name}");
        assert!(
            logs.text().contains(reason),
            "{name}: the log says why ({reason})"
        );
    }

    // Allowed variants: several audiences with the right azp, and a small clock skew.
    env.idp.edit_claims(|c| {
        c.insert("aud".into(), json!(["client-abc", "other"]));
        c.insert("azp".into(), json!("client-abc"));
        c.insert("exp".into(), json!(now() - 30));
    });
    env.login().await.unwrap();
}

#[tokio::test]
async fn signature_algorithm_and_key_attacks_are_refused() {
    let logs = capture();
    let env = env().await;
    env.login().await.unwrap();
    let x = env.idp.keys.lock().unwrap()[0].jwk()["x"]
        .as_str()
        .unwrap()
        .to_owned();
    env.idp.edit_claims(|_| {});
    let attacks: Vec<(&str, support::Tweaks, &str)> = vec![
        (
            "tampered signature",
            support::Tweaks {
                tamper: true,
                ..Default::default()
            },
            "bad signature",
        ),
        (
            "alg none",
            support::Tweaks {
                alg: Some("none".into()),
                ..Default::default()
            },
            "malformed header",
        ),
        (
            "HS256 signed with the public key (algorithm confusion)",
            support::Tweaks {
                alg: Some("HS256".into()),
                hmac_secret: Some(x.clone()),
                ..Default::default()
            },
            "algorithm not allowed",
        ),
        (
            "ES384 header on an ES256 client",
            support::Tweaks {
                alg: Some("ES384".into()),
                ..Default::default()
            },
            "algorithm not allowed",
        ),
        (
            "RS256 header on an EC key",
            support::Tweaks {
                alg: Some("RS256".into()),
                ..Default::default()
            },
            "no matching signing key",
        ),
        (
            "unknown kid",
            support::Tweaks {
                kid: Some(Some("ghost".into())),
                ..Default::default()
            },
            "no matching signing key",
        ),
    ];
    for (name, tweaks, reason) in attacks {
        env.idp.tweak(|t| *t = tweaks);
        let error = env.login().await.expect_err(name);
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (401, "SWKOI-004"),
            "{name}"
        );
        assert!(
            logs.text().contains(reason),
            "{name}: expected the log to say {reason}"
        );
    }
    env.idp.tweak(|t| *t = support::Tweaks::default());
    env.login().await.unwrap();

    // A key published for another curve, a key marked for another algorithm, and one marked for encryption are not used to
    // verify an ES256 token, even though the coordinates and the kid are the real ones.
    let real = env.idp.keys.lock().unwrap()[0].jwk();
    for (name, field, value) in [
        ("another curve", "crv", json!("P-384")),
        ("another key type", "kty", json!("RSA")),
        ("marked for another algorithm", "alg", json!("RS256")),
        ("marked for encryption", "use", json!("enc")),
    ] {
        let mut jwk = real.clone();
        jwk[field] = value;
        env.idp.set_jwks_override(json!({"keys": [jwk]}));
        // A fresh client, so that the key set is fetched again.
        let fresh = Oidc::connect(env.oidc.config()).unwrap();
        let request = fresh.begin().await.unwrap();
        let (code, state) = env.idp.authorize(&request.url);
        let error = fresh
            .complete(&Idp::callback(&code, &state), &request.binding)
            .await
            .expect_err(name);
        assert_eq!(error.code(), "SWKOI-004", "{name}");
    }
}

#[tokio::test]
async fn a_token_without_kid_is_accepted_only_when_the_key_is_unambiguous() {
    let env = env().await;
    env.idp.tweak(|t| t.kid = Some(None));
    env.login().await.unwrap();
    // With two keys that could fit, a token without kid is refused rather than guessed.
    let env = env_with(None, |_| {}).await;
    env.idp.keys.lock().unwrap().push(TestKey::ec("key-2"));
    env.idp.tweak(|t| t.kid = Some(None));
    let error = env.login().await.unwrap_err();
    assert_eq!(error.code(), "SWKOI-004");
}

#[tokio::test]
async fn key_rotation_is_followed_but_refreshes_are_rate_limited() {
    let env = env_with(None, |c| c.jwks_min_refresh_secs = 30).await;
    env.login().await.unwrap();
    assert_eq!(env.idp.hits("jwks"), 1);
    // The provider rotates: a new key signs, the old one is gone from the set.
    *env.idp.keys.lock().unwrap() = vec![TestKey::ec("key-2")];
    // Within the minimum refresh interval the unknown kid does NOT cause a refetch (an attacker could otherwise make us hammer
    // the provider by sending tokens with random kids).
    let error = env.login().await.unwrap_err();
    assert_eq!(error.code(), "SWKOI-004");
    assert_eq!(env.idp.hits("jwks"), 1);
    // With a zero interval the same situation refreshes once and the rotated key is accepted.
    let env = env_with(None, |c| c.jwks_min_refresh_secs = 0).await;
    env.login().await.unwrap();
    *env.idp.keys.lock().unwrap() = vec![TestKey::ec("key-2")];
    env.login().await.unwrap();
    assert_eq!(
        env.idp.hits("jwks"),
        2,
        "exactly one refresh for the rotation"
    );
    // Random kids with a zero interval: one refresh per attempt at most, never a loop.
    env.idp.tweak(|t| t.kid = Some(Some("ghost".into())));
    for _ in 0..3 {
        assert!(env.login().await.is_err());
    }
    assert_eq!(env.idp.hits("jwks"), 5);
}

#[tokio::test]
async fn a_cached_jwks_expires_after_its_maximum_age() {
    let env = env_with(None, |c| {
        c.jwks_max_age_secs = 3600;
        c.jwks_min_refresh_secs = 100_000;
    })
    .await;
    env.login().await.unwrap();
    env.login().await.unwrap();
    assert_eq!(env.idp.hits("jwks"), 1, "the cache is used while fresh");
    // The provider replaces key-1 by key-2. Only the maximum age can make the cache refetch here (the minimum refresh
    // interval for unknown kids is set far away), so a revoked key cannot stay trusted for as long as the process runs.
    *env.idp.keys.lock().unwrap() = vec![TestKey::ec("key-2")];
    env.oidc.age_caches(Duration::from_secs(3601));
    env.login().await.unwrap();
    assert_eq!(env.idp.hits("jwks"), 2, "a stale JWKS is fetched again");
}

#[tokio::test]
async fn a_changed_jwks_uri_drops_the_cached_keys() {
    let env = env_with(None, |c| {
        c.jwks_max_age_secs = 86_400;
        c.jwks_min_refresh_secs = 100_000;
    })
    .await;
    env.login().await.unwrap();
    assert_eq!(env.idp.hits("jwks"), 1);
    // The provider moves its JWKS and rotates; rediscovery (forced by ageing) reports the new URI. The cache is far younger
    // than its maximum age and the minimum refresh interval is far away, so only the URI change can trigger the refetch.
    *env.idp.keys.lock().unwrap() = vec![TestKey::ec("key-2")];
    let moved = format!("{}/jwks-v2", env.idp.issuer);
    env.idp
        .edit_discovery(move |d| d["jwks_uri"] = json!(moved.clone()));
    env.oidc.age_caches(Duration::from_secs(3601));
    env.login().await.unwrap();
    assert_eq!(env.idp.hits("jwks"), 2);
}

#[tokio::test]
async fn rsa_signatures_work_and_short_rsa_keys_are_refused() {
    let logs = capture();
    let env = env_with(None, |c| c.allowed_algorithms = vec![IdTokenAlg::RS256]).await;
    *env.idp.keys.lock().unwrap() = vec![TestKey::rsa("rsa-1")];
    let identity = env.login().await.unwrap();
    assert_eq!(identity.subject, "user-123");
    // Published as RS256-only: an EC token is refused.
    env.idp.keys.lock().unwrap().push(TestKey::ec("ec-1"));
    env.idp.tweak(|t| t.sign_with = 1);
    assert!(env.login().await.is_err());

    // A provider key shorter than 2048 bits is not trusted (ring cannot make one, so publish a 1024-bit modulus by hand; the
    // signature will not verify either way, but the log shows which rule fired first).
    let env = env_with(None, |c| c.allowed_algorithms = vec![IdTokenAlg::RS256]).await;
    *env.idp.keys.lock().unwrap() = vec![TestKey::rsa("short")];
    // Replace the JWKS with a hand-made 1024-bit modulus.
    let fake_modulus = {
        use base64::Engine;
        let mut bytes = vec![0xC5u8; 128];
        bytes[0] = 0xC5;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    };
    env.idp.set_jwks_override(json!({"keys": [{"kty": "RSA", "kid": "short", "alg": "RS256", "use": "sig", "n": fake_modulus, "e": "AQAB"}]}));
    let error = env.login().await.unwrap_err();
    assert_eq!(error.code(), "SWKOI-004");
    assert!(logs.text().contains("RSA key shorter than 2048 bits"));
}

// ---- discovery ------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn a_discovery_document_that_does_not_match_the_configuration_is_refused() {
    let logs = capture();
    // Different issuer (mix-up) and a trailing-slash "equivalent" are both refused: the comparison is byte for byte.
    let cases: Vec<(&str, DiscoveryEdit, &str)> = vec![
        (
            "another issuer",
            Box::new(|d: &mut serde_json::Value| d["issuer"] = json!("https://evil.example.test")),
            "differs from the configured issuer",
        ),
        (
            "issuer with a trailing slash",
            Box::new(|d| {
                let v = format!("{}/", d["issuer"].as_str().unwrap());
                d["issuer"] = json!(v);
            }),
            "differs from the configured issuer",
        ),
        (
            "token endpoint on another host",
            Box::new(|d| d["token_endpoint"] = json!("https://evil.example.test/token")),
            "not https on an allowed host",
        ),
        (
            "authorization endpoint on another host",
            Box::new(|d| {
                d["authorization_endpoint"] = json!("https://evil.example.test/authorize");
            }),
            "not https on an allowed host",
        ),
        (
            "jwks on another host",
            Box::new(|d| d["jwks_uri"] = json!("https://evil.example.test/jwks")),
            "not https on an allowed host",
        ),
        (
            "plain http endpoint on a public host",
            Box::new(|d| d["token_endpoint"] = json!("http://evil.example.test/token")),
            "not https on an allowed host",
        ),
        (
            "endpoint with credentials",
            Box::new(|d| {
                let v = d["token_endpoint"]
                    .as_str()
                    .unwrap()
                    .replace("http://", "http://u:p@");
                d["token_endpoint"] = json!(v);
            }),
            "not https on an allowed host",
        ),
        (
            "javascript scheme",
            Box::new(|d| d["authorization_endpoint"] = json!("javascript:alert(1)")),
            "not https on an allowed host",
        ),
        (
            "PKCE S256 not offered",
            Box::new(|d| d["code_challenge_methods_supported"] = json!(["plain"])),
            "PKCE S256",
        ),
        (
            "no acceptable signing algorithm",
            Box::new(|d| d["id_token_signing_alg_values_supported"] = json!(["HS256"])),
            "no algorithm this client accepts",
        ),
    ];
    for (name, edit, reason) in cases {
        let env = env().await;
        env.idp.edit_discovery(edit);
        let error = env.oidc.begin().await.expect_err(name);
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (502, "SWKOI-003"),
            "{name}"
        );
        assert!(logs.text().contains(reason), "{name}: {reason}");
        assert_eq!(
            env.oidc.pending(),
            0,
            "{name}: nothing was stored for a refused discovery"
        );
    }
}

#[tokio::test]
async fn extra_endpoint_hosts_must_be_listed_explicitly() {
    let env = env_with(None, |c| {
        c.extra_endpoint_hosts = vec!["login.partner.example.test".into()];
    })
    .await;
    env.idp
        .edit_discovery(|d| d["jwks_uri"] = json!("https://login.partner.example.test/keys"));
    let request = env.oidc.begin().await.unwrap();
    assert!(request.url.starts_with(&env.idp.issuer));
}

#[tokio::test]
async fn discovery_failures_are_not_cached_and_responses_are_bounded() {
    use support::Mode;
    let env = env_with(None, |c| c.http_timeout_ms = 400).await;
    *env.idp.discovery_mode.lock().unwrap() = Mode::Status(500);
    assert_eq!(env.oidc.begin().await.unwrap_err().code(), "SWKOI-003");
    *env.idp.discovery_mode.lock().unwrap() = Mode::Huge;
    assert_eq!(env.oidc.begin().await.unwrap_err().code(), "SWKOI-003");
    *env.idp.discovery_mode.lock().unwrap() = Mode::Redirect;
    assert_eq!(
        env.oidc.begin().await.unwrap_err().code(),
        "SWKOI-003",
        "redirects are not followed"
    );
    *env.idp.discovery_mode.lock().unwrap() = Mode::Hang;
    assert_eq!(env.oidc.begin().await.unwrap_err().code(), "SWKOI-006");
    *env.idp.discovery_mode.lock().unwrap() = Mode::Normal;
    env.oidc.begin().await.unwrap();
    assert_eq!(
        env.idp.hits("discovery"),
        5,
        "every failure was retried, none was cached"
    );
    env.oidc.begin().await.unwrap();
    assert_eq!(env.idp.hits("discovery"), 5, "the good document is cached");
    // A key set that is not JSON, and one that is huge, are refused as provider failures.
    *env.idp.jwks_mode.lock().unwrap() = Mode::Huge;
    assert_eq!(env.login().await.unwrap_err().code(), "SWKOI-003");
    *env.idp.jwks_mode.lock().unwrap() = Mode::Status(500);
    assert_eq!(env.login().await.unwrap_err().code(), "SWKOI-003");
}

#[tokio::test]
async fn an_unreachable_provider_is_a_502_and_nothing_leaks() {
    capture();
    let config = OidcConfig::new("http://127.0.0.1:1", "client-abc", REDIRECT_URI);
    let oidc = Oidc::connect(&config).unwrap();
    let error = oidc.begin().await.unwrap_err();
    assert_eq!(error.code(), "SWKOI-003");
    assert!(
        !format!("{error:?}").contains("127.0.0.1"),
        "the provider address is not in the error"
    );
}

// ---- secrets stay out of logs and Debug ----------------------------------------------------------------------------------

#[tokio::test]
async fn no_secret_token_or_code_reaches_a_log_line_or_a_debug_string() {
    let logs = capture();
    let env = env_with(Some("CLIENT-SECRET-CANARY"), |_| {}).await;
    let request = env.oidc.begin().await.unwrap();
    let (code, state) = env.idp.authorize(&request.url);
    let identity = env
        .oidc
        .complete(&Idp::callback(&code, &state), &request.binding)
        .await
        .unwrap();
    // Failing paths too.
    env.idp.edit_claims(|c| {
        c.insert("aud".into(), json!("nobody"));
    });
    let request2 = env.oidc.begin().await.unwrap();
    let (code2, state2) = env.idp.authorize(&request2.url);
    let _ = env
        .oidc
        .complete(&Idp::callback(&code2, &state2), &request2.binding)
        .await;
    let _ = env
        .oidc
        .complete(&Idp::callback(&code2, &state2), "wrong-binding")
        .await;
    let text = logs.text();
    let debug = format!(
        "{:?} {:?} {:?} {:?}",
        env.oidc,
        env.oidc.config(),
        request,
        identity
    );
    for canary in [
        "CLIENT-SECRET-CANARY",
        "ACCESS-TOKEN-CANARY",
        "REFRESH-TOKEN-CANARY",
        &code,
        &state,
        &request.binding,
        &code2,
        &state2,
    ] {
        assert!(!text.contains(canary), "log contains {canary}");
        assert!(!debug.contains(canary), "Debug contains {canary}");
    }
    assert!(
        !text.contains("ada@example.test") && !debug.contains("ada@example.test"),
        "no personal data in logs or Debug"
    );
    assert!(!text.contains("eyJ"), "no token material in logs");
}

// ---- integration with the app --------------------------------------------------------------------------------------------

#[tokio::test]
async fn install_provides_the_client_to_handlers() {
    let idp = Idp::start("client-abc", None).await;
    let mut app = App::new();
    steelwake_oidc::install(
        &mut app,
        OidcConfig::new(&idp.issuer, "client-abc", REDIRECT_URI),
    )
    .unwrap();
    app.get("/login", |oidc: Service<Oidc>| async move {
        let request = oidc.begin().await?;
        Ok::<_, AppError>(format!("{}\n{}", request.url, request.binding))
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    let reply = client.get("/login").send().await.unwrap();
    assert_eq!(reply.status().as_u16(), 200);
    let text = reply.text();
    let (url, binding) = text.split_once('\n').unwrap();
    assert!(url.starts_with(&idp.issuer) && !binding.is_empty());
    // An invalid configuration is refused at install time, naming the field and not echoing values.
    let mut bad_app = App::new();
    let error = steelwake_oidc::install(
        &mut bad_app,
        OidcConfig::new("http://not-loopback.example.test", "c", REDIRECT_URI),
    )
    .err()
    .unwrap();
    assert_eq!(error.code(), "SWK-E004");
}
