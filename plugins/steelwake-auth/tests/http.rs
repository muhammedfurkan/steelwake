//! Authentication, default-deny RBAC, CORS, trusted proxies, CSRF and cookies, through the real request pipeline.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::time::Duration;

use steelwake_auth::{
    Access, ClientInfo, CorsConfig, CorsLayer, CsrfConfig, CsrfLayer, IssueRequest, JwtAlgorithm,
    JwtConfig, JwtIssuer, JwtVerifier, KeySet, Principal, ProxyLayer, SameSite, SetCookie,
    SigningKey, TokenSource, TrustedProxies, VerificationKey, install, public, require,
};
use steelwake_core::{App, AppError, Context, HookRequest, Module, Result};
use steelwake_testing::{TestClient, TestResponse, TestServer};

const SECRET: &[u8] = b"test-only-secret-0123456789abcdef-0123456789";
const ISS: &str = "https://auth.example.test";
const AUD: &str = "steelwake-api";

fn issuer() -> JwtIssuer {
    JwtIssuer::new(
        SigningKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap(),
        ISS,
        &[AUD],
        Duration::from_secs(600),
        Duration::from_secs(3600),
    )
    .unwrap()
}

fn verifier() -> JwtVerifier {
    JwtVerifier::new(
        JwtConfig::new(ISS, &[AUD], &[JwtAlgorithm::Hs256]),
        KeySet::new()
            .with(VerificationKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap())
            .unwrap(),
    )
    .unwrap()
}

fn token(subject: &str, roles: &[&str], scopes: &[&str]) -> String {
    issuer()
        .issue(&IssueRequest {
            subject,
            roles,
            scopes,
            ttl: None,
        })
        .unwrap()
        .token
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

async fn whoami(principal: Principal) -> String {
    format!(
        "{}|{}",
        principal.subject,
        principal
            .roles
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(",")
    )
}

async fn ok() -> &'static str {
    "ok"
}

/// Two sibling modules with different rules, a public one, a module that declares nothing, and root routes.
fn app(source: TokenSource) -> App {
    let mut app = App::new();
    install(&mut app, verifier(), source).unwrap();
    app.register(
        Module::new("admin")
            .prefix("/admin")
            .on_request(require(Access::authenticated().any_role(&["admin"])))
            .get("/stats", ok)
            .post("/purge", ok),
    )
    .unwrap();
    app.register(
        Module::new("billing")
            .prefix("/billing")
            .on_request(require(
                Access::authenticated().all_roles(&["billing", "finance"]),
            ))
            .get("/invoices", ok),
    )
    .unwrap();
    app.register(
        Module::new("posts")
            .prefix("/posts")
            .on_request(require(
                Access::authenticated().all_scopes(&["posts:write"]),
            ))
            .post("/", ok),
    )
    .unwrap();
    app.register(
        Module::new("me")
            .prefix("/me")
            .on_request(require(Access::authenticated()))
            .get("/", whoami),
    )
    .unwrap();
    app.register(
        Module::new("open")
            .prefix("/open")
            .on_request(public())
            .get("/health", ok),
    )
    .unwrap();
    // This module declares no access rule at all.
    app.register(
        Module::new("forgotten")
            .prefix("/forgotten")
            .get("/secrets", ok),
    )
    .unwrap();
    app
}

async fn client(source: TokenSource) -> TestClient {
    TestClient::new(&app(source).build().await.unwrap())
}

fn problem(response: &TestResponse) -> serde_json::Value {
    serde_json::from_str(&response.text()).unwrap()
}

fn challenge(response: &TestResponse) -> &str {
    response.header("www-authenticate").unwrap_or("")
}

#[tokio::test]
async fn missing_malformed_and_invalid_credentials_are_401_with_a_bearer_challenge_and_no_detail() {
    let client = client(TokenSource::bearer()).await;
    let missing = client.get("/me").send().await.unwrap();
    assert_eq!(missing.status().as_u16(), 401);
    assert_eq!(challenge(&missing), "Bearer");
    assert_eq!(problem(&missing)["code"], "SWK-E110");

    for (label, header) in [
        ("empty token", "Bearer".to_owned()),
        ("empty token with space", "Bearer ".to_owned()),
        ("two tokens", "Bearer a.b.c d.e.f".to_owned()),
        ("token with quote", "Bearer \"a.b.c\"".to_owned()),
        ("token with comma", "Bearer a,b.c.d".to_owned()),
        ("tab separator", format!("Bearer\t{}", token("u", &[], &[]))),
        ("oversized", format!("Bearer {}", "a".repeat(9000))),
    ] {
        let response = client
            .get("/me")
            .header("authorization", &header)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), 401, "{label}");
        assert!(
            challenge(&response).starts_with("Bearer error=\"invalid_"),
            "{label}: {}",
            challenge(&response)
        );
    }
    // Two Authorization headers are ambiguous.
    let good = bearer(&token("u", &[], &[]));
    let two = client
        .get("/me")
        .header("authorization", &good)
        .header("authorization", &good)
        .send()
        .await
        .unwrap();
    assert_eq!(two.status().as_u16(), 401);
    assert_eq!(challenge(&two), "Bearer error=\"invalid_request\"");

    // A credential for another scheme is "no bearer credentials": the route answers with the plain challenge.
    let basic = client
        .get("/me")
        .header("authorization", "Basic dTpw")
        .send()
        .await
        .unwrap();
    assert_eq!(basic.status().as_u16(), 401);
    assert_eq!(challenge(&basic), "Bearer");
    // The scheme name is case-insensitive.
    for scheme in ["bearer", "BEARER", "Bearer"] {
        let r = client
            .get("/me")
            .header(
                "authorization",
                &format!("{scheme} {}", token("u1", &["r"], &[])),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200, "{scheme}");
    }
    // The token is not accepted from the query string.
    let query = client
        .get(&format!("/me?access_token={}", token("u", &[], &[])))
        .send()
        .await
        .unwrap();
    assert_eq!(query.status().as_u16(), 401);
}

