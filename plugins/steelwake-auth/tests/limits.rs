//! Rate limits and token revocation through the real request pipeline, in process and over a socket.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use steelwake_auth::{
    Access, IssueRequest, JwtAlgorithm, JwtConfig, JwtIssuer, JwtVerifier, KeySet, Principal,
    ProxyLayer, RateLimitConfig, RateLimiter, RevocationList, Revocations, SigningKey, TokenSource,
    TrustedProxies, VerificationKey, install, install_with_revocations, public, require,
};
use steelwake_core::{App, AppError, Module, Result, Service};
use steelwake_testing::{TestClient, TestResponse, TestServer};

const SECRET: &[u8] = b"test-only-secret-0123456789abcdef-0123456789";
const ISS: &str = "https://auth.example.test";
const AUD: &str = "steelwake-api";

fn verifier() -> JwtVerifier {
    let key = VerificationKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap();
    JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Hs256]),
        KeySet::new().with(key).unwrap(),
    )
    .unwrap()
}

fn bearer(subject: &str) -> String {
    let issued = JwtIssuer::new(
        SigningKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap(),
        ISS,
        &[AUD],
        Duration::from_secs(600),
        Duration::from_secs(3600),
    )
    .unwrap()
    .issue(&IssueRequest {
        subject,
        roles: &[],
        scopes: &[],
        ttl: None,
    })
    .unwrap();
    format!("Bearer {}", issued.token)
}

/// `max_requests` per hour: nothing is regained while a test runs.
fn limiter(max_requests: u32) -> Arc<RateLimiter> {
    Arc::new(RateLimiter::new(&RateLimitConfig::new(max_requests, 3_600_000)).unwrap())
}

async fn ok() -> &'static str {
    "ok"
}

async fn client(app: App) -> TestClient {
    TestClient::new(&app.build().await.unwrap())
}

fn status(response: &TestResponse) -> u16 {
    response.status().as_u16()
}

fn login_app(proxies: Option<TrustedProxies>) -> App {
    let mut app = App::new();
    if let Some(proxies) = proxies {
        app.outer_layer(ProxyLayer::new(proxies));
    }
    app.register(
        Module::new("login")
            .prefix("/login")
            .on_request(limiter(2).per_client())
            .post("/", ok),
    )
    .unwrap();
    app.get("/free", ok).unwrap();
    app
}

#[tokio::test]
async fn a_client_over_its_limit_gets_429_and_others_do_not() {
    let client = client(login_app(None)).await;
    let post = |peer: &'static str| client.post("/login").peer(peer).send();
    assert_eq!(status(&post("192.0.2.1:1000").await.unwrap()), 200);
    // Another port is the same client.
    assert_eq!(status(&post("192.0.2.1:2000").await.unwrap()), 200);
    let refused = post("192.0.2.1:3000").await.unwrap();
    assert_eq!(status(&refused), 429);
    assert_eq!(
        refused.json::<serde_json::Value>().unwrap()["code"],
        "SWK-E160"
    );
    let wait: u64 = refused.header("retry-after").unwrap().parse().unwrap();
    assert!((1..=1800).contains(&wait), "{wait}");

    assert_eq!(status(&post("192.0.2.2:1000").await.unwrap()), 200);
    let free = client.get("/free").peer("192.0.2.1:1000").send().await;
    assert_eq!(
        status(&free.unwrap()),
        200,
        "the limit belongs to its module"
    );
}

#[tokio::test]
async fn an_ipv6_client_is_its_64_bit_network_and_a_mapped_ipv4_is_ipv4() {
    let client = client(login_app(None)).await;
    let post = |peer: &'static str| client.post("/login").peer(peer).send();
    assert_eq!(status(&post("[2001:db8:1:2::1]:1").await.unwrap()), 200);
    assert_eq!(
        status(&post("[2001:db8:1:2:ffff::9]:1").await.unwrap()),
        200
    );
    assert_eq!(status(&post("[2001:db8:1:2::3]:1").await.unwrap()), 429);
    assert_eq!(status(&post("[2001:db8:1:3::1]:1").await.unwrap()), 200);

    assert_eq!(status(&post("[::ffff:192.0.2.1]:1").await.unwrap()), 200);
    assert_eq!(status(&post("192.0.2.1:1").await.unwrap()), 200);
    assert_eq!(status(&post("192.0.2.1:1").await.unwrap()), 429);
}

#[tokio::test]
async fn forwarded_addresses_count_only_from_a_trusted_proxy() {
    let trusted = TrustedProxies::parse(&["10.0.0.0/8"]).unwrap();
    let client = client(login_app(Some(trusted))).await;
    let post = |peer: &'static str, forwarded: String| {
        client
            .post("/login")
            .peer(peer)
            .header("x-forwarded-for", &forwarded)
            .send()
    };
    // Behind the proxy each client has its own budget.
    for i in 1..=5 {
        let response = post("10.0.0.1:1", format!("198.51.100.{i}")).await.unwrap();
        assert_eq!(status(&response), 200);
    }
    // A direct client cannot get a fresh budget by inventing addresses.
    let mut seen = Vec::new();
    for i in 1..=4 {
        let response = post("192.0.2.1:1", format!("203.0.113.{i}")).await.unwrap();
        seen.push(status(&response));
    }
    assert_eq!(seen, [200, 200, 429, 429]);
}

