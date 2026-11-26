//! The relying party against a *real* `OpenID` provider started by the person running the test (`scripts/external-oidc.sh`:
//! Dex in Docker with its mock connector, which signs the user in without a password form). Opt-in: `#[ignore]`d, so it shows
//! as ignored (never as passed) unless run with `--ignored`; then it fails when the variables are missing.
//!
//! Variables: `STEELWAKE_EXTERNAL_OIDC_ISSUER`, `STEELWAKE_EXTERNAL_OIDC_CLIENT_ID`, `STEELWAKE_EXTERNAL_OIDC_CLIENT_SECRET`,
//! `STEELWAKE_EXTERNAL_OIDC_REDIRECT_URI` (loopback; nothing has to listen there), optional `STEELWAKE_EXTERNAL_OIDC_EXPECT_EMAIL`.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use steelwake_oidc::{Oidc, OidcConfig};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set to run this test"))
}

/// Plays the browser: follows redirects by hand, carrying cookies, until the provider redirects to `redirect_uri`.
async fn browse(http: &reqwest::Client, start: &str, redirect_uri: &str) -> String {
    let mut url = url::Url::parse(start).unwrap();
    let mut cookies: Vec<String> = Vec::new();
    for _ in 0..15 {
        if url.as_str().starts_with(redirect_uri) {
            return url.query().unwrap_or_default().to_owned();
        }
        let mut request = http.get(url.clone());
        if !cookies.is_empty() {
            request = request.header("cookie", cookies.join("; "));
        }
        let response = request.send().await.unwrap();
        for value in response.headers().get_all("set-cookie") {
            if let Some(pair) = value.to_str().unwrap().split(';').next() {
                cookies.push(pair.to_owned());
            }
        }
        let status = response.status();
        let Some(location) = response.headers().get("location") else {
            panic!(
                "the provider stopped at {url} with {status} and no redirect (an interactive page?)"
            );
        };
        url = url.join(location.to_str().unwrap()).unwrap();
    }
    panic!("too many redirects");
}

fn config() -> OidcConfig {
    let mut config = OidcConfig::new(
        var("STEELWAKE_EXTERNAL_OIDC_ISSUER"),
        var("STEELWAKE_EXTERNAL_OIDC_CLIENT_ID"),
        var("STEELWAKE_EXTERNAL_OIDC_REDIRECT_URI"),
    );
    config.client_secret = Some(steelwake_core::Secret::new(var(
        "STEELWAKE_EXTERNAL_OIDC_CLIENT_SECRET",
    )));
    config.scopes = vec!["openid".into(), "email".into(), "profile".into()];
    config.http_timeout_ms = 10_000;
    config
}

#[tokio::test]
#[ignore = "needs a running OpenID provider: scripts/external-oidc.sh"]
async fn sign_in_against_a_real_provider_and_every_replay_is_refused() {
    let redirect_uri = var("STEELWAKE_EXTERNAL_OIDC_REDIRECT_URI");
    let oidc = Oidc::connect(&config()).unwrap();
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // Discovery, authorization, the provider's own sign-in, code exchange, JWKS fetch and ID-token validation: all real.
    let request = oidc.begin().await.unwrap();
    let query = browse(&http, &request.url, &redirect_uri).await;
    let identity = oidc
        .complete(&query, &request.binding)
        .await
        .expect("real provider sign-in");
    assert_eq!(identity.issuer, var("STEELWAKE_EXTERNAL_OIDC_ISSUER"));
    assert!(!identity.subject.is_empty());
    if let Ok(expected) = std::env::var("STEELWAKE_EXTERNAL_OIDC_EXPECT_EMAIL") {
        assert_eq!(identity.email.as_deref(), Some(expected.as_str()));
    }
    eprintln!(
        "signed in: issuer={} email={:?} email_verified={:?} claims={:?}",
        identity.issuer,
        identity.email,
        identity.email_verified,
        identity.claims.keys().collect::<Vec<_>>()
    );

    // The same callback again: the state was consumed.
    let replay = oidc
        .complete(&query, &request.binding)
        .await
        .expect_err("replay");
    assert_eq!(
        (replay.status().as_u16(), replay.code()),
        (400, "SWKOI-001")
    );

    // A callback completed from another browser (wrong binding cookie) is refused, and burns the state.
    let second = oidc.begin().await.unwrap();
    let query = browse(&http, &second.url, &redirect_uri).await;
    let stolen = oidc
        .complete(&query, "not-the-cookie-of-this-browser")
        .await
        .expect_err("binding");
    assert_eq!(
        (stolen.status().as_u16(), stolen.code()),
        (400, "SWKOI-001")
    );
    let after = oidc
        .complete(&query, &second.binding)
        .await
        .expect_err("state burnt");
    assert_eq!(after.code(), "SWKOI-001");
}