#[tokio::test]
async fn invalid_tokens_never_reveal_why_and_never_fall_back_to_anonymous() {
    let client = client(TokenSource::bearer()).await;
    let expired = issuer()
        .issue_at(
            &IssueRequest {
                subject: "u",
                roles: &[],
                scopes: &[],
                ttl: None,
            },
            std::time::SystemTime::now() - Duration::from_secs(7200),
        )
        .unwrap()
        .token;
    let wrong_issuer = JwtIssuer::new(
        SigningKey::hmac("k1", JwtAlgorithm::Hs256, SECRET).unwrap(),
        "https://evil.test",
        &[AUD],
        Duration::from_secs(60),
        Duration::from_secs(60),
    )
    .unwrap()
    .issue(&IssueRequest {
        subject: "u",
        roles: &[],
        scopes: &[],
        ttl: None,
    })
    .unwrap()
    .token;
    let mut tampered = token("u", &["admin"], &[]);
    tampered.push('x');
    for (label, bad) in [
        ("expired", expired),
        ("issuer", wrong_issuer),
        ("tampered", tampered),
    ] {
        // On a protected route AND on a public one: presenting a bad credential is an error, never "anonymous".
        for path in ["/me", "/open/health", "/admin/stats", "/forgotten/secrets"] {
            let response = client
                .get(path)
                .header("authorization", &bearer(&bad))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status().as_u16(), 401, "{label} {path}");
            assert_eq!(
                challenge(&response),
                "Bearer error=\"invalid_token\"",
                "{label} {path}"
            );
            let body = response.text();
            for leak in [
                "expired",
                "issuer",
                "signature",
                "evil",
                "invalid_token",
                &bad,
            ] {
                assert!(
                    !body.contains(leak),
                    "{label}: the body leaks `{leak}`: {body}"
                );
            }
        }
    }
    // Without credentials the public route is reachable.
    assert_eq!(
        client
            .get("/open/health")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
}

#[tokio::test]
async fn rbac_is_default_deny_and_sibling_modules_are_isolated() {
    let client = client(TokenSource::bearer()).await;
    let admin = bearer(&token("alice", &["admin"], &[]));
    let biller = bearer(&token("bob", &["billing", "finance"], &["posts:write"]));
    let half_biller = bearer(&token("carol", &["billing"], &[]));
    let nobody = bearer(&token("dave", &[], &[]));

    let status = |path: &'static str, auth: Option<&String>, method: &'static str| {
        let client = client.clone();
        let auth = auth.cloned();
        async move {
            let mut request = client.request(method.parse().unwrap(), path);
            if let Some(auth) = auth {
                request = request.header("authorization", &auth);
            }
            request.send().await.unwrap().status().as_u16()
        }
    };
    // (path, method, caller, expected)
    let matrix: Vec<(&'static str, &'static str, Option<&String>, u16)> = vec![
        ("/admin/stats", "GET", Some(&admin), 200),
        ("/admin/purge", "POST", Some(&admin), 200),
        ("/admin/stats", "GET", Some(&biller), 403),
        ("/admin/stats", "GET", Some(&nobody), 403),
        ("/admin/stats", "GET", None, 401),
        // Sibling isolation: admin is not billing and billing is not admin.
        ("/billing/invoices", "GET", Some(&admin), 403),
        ("/billing/invoices", "GET", Some(&biller), 200),
        ("/billing/invoices", "GET", Some(&half_biller), 403), // all_roles: needs both
        ("/billing/invoices", "GET", None, 401),
        // Scopes.
        ("/posts", "POST", Some(&biller), 200),
        ("/posts", "POST", Some(&admin), 403),
        // Any authenticated caller.
        ("/me", "GET", Some(&nobody), 200),
        ("/me", "GET", None, 401),
        // Public.
        ("/open/health", "GET", None, 200),
        ("/open/health", "GET", Some(&nobody), 200),
        // Default deny: a module that declared nothing is closed to everyone, even admins.
        ("/forgotten/secrets", "GET", Some(&admin), 403),
        ("/forgotten/secrets", "GET", None, 403),
    ];
    for (path, method, caller, expected) in matrix {
        let got = status(path, caller, method).await;
        assert_eq!(
            got,
            expected,
            "{method} {path} as {}",
            caller.map_or("anonymous", |_| "a token")
        );
    }

    // A 403 does not say what was missing.
    let denied = client
        .get("/admin/stats")
        .header("authorization", &biller)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status().as_u16(), 403);
    assert!(!denied.text().contains("admin"), "{}", denied.text());
    assert_eq!(problem(&denied)["code"], "SWK-E111");
    // Authorization happens before the body is read or parsed.
    let early = client
        .post("/admin/purge")
        .header("authorization", &nobody)
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(early.status().as_u16(), 403);
    // Unknown paths and wrong methods stay 404/405 (nothing to protect, nothing to leak).
    assert_eq!(
        client
            .get("/nowhere")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        client
            .request("PUT".parse().unwrap(), "/admin/stats")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        405
    );
}

#[tokio::test]
async fn the_principal_extractor_gives_handlers_the_verified_identity() {
    let client = client(TokenSource::bearer()).await;
    let response = client
        .get("/me")
        .header(
            "authorization",
            &bearer(&token("erin", &["editor", "viewer"], &[])),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.text(), "erin|editor,viewer");
    // A handler that asks for a Principal on a route without hooks answers 401, never runs anonymously.
    let mut app = App::new();
    app.get("/solo", whoami).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let response = client.get("/solo").send().await.unwrap();
    assert_eq!(response.status().as_u16(), 401);
}