#[tokio::test]
async fn a_principal_is_limited_across_addresses_and_anonymous_callers_by_address() {
    let mut app = App::new();
    install(&mut app, verifier(), TokenSource::bearer()).unwrap();
    app.register(
        Module::new("api")
            .prefix("/api")
            .on_request(limiter(2).per_principal())
            .on_request(public())
            .get("/", ok),
    )
    .unwrap();
    let client = client(app).await;
    let get = |peer: &'static str, subject: Option<&str>| {
        let request = client.get("/api").peer(peer);
        match subject {
            Some(subject) => request.header("authorization", &bearer(subject)),
            None => request,
        }
        .send()
    };
    assert_eq!(status(&get("192.0.2.1:1", Some("ada")).await.unwrap()), 200);
    assert_eq!(status(&get("192.0.2.2:1", Some("ada")).await.unwrap()), 200);
    assert_eq!(status(&get("192.0.2.3:1", Some("ada")).await.unwrap()), 429);
    assert_eq!(
        status(&get("192.0.2.1:1", Some("grace")).await.unwrap()),
        200
    );
    assert_eq!(status(&get("192.0.2.1:1", None).await.unwrap()), 200);
}

#[tokio::test]
async fn the_limit_holds_on_the_http1_fast_path_over_a_real_socket() {
    let server = TestServer::start(login_app(None)).await.unwrap();
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(status(&server.post("/login").send().await.unwrap()));
    }
    assert_eq!(seen, [200, 200, 429, 429]);
}

async fn logout(
    principal: Principal,
    Service(list): Service<RevocationList>,
) -> Result<&'static str> {
    list.revoke(&principal)?;
    Ok("bye")
}

fn revocable_app(revocations: Arc<dyn Revocations>) -> App {
    let mut app = App::new();
    install_with_revocations(&mut app, verifier(), TokenSource::bearer(), revocations).unwrap();
    app.register(
        Module::new("me")
            .prefix("/me")
            .on_request(require(Access::authenticated()))
            .get("/", ok),
    )
    .unwrap();
    app.register(
        Module::new("open")
            .prefix("/open")
            .on_request(public())
            .get("/", ok),
    )
    .unwrap();
    app.get("/undeclared", ok).unwrap();
    app
}

#[tokio::test]
async fn a_revoked_token_is_refused_everywhere_over_a_real_socket() {
    let list = Arc::new(RevocationList::new(100).unwrap());
    let mut app = revocable_app(Arc::clone(&list) as Arc<dyn Revocations>);
    app.provide_arc(Arc::clone(&list)).unwrap();
    app.register(
        Module::new("logout")
            .prefix("/logout")
            .on_request(require(Access::authenticated()))
            .post("/", logout),
    )
    .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let get =
        |path: &'static str, auth: &str| server.get(path).header("authorization", auth).send();

    let (phone, laptop) = (bearer("ada"), bearer("ada"));
    assert_eq!(status(&get("/me", &phone).await.unwrap()), 200);
    let bye = server.post("/logout").header("authorization", &phone);
    assert_eq!(status(&bye.send().await.unwrap()), 200);

    let refused = get("/me", &phone).await.unwrap();
    assert_eq!(status(&refused), 401);
    assert_eq!(
        refused.header("www-authenticate"),
        Some("Bearer error=\"invalid_token\"")
    );
    assert!(!refused.text().contains("revoked"), "{}", refused.text());
    assert_eq!(status(&get("/open", &phone).await.unwrap()), 401);
    assert_eq!(status(&get("/me", &laptop).await.unwrap()), 200);

    list.revoke_subject("ada").unwrap();
    assert_eq!(status(&get("/me", &laptop).await.unwrap()), 401);
    assert_eq!(status(&get("/me", &bearer("grace")).await.unwrap()), 200);

    // The rest of `install` still holds: deny by default, anonymous callers, bad tokens.
    assert_eq!(
        status(&get("/undeclared", &bearer("grace")).await.unwrap()),
        403
    );
    assert_eq!(status(&server.get("/me").send().await.unwrap()), 401);
    assert_eq!(status(&server.get("/open").send().await.unwrap()), 200);
    assert_eq!(status(&get("/me", "Bearer a.b.c").await.unwrap()), 401);
}

struct BrokenStore;

impl Revocations for BrokenStore {
    fn is_revoked<'a>(
        &'a self,
        _: &'a Principal,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(async {
            tokio::task::yield_now().await;
            Err(AppError::overloaded())
        })
    }
}

#[tokio::test]
async fn a_store_that_cannot_answer_refuses_the_token() {
    let client = client(revocable_app(Arc::new(BrokenStore))).await;
    let ada = bearer("ada");
    let with_token = |path: &'static str| client.get(path).header("authorization", &ada).send();
    assert_eq!(status(&with_token("/me").await.unwrap()), 503);
    assert_eq!(status(&with_token("/open").await.unwrap()), 503);
    // Without a token there is nothing to look up.
    assert_eq!(status(&client.get("/open").send().await.unwrap()), 200);
}