#[tokio::test]
async fn a_token_cookie_is_accepted_only_when_configured_and_duplicates_are_refused() {
    let t = token("cookie-user", &[], &[]);
    let bearer_only = client(TokenSource::bearer()).await;
    let r = bearer_only
        .get("/me")
        .header("cookie", &format!("sid={t}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status().as_u16(),
        401,
        "cookies are ignored unless configured"
    );

    let with_cookie = client(TokenSource::bearer_or_cookie("sid").unwrap()).await;
    for cookie in [
        format!("sid={t}"),
        format!("theme=dark; sid={t}; lang=tr"),
        format!("sid=\"{t}\""),
    ] {
        let r = with_cookie
            .get("/me")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200, "{cookie}");
        assert!(r.text().starts_with("cookie-user"));
    }
    let twice = with_cookie
        .get("/me")
        .header("cookie", &format!("sid={t}; sid={t}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        twice.status().as_u16(),
        401,
        "the same cookie twice is ambiguous"
    );
    let wrong_name = with_cookie
        .get("/me")
        .header("cookie", &format!("sid2={t}"))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_name.status().as_u16(), 401);
    // The bearer header wins over a cookie.
    let both = with_cookie
        .get("/me")
        .header("authorization", &bearer(&token("header-user", &[], &[])))
        .header("cookie", &format!("sid={t}"))
        .send()
        .await
        .unwrap();
    assert!(both.text().starts_with("header-user"));
    assert!(TokenSource::bearer_or_cookie("bad name;").is_err());
}

// ---------------------------------------------------------------------------------------------
// CORS
// ---------------------------------------------------------------------------------------------

const APP_ORIGIN: &str = "https://app.example.com";

async fn cors_client(config: CorsConfig) -> TestClient {
    let mut app = App::new();
    app.get("/data", ok).unwrap(); // a GET-only route: the preflight must still be answered
    app.outer_layer(CorsLayer::new(config).unwrap());
    TestClient::new(&app.build().await.unwrap())
}

fn allowing(origins: &[&str]) -> CorsConfig {
    CorsConfig {
        allowed_origins: origins.iter().map(|o| (*o).to_owned()).collect(),
        allowed_methods: vec!["GET".into(), "POST".into()],
        allowed_headers: vec!["Content-Type".into(), "X-Trace".into()],
        expose_headers: vec!["X-Request-Id".into()],
        ..CorsConfig::default()
    }
}

fn vary(response: &TestResponse) -> String {
    response
        .headers()
        .get_all("vary")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>()
        .join(", ")
}

#[tokio::test]
async fn cors_is_default_deny() {
    let client = cors_client(CorsConfig::default()).await;
    let preflight = client
        .options("/data")
        .header("origin", "https://evil.test")
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status().as_u16(), 403);
    assert!(preflight.header("access-control-allow-origin").is_none());
    let simple = client
        .get("/data")
        .header("origin", "https://evil.test")
        .send()
        .await
        .unwrap();
    assert_eq!(
        simple.status().as_u16(),
        200,
        "the server still answers; the browser withholds the response"
    );
    assert!(simple.header("access-control-allow-origin").is_none());
    assert!(vary(&simple).contains("Origin"));
}

#[tokio::test]
async fn cors_preflight_is_answered_exactly_and_only_for_allowed_requests() {
    let mut config = allowing(&[APP_ORIGIN, "http://localhost:3000"]);
    config.allow_credentials = true;
    config.max_age_secs = 120;
    let client = cors_client(config).await;
    let preflight = |origin: &str, method: &str, headers: Option<&str>| {
        let mut request = client
            .options("/data")
            .header("origin", origin)
            .header("access-control-request-method", method);
        if let Some(headers) = headers {
            request = request.header("access-control-request-headers", headers);
        }
        request.send()
    };

    let ok = preflight(APP_ORIGIN, "POST", Some("content-type, x-trace"))
        .await
        .unwrap();
    assert_eq!(ok.status().as_u16(), 204);
    assert_eq!(
        ok.header("access-control-allow-origin"),
        Some(APP_ORIGIN),
        "the exact origin, never `*` with credentials"
    );
    assert_eq!(ok.header("access-control-allow-credentials"), Some("true"));
    assert_eq!(ok.header("access-control-allow-methods"), Some("GET, POST"));
    assert_eq!(
        ok.header("access-control-allow-headers"),
        Some("content-type, x-trace")
    );
    assert_eq!(ok.header("access-control-max-age"), Some("120"));
    for expected in [
        "Origin",
        "Access-Control-Request-Method",
        "Access-Control-Request-Headers",
    ] {
        assert!(vary(&ok).contains(expected), "{}", vary(&ok));
    }
    assert!(ok.text().is_empty());
    // Also for a path that does not exist: the edge answers, the app is never consulted.
    let unknown = client
        .options("/nowhere")
        .header("origin", APP_ORIGIN)
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status().as_u16(), 204);
    assert!(
        preflight("http://localhost:3000", "GET", None)
            .await
            .unwrap()
            .header("access-control-allow-origin")
            == Some("http://localhost:3000")
    );

    // Everything else is refused, with no CORS headers.
    for (label, origin, method, headers) in [
        ("other origin", "https://evil.test", "GET", None),
        ("scheme differs", "http://app.example.com", "GET", None),
        ("port differs", "https://app.example.com:8443", "GET", None),
        ("subdomain", "https://sub.app.example.com", "GET", None),
        (
            "suffix trick",
            "https://app.example.com.evil.test",
            "GET",
            None,
        ),
        ("trailing slash", "https://app.example.com/", "GET", None),
        ("null origin", "null", "GET", None),
        ("method not allowed", APP_ORIGIN, "DELETE", None),
        ("lowercase method not allowed", APP_ORIGIN, "delete", None),
        (
            "header not allowed",
            APP_ORIGIN,
            "POST",
            Some("authorization"),
        ),
        (
            "one header not allowed",
            APP_ORIGIN,
            "POST",
            Some("content-type, x-secret"),
        ),
    ] {
        let response = preflight(origin, method, headers).await.unwrap();
        assert_eq!(response.status().as_u16(), 403, "{label}");
        assert!(
            response.header("access-control-allow-origin").is_none(),
            "{label}"
        );
        assert!(
            response.header("access-control-allow-methods").is_none(),
            "{label}"
        );
    }
    // Origin matching ignores case of the host (origins are case-insensitive).
    assert_eq!(
        preflight("HTTPS://APP.EXAMPLE.COM", "GET", None)
            .await
            .unwrap()
            .status()
            .as_u16(),
        204
    );
}

#[tokio::test]
async fn cors_headers_on_actual_responses() {
    let mut config = allowing(&[APP_ORIGIN]);
    config.allow_credentials = true;
    let client = cors_client(config).await;
    let allowed = client
        .get("/data")
        .header("origin", APP_ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status().as_u16(), 200);
    assert_eq!(
        allowed.header("access-control-allow-origin"),
        Some(APP_ORIGIN)
    );
    assert_eq!(
        allowed.header("access-control-allow-credentials"),
        Some("true")
    );
    assert_eq!(
        allowed.header("access-control-expose-headers"),
        Some("X-Request-Id")
    );
    assert!(vary(&allowed).contains("Origin"));
    // Errors from the app are decorated too (the browser must be able to read a 404/405).
    let missing = client
        .get("/nowhere")
        .header("origin", APP_ORIGIN)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status().as_u16(), 404);
    assert_eq!(
        missing.header("access-control-allow-origin"),
        Some(APP_ORIGIN)
    );
    // A disallowed origin gets no CORS headers; a request without Origin is untouched except Vary.
    let denied = client
        .get("/data")
        .header("origin", "https://evil.test")
        .send()
        .await
        .unwrap();
    assert!(denied.header("access-control-allow-origin").is_none());
    assert!(denied.header("access-control-allow-credentials").is_none());
    let plain = client.get("/data").send().await.unwrap();
    assert_eq!(plain.status().as_u16(), 200);
    assert!(plain.header("access-control-allow-origin").is_none());
    assert!(vary(&plain).contains("Origin"), "caches must key on Origin");
}

#[tokio::test]
async fn cors_wildcard_is_only_for_credential_free_apis() {
    type Tweak = Box<dyn Fn(&mut CorsConfig)>;

    let client = cors_client(CorsConfig {
        allowed_origins: vec!["*".into()],
        ..allowing(&[])
    })
    .await;
    let response = client
        .get("/data")
        .header("origin", "https://anything.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.header("access-control-allow-origin"), Some("*"));
    assert!(
        response
            .header("access-control-allow-credentials")
            .is_none()
    );

    let cases: Vec<(&str, Tweak)> = vec![
        (
            "cors.allow_credentials",
            Box::new(|c| {
                c.allowed_origins = vec!["*".into()];
                c.allow_credentials = true;
            }),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["*".into(), APP_ORIGIN.into()]),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["app.example.com".into()]),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["https://app.example.com/path".into()]),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["ftp://app.example.com".into()]),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["https://user@app.example.com".into()]),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["https://app.example.com:port".into()]),
        ),
        (
            "cors.allowed_origins",
            Box::new(|c| c.allowed_origins = vec!["null".into()]),
        ),
        (
            "cors.allowed_methods",
            Box::new(|c| c.allowed_methods = vec!["TRACE".into()]),
        ),
        (
            "cors.allowed_methods",
            Box::new(|c| c.allowed_methods.clear()),
        ),
        (
            "cors.allowed_headers",
            Box::new(|c| c.allowed_headers = vec!["*".into()]),
        ),
        (
            "cors.allowed_headers",
            Box::new(|c| c.allowed_headers = vec!["bad header".into()]),
        ),
        (
            "cors.expose_headers",
            Box::new(|c| c.expose_headers = vec!["*".into()]),
        ),
        ("cors.max_age_secs", Box::new(|c| c.max_age_secs = 86_401)),
    ];
    for (path, tweak) in cases {
        let mut config = allowing(&[APP_ORIGIN]);
        tweak(&mut config);
        let error = config.validate().unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{path}");
        assert!(
            error.issues().iter().any(|i| i.path == path),
            "{path}: {:?}",
            error.issues()
        );
        assert!(CorsLayer::new(config).is_err());
    }
    assert!(serde_json::from_str::<CorsConfig>(r#"{"allowed_origin":["x"]}"#).is_err());
    assert!(
        CorsConfig::default().allowed_origins.is_empty(),
        "default is deny-all"
    );
}

// ---------------------------------------------------------------------------------------------
// Trusted proxies
// ---------------------------------------------------------------------------------------------

async fn ip(ctx: Context) -> Result<String> {
    let info = ctx
        .extensions()
        .get::<ClientInfo>()
        .copied()
        .ok_or_else(|| AppError::internal("no ClientInfo"))?;
    let forwarded = ctx
        .headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    let proto = ctx
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-");
    Ok(format!(
        "{}|{}|{}|{}|xff={forwarded}|xfp={proto}",
        info.ip, info.peer, info.secure, info.via_proxy
    ))
}

async fn proxy_client(trusted: &[&str]) -> TestClient {
    let mut app = App::new();
    app.get("/ip", ip).unwrap();
    app.get(
        "/typed",
        |info: ClientInfo| async move { info.ip.to_string() },
    )
    .unwrap();
    app.outer_layer(ProxyLayer::new(TrustedProxies::parse(trusted).unwrap()));
    TestClient::new(&app.build().await.unwrap())
}

async fn resolve(client: &TestClient, peer: &str, headers: &[(&str, &str)]) -> String {
    let mut request = client.get("/ip").peer(peer);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    request.send().await.unwrap().text()
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one scenario sweeping trusted and untrusted peers against a single running app"
)]
async fn forwarded_headers_are_believed_only_from_trusted_proxies_and_stripped_otherwise() {
    let client = proxy_client(&["10.0.0.0/8", "192.168.1.1", "2001:db8::/32"]).await;

    // Trusted proxy, one hop.
    assert_eq!(
        resolve(
            &client,
            "10.1.2.3:5000",
            &[("x-forwarded-for", "203.0.113.7")]
        )
        .await,
        "203.0.113.7|10.1.2.3|false|true|xff=203.0.113.7|xfp=-"
    );
    // Rightmost-untrusted: a client-supplied leftmost value cannot choose the identity.
    assert_eq!(
        resolve(
            &client,
            "10.1.2.3:5000",
            &[("x-forwarded-for", "1.2.3.4, 203.0.113.7")]
        )
        .await
        .split('|')
        .next()
        .unwrap(),
        "203.0.113.7"
    );
    // Chain of trusted proxies (hops of the proxy tier are skipped).
    assert_eq!(
        resolve(
            &client,
            "10.1.2.3:5000",
            &[("x-forwarded-for", "203.0.113.7, 10.9.9.9, 192.168.1.1")]
        )
        .await
        .split('|')
        .next()
        .unwrap(),
        "203.0.113.7"
    );
    // Several header lines are one list, in order.
    assert_eq!(
        resolve(
            &client,
            "10.1.2.3:5000",
            &[
                ("x-forwarded-for", "1.2.3.4"),
                ("x-forwarded-for", "203.0.113.7")
            ]
        )
        .await
        .split('|')
        .next()
        .unwrap(),
        "203.0.113.7"
    );
    // Ports and IPv6 forms.
    for (value, expected) in [
        ("203.0.113.7:4711", "203.0.113.7"),
        ("[2001:db9::1]:4711", "2001:db9::1"),
        ("2001:db9::2", "2001:db9::2"),
    ] {
        assert_eq!(
            resolve(&client, "10.1.2.3:1", &[("x-forwarded-for", value)])
                .await
                .split('|')
                .next()
                .unwrap(),
            expected
        );
    }
    // Every hop trusted: the leftmost (the original caller as far as the proxies know).
    assert_eq!(
        resolve(
            &client,
            "10.1.2.3:5000",
            &[("x-forwarded-for", "10.9.9.9, 10.8.8.8")]
        )
        .await
        .split('|')
        .next()
        .unwrap(),
        "10.9.9.9"
    );
    // No header from a trusted proxy: the proxy itself is the client.
    assert_eq!(
        resolve(&client, "10.1.2.3:5000", &[]).await,
        "10.1.2.3|10.1.2.3|false|false|xff=-|xfp=-"
    );
    // IPv4-mapped IPv6 peer and an IPv6 proxy range.
    assert_eq!(
        resolve(
            &client,
            "[::ffff:10.1.2.3]:5000",
            &[("x-forwarded-for", "203.0.113.7")]
        )
        .await
        .split('|')
        .next()
        .unwrap(),
        "203.0.113.7"
    );
    assert_eq!(
        resolve(
            &client,
            "[2001:db8::5]:5000",
            &[("x-forwarded-for", "203.0.113.7")]
        )
        .await
        .split('|')
        .next()
        .unwrap(),
        "203.0.113.7"
    );

    // Untrusted peer: the header is ignored AND removed, so no later code can be fooled.
    for peer in [
        "198.51.100.5:4000",
        "11.0.0.1:1",
        "192.168.1.2:1",
        "[2001:db9::1]:1",
    ] {
        let result = resolve(
            &client,
            peer,
            &[
                ("x-forwarded-for", "1.2.3.4"),
                ("x-forwarded-proto", "https"),
                ("x-forwarded-host", "evil"),
                ("x-real-ip", "9.9.9.9"),
                ("forwarded", "for=1.2.3.4"),
            ],
        )
        .await;
        let parts: Vec<&str> = result.split('|').collect();
        assert_eq!(parts[0], parts[1], "{peer}: the client is the peer");
        assert_eq!(
            &parts[2..],
            ["false", "false", "xff=-", "xfp=-"],
            "{peer}: {result}"
        );
    }
}

#[tokio::test]
async fn untrustworthy_forwarding_headers_fall_back_to_the_peer() {
    let client = proxy_client(&["10.0.0.0/8"]).await;
    let many = (1..=40)
        .map(|i| format!("203.0.113.{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let huge = "203.0.113.7, ".repeat(300);
    for (label, value) in [
        ("garbage", "not-an-ip".to_owned()),
        (
            "garbage after a good hop",
            "not-an-ip, 203.0.113.7".to_owned(),
        ),
        ("empty element", "203.0.113.7,, 10.1.1.1".to_owned()),
        ("too many hops", many),
        ("oversized header", huge),
        ("injection attempt", "203.0.113.7\u{1}".to_owned()),
        ("hostname", "client.example.com".to_owned()),
        ("out of range octet", "300.1.1.1".to_owned()),
    ] {
        let mut request = client.get("/ip").peer("10.1.2.3:5");
        if value
            .bytes()
            .all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
        {
            request = request.header("x-forwarded-for", &value);
        } else {
            continue; // not even representable as a header value
        }
        let result = request.send().await.unwrap().text();
        assert!(
            result.starts_with("10.1.2.3|10.1.2.3|false|false"),
            "{label}: {result}"
        );
    }
}

#[tokio::test]
async fn forwarded_proto_is_trusted_only_from_trusted_proxies() {
    let client = proxy_client(&["10.0.0.0/8"]).await;
    let secure = |result: &str| result.split('|').nth(2).unwrap().to_owned();
    assert_eq!(
        secure(&resolve(&client, "10.0.0.1:1", &[("x-forwarded-proto", "https")]).await),
        "true"
    );
    assert_eq!(
        secure(&resolve(&client, "10.0.0.1:1", &[("x-forwarded-proto", "HTTPS")]).await),
        "true"
    );
    assert_eq!(
        secure(&resolve(&client, "10.0.0.1:1", &[("x-forwarded-proto", "http")]).await),
        "false"
    );
    assert_eq!(
        secure(&resolve(&client, "10.0.0.1:1", &[("x-forwarded-proto", "ftp")]).await),
        "false"
    );
    assert_eq!(secure(&resolve(&client, "10.0.0.1:1", &[]).await), "false");
    assert_eq!(
        secure(&resolve(&client, "198.51.100.5:1", &[("x-forwarded-proto", "https")]).await),
        "false"
    );
}

#[tokio::test]
async fn an_empty_proxy_list_trusts_nobody_and_entries_are_validated() {
    let client = proxy_client(&[]).await;
    let result = resolve(&client, "127.0.0.1:1", &[("x-forwarded-for", "1.2.3.4")]).await;
    assert!(
        result.starts_with("127.0.0.1|127.0.0.1|false|false"),
        "{result}"
    );
    assert!(!TrustedProxies::none().trusts("127.0.0.1".parse().unwrap()));
    for bad in [
        "10.0.0.0/33",
        "abc",
        "10.0.0.0/",
        "/8",
        "2001:db8::/129",
        "10.0.0.256",
        "10.0.0.0/8/8",
        "",
    ] {
        assert!(
            TrustedProxies::parse(&[bad]).is_err(),
            "{bad:?} must be rejected"
        );
    }
    // A /0 range trusts every peer, which makes X-Forwarded-For fully client-controlled: refused.
    for everyone in ["0.0.0.0/0", "::/0", "10.0.0.0/0"] {
        assert!(
            TrustedProxies::parse(&["10.0.0.0/8", everyone]).is_err(),
            "{everyone:?} must be rejected"
        );
    }
    assert!(TrustedProxies::parse(&["0.0.0.0/1"]).is_ok());
    assert!(
        !TrustedProxies::parse(&["10.0.0.0/8"])
            .unwrap()
            .trusts("11.0.0.1".parse().unwrap())
    );
    // Without the layer the extractor reports a misconfiguration instead of guessing.
    let mut app = App::new();
    app.get(
        "/typed",
        |info: ClientInfo| async move { info.ip.to_string() },
    )
    .unwrap();
    let bare = TestClient::new(&app.build().await.unwrap());
    assert_eq!(
        bare.get("/typed").send().await.unwrap().status().as_u16(),
        500
    );
    assert_eq!(
        client
            .get("/typed")
            .peer("1.2.3.4:5")
            .send()
            .await
            .unwrap()
            .text(),
        "1.2.3.4"
    );
}

#[tokio::test]
async fn over_a_real_socket_the_loopback_peer_is_the_trusted_proxy() {
    let mut app = App::new();
    app.get("/ip", ip).unwrap();
    app.outer_layer(ProxyLayer::new(
        TrustedProxies::parse(&["127.0.0.1"]).unwrap(),
    ));
    let server = TestServer::start(app).await.unwrap();
    let response = server
        .get("/ip")
        .header("x-forwarded-for", "203.0.113.50")
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert!(
        response
            .text()
            .starts_with("203.0.113.50|127.0.0.1|true|true"),
        "{}",
        response.text()
    );

    let mut app = App::new();
    app.get("/ip", ip).unwrap();
    app.outer_layer(ProxyLayer::new(TrustedProxies::none()));
    let server = TestServer::start(app).await.unwrap();
    let response = server
        .get("/ip")
        .header("x-forwarded-for", "203.0.113.50")
        .send()
        .await
        .unwrap();
    assert!(
        response
            .text()
            .starts_with("127.0.0.1|127.0.0.1|false|false|xff=-"),
        "{}",
        response.text()
    );
}

// ---------------------------------------------------------------------------------------------
// CSRF and cookies
// ---------------------------------------------------------------------------------------------

async fn csrf_client(config: CsrfConfig) -> TestClient {
    let mut app = App::new();
    app.get("/form", ok).unwrap();
    app.post("/transfer", ok).unwrap();
    app.delete("/account", ok).unwrap();
    app.outer_layer(CsrfLayer::new(config).unwrap());
    TestClient::new(&app.build().await.unwrap())
}

#[tokio::test]
async fn csrf_blocks_cross_site_unsafe_requests_that_carry_cookies() {
    let client = csrf_client(CsrfConfig {
        allowed_origins: vec!["https://partner.example.org".into()],
        ..CsrfConfig::default()
    })
    .await;
    let post = |headers: &[(&str, &str)]| {
        let mut request = client
            .post("/transfer")
            .header("host", "app.example.com")
            .header("cookie", "sid=abc");
        for (n, v) in headers {
            request = request.header(n, v);
        }
        request.send()
    };
    let status = |r: TestResponse| r.status().as_u16();

    // Same-origin (Origin host == Host): allowed, in any case.
    assert_eq!(
        status(
            post(&[("origin", "https://app.example.com")])
                .await
                .unwrap()
        ),
        200
    );
    assert_eq!(
        status(
            post(&[("origin", "HTTPS://APP.EXAMPLE.COM")])
                .await
                .unwrap()
        ),
        200
    );
    // Referer is the fallback when Origin is absent.
    assert_eq!(
        status(
            post(&[("referer", "https://app.example.com/settings?x=1")])
                .await
                .unwrap()
        ),
        200
    );
    // Explicitly allowed partner origin.
    assert_eq!(
        status(
            post(&[("origin", "https://partner.example.org")])
                .await
                .unwrap()
        ),
        200
    );
    // Everything else is refused.
    for (label, headers) in [
        ("cross-site origin", vec![("origin", "https://evil.test")]),
        ("null origin", vec![("origin", "null")]),
        (
            "lookalike host",
            vec![("origin", "https://app.example.com.evil.test")],
        ),
        (
            "sibling subdomain",
            vec![("origin", "https://other.example.com")],
        ),
        (
            "different port",
            vec![("origin", "https://app.example.com:8443")],
        ),
        (
            "cross-site referer",
            vec![("referer", "https://evil.test/page")],
        ),
        (
            "referer lookalike",
            vec![("referer", "https://app.example.com.evil.test/")],
        ),
        ("no origin, no referer", vec![]),
        ("garbage origin", vec![("origin", "app.example.com")]),
        (
            "origin wins over a friendly referer",
            vec![
                ("origin", "https://evil.test"),
                ("referer", "https://app.example.com/"),
            ],
        ),
    ] {
        let response = post(&headers).await.unwrap();
        assert_eq!(response.status().as_u16(), 403, "{label}");
        assert_eq!(problem(&response)["code"], "SWK-E111", "{label}");
        assert!(response.header("x-request-id").is_some());
    }
    // Every unsafe method is covered.
    let delete = client
        .delete("/account")
        .header("host", "app.example.com")
        .header("cookie", "sid=abc")
        .header("origin", "https://evil.test")
        .send()
        .await
        .unwrap();
    assert_eq!(delete.status().as_u16(), 403);
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one scenario sweeping a request matrix (method x Fetch Metadata headers) against a single running app"
)]
async fn csrf_honours_fetch_metadata_and_leaves_safe_methods_and_token_clients_alone() {
    let client = csrf_client(CsrfConfig::default()).await;
    let post = |headers: &[(&str, &str)], cookie: bool| {
        let mut request = client.post("/transfer").header("host", "app.example.com");
        if cookie {
            request = request.header("cookie", "sid=abc");
        }
        for (n, v) in headers {
            request = request.header(n, v);
        }
        request.send()
    };
    // Browsers that send Sec-Fetch-Site: cross-site is refused even with a friendly-looking Origin; same-site too by default.
    for site in ["cross-site", "same-site", "Cross-Site"] {
        let r = post(
            &[
                ("sec-fetch-site", site),
                ("origin", "https://app.example.com"),
            ],
            true,
        )
        .await
        .unwrap();
        assert_eq!(r.status().as_u16(), 403, "{site}");
    }
    for site in ["same-origin", "none"] {
        assert_eq!(
            post(&[("sec-fetch-site", site)], true)
                .await
                .unwrap()
                .status()
                .as_u16(),
            200,
            "{site}"
        );
    }
    // Safe methods are never blocked, whatever the origin.
    let get = client
        .get("/form")
        .header("cookie", "sid=abc")
        .header("origin", "https://evil.test")
        .send()
        .await
        .unwrap();
    assert_eq!(get.status().as_u16(), 200);
    assert_eq!(
        client
            .options("/form")
            .header("cookie", "sid=abc")
            .header("origin", "https://evil.test")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        204
    );
    // A request without cookies (a bearer-token API client) is not exposed to CSRF.
    assert_eq!(
        post(&[("origin", "https://evil.test")], false)
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(post(&[], false).await.unwrap().status().as_u16(), 200);

    // The knobs: same-site allowed; cookie-less requests checked too.
    let lenient = csrf_client(CsrfConfig {
        allow_same_site: true,
        ..CsrfConfig::default()
    })
    .await;
    let r = lenient
        .post("/transfer")
        .header("cookie", "a=b")
        .header("sec-fetch-site", "same-site")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let strict = csrf_client(CsrfConfig {
        only_with_cookies: false,
        ..CsrfConfig::default()
    })
    .await;
    assert_eq!(
        strict
            .post("/transfer")
            .header("host", "app.example.com")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        strict
            .post("/transfer")
            .header("host", "app.example.com")
            .header("origin", "https://app.example.com")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    // A listed origin may be cross-site per Fetch Metadata.
    let partner = csrf_client(CsrfConfig {
        allowed_origins: vec!["https://partner.example.org".into()],
        ..CsrfConfig::default()
    })
    .await;
    let r = partner
        .post("/transfer")
        .header("cookie", "a=b")
        .header("sec-fetch-site", "cross-site")
        .header("origin", "https://partner.example.org")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);

    for bad in [
        "partner.example.org",
        "https://partner.example.org/",
        "ftp://x",
        "https://u@x.test",
        "https://",
    ] {
        assert!(
            CsrfLayer::new(CsrfConfig {
                allowed_origins: vec![bad.into()],
                ..CsrfConfig::default()
            })
            .is_err(),
            "{bad}"
        );
    }
    assert!(serde_json::from_str::<CsrfConfig>(r#"{"origins":[]}"#).is_err());
}

#[tokio::test]
async fn cookie_auth_with_csrf_protection_end_to_end() {
    let mut app = app(TokenSource::bearer_or_cookie("__Host-sid").unwrap());
    app.outer_layer(CsrfLayer::new(CsrfConfig::default()).unwrap());
    let client = TestClient::new(&app.build().await.unwrap());
    let cookie = format!("__Host-sid={}", token("zoe", &["admin"], &[]));
    // A cross-site form post that rides the victim's cookie is stopped before it reaches the route...
    let forged = client
        .post("/admin/purge")
        .header("host", "app.example.com")
        .header("cookie", &cookie)
        .header("origin", "https://evil.test")
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status().as_u16(), 403);
    // ... while the real front end works.
    let real = client
        .post("/admin/purge")
        .header("host", "app.example.com")
        .header("cookie", &cookie)
        .header("origin", "https://app.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(real.status().as_u16(), 200);
    // The same call with a bearer header (no cookie) needs no Origin at all.
    let api = client
        .post("/admin/purge")
        .header("authorization", &bearer(&token("zoe", &["admin"], &[])))
        .send()
        .await
        .unwrap();
    assert_eq!(api.status().as_u16(), 200);
}

#[test]
fn set_cookie_defaults_are_safe_and_unsafe_combinations_are_refused() {
    let value = |c: SetCookie| c.header_value().map(|v| v.to_str().unwrap().to_owned());
    assert_eq!(
        value(SetCookie::new("sid", "abc123").max_age(Duration::from_secs(3600))).unwrap(),
        "sid=abc123; Path=/; Max-Age=3600; Secure; HttpOnly; SameSite=Lax"
    );
    assert_eq!(
        value(SetCookie::new("__Host-sid", "t").same_site(SameSite::Strict)).unwrap(),
        "__Host-sid=t; Path=/; Secure; HttpOnly; SameSite=Strict"
    );
    assert!(
        value(SetCookie::new("pref", "x").script_readable().path("/app"))
            .unwrap()
            .ends_with("Path=/app; Secure; SameSite=Lax")
    );
    assert!(
        !value(SetCookie::new("dev", "x").insecure_for_local_development())
            .unwrap()
            .contains("Secure")
    );
    for (label, cookie) in [
        (
            "CRLF injection in the value",
            SetCookie::new("sid", "a\r\nSet-Cookie: x=y"),
        ),
        (
            "semicolon in the value",
            SetCookie::new("sid", "a; Domain=evil.test"),
        ),
        ("space in the name", SetCookie::new("my sid", "a")),
        ("empty name", SetCookie::new("", "a")),
        ("comma in the value", SetCookie::new("sid", "a,b")),
        ("quote in the value", SetCookie::new("sid", "a\"b")),
        (
            "path injection",
            SetCookie::new("sid", "a").path("/; Domain=evil.test"),
        ),
        ("relative path", SetCookie::new("sid", "a").path("app")),
        (
            "SameSite=None without Secure",
            SetCookie::new("sid", "a")
                .same_site(SameSite::None)
                .insecure_for_local_development(),
        ),
        (
            "__Host- without Secure",
            SetCookie::new("__Host-sid", "a").insecure_for_local_development(),
        ),
        (
            "__Secure- without Secure",
            SetCookie::new("__Secure-sid", "a").insecure_for_local_development(),
        ),
        (
            "__Host- with a path",
            SetCookie::new("__Host-sid", "a").path("/app"),
        ),
    ] {
        assert_eq!(value(cookie).unwrap_err().code(), "SWK-E004", "{label}");
    }
    assert!(
        value(SetCookie::new("sid", "a").same_site(SameSite::None))
            .unwrap()
            .ends_with("SameSite=None")
    );
}

#[tokio::test]
async fn a_hook_that_is_not_ours_cannot_forge_a_principal_through_headers() {
    // Defence in depth: nothing in the request headers (X-User, X-Roles, ...) is ever read as identity.
    let client = client(TokenSource::bearer()).await;
    let response = client
        .get("/admin/stats")
        .header("x-user", "root")
        .header("x-roles", "admin")
        .header("x-principal", "admin")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
    // And a user-supplied hook after ours still sees only what the verifier stored.
    let mut app = App::new();
    install(&mut app, verifier(), TokenSource::bearer()).unwrap();
    app.register(
        Module::new("probe")
            .prefix("/probe")
            .on_request(public())
            .on_request(|req: HookRequest| {
                let has = req.extensions().get::<Principal>().is_some();
                std::future::ready(if has {
                    Err(AppError::conflict("principal present"))
                } else {
                    req.proceed()
                })
            })
            .get("/", ok),
    )
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(
        client
            .get("/probe")
            .header("x-user", "root")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    let with = client
        .get("/probe")
        .header("authorization", &bearer(&token("u", &[], &[])))
        .send()
        .await
        .unwrap();
    assert_eq!(with.status().as_u16(), 409);
}

fn principal(roles: &[&str], scopes: &[&str]) -> Principal {
    let mut principal = Principal::new("u1");
    principal.roles = roles.iter().map(|r| (*r).to_owned()).collect();
    principal.scopes = scopes.iter().map(|s| (*s).to_owned()).collect();
    principal
}

#[test]
fn an_empty_any_list_denies_and_repeated_calls_accumulate() {
    let caller = principal(&["editor"], &["posts:read"]);
    // An empty "any of" list can never be satisfied: it must not mean "any authenticated caller".
    assert!(!Access::authenticated().any_role(&[]).allows(&caller));
    assert!(!Access::authenticated().any_scope(&[]).allows(&caller));
    assert!(Access::authenticated().allows(&caller));
    // Repeated calls add to the earlier list (union) instead of replacing it.
    let either = Access::authenticated()
        .any_role(&["admin"])
        .any_role(&["editor"]);
    assert!(either.allows(&caller));
    assert!(either.allows(&principal(&["admin"], &[])));
    assert!(!either.allows(&principal(&["viewer"], &[])));
    let both = Access::authenticated()
        .all_scopes(&["posts:read"])
        .all_scopes(&["posts:write"]);
    assert!(!both.allows(&caller));
    assert!(both.allows(&principal(&[], &["posts:read", "posts:write"])));
    // An empty call adds nothing and does not drop what was already required.
    let kept = Access::authenticated().any_role(&["admin"]).any_role(&[]);
    assert!(!kept.allows(&caller));
}

/// Regression guard: deny-by-default relies on `install()` registering `on_request` and `pre_parsing` hooks, which
/// keep requests off the HTTP/1 fast paths in the core. Real sockets take those paths, so this goes over one.
#[tokio::test]
async fn deny_by_default_and_require_hold_on_the_http1_fast_path_over_a_real_socket() {
    let server = TestServer::start(app(TokenSource::bearer())).await.unwrap();
    let get = |path: &str, token: Option<&str>| {
        let request = server.get(path);
        match token {
            Some(token) => request.header("authorization", &bearer(token)),
            None => request,
        }
    };
    let member = token("u1", &["member"], &[]);
    let admin = token("u2", &["admin"], &[]);
    // A route that declares nothing is refused even for a valid token.
    assert_eq!(
        get("/forgotten/secrets", Some(&admin))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        get("/forgotten/secrets", None)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    // `require` still demands a verified principal and the role.
    assert_eq!(
        get("/admin/stats", None)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        get("/admin/stats", Some(&member))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        get("/admin/stats", Some(&admin))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        get("/open/health", None)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
}
