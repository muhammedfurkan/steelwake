//! Startup-time validation: everything here must fail before the app can listen.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use steelwake_core::prelude::*;

async fn noop() -> &'static str {
    "ok"
}

struct Db;

async fn needs_db(Service(_db): Service<Db>) -> &'static str {
    "ok"
}

#[test]
fn invalid_patterns_fail_at_registration_with_stable_code() {
    for bad in [
        "",
        "no-slash",
        "/a//b",
        "/{id",
        "/{1id}",
        "/{id}/{id}",
        "/{*rest}/more",
        "/a b",
        "/a%2fb",
        "/{*rest}/",
    ] {
        let mut app = App::new();
        let err = app.get(bad, noop).unwrap_err();
        assert_eq!(err.code(), "SWK-E001", "{bad:?}");
    }
}

#[test]
fn duplicate_method_and_path_is_rejected_not_overwritten() {
    let mut app = App::new();
    app.get("/x", noop).unwrap();
    let err = app.get("/x", noop).unwrap_err();
    assert_eq!(err.code(), "SWK-E002");
    // A different method on the same path is fine.
    app.post("/x", noop).unwrap();
}

#[tokio::test]
async fn ambiguous_patterns_fail_at_build() {
    let mut app = App::new();
    app.get("/a/{x}", noop).unwrap();
    app.get("/a/{y}", noop).unwrap();
    let err = app.build().await.unwrap_err();
    assert_eq!(err.code(), "SWK-E003");
    assert!(err.detail().contains("/a/{y}"));
}

#[tokio::test]
async fn static_param_and_wildcard_siblings_coexist() {
    let mut app = App::new();
    app.get("/a/me", noop).unwrap();
    app.get("/a/{id}", noop).unwrap();
    app.get("/b/{*rest}", noop).unwrap();
    app.build().await.unwrap();
}

#[tokio::test]
async fn missing_provider_fails_before_listen_and_names_the_route() {
    let mut app = App::new();
    app.get("/db", needs_db).unwrap();
    let err = app.build().await.unwrap_err();
    assert_eq!(err.code(), "SWK-E006");
    assert!(err.detail().contains("GET /db"), "{}", err.detail());
    assert!(err.detail().contains("Db"), "{}", err.detail());
}

#[tokio::test]
async fn provided_service_satisfies_requirement() {
    let mut app = App::new();
    app.provide(Db).unwrap();
    app.get("/db", needs_db).unwrap();
    app.build().await.unwrap();
}

#[test]
fn duplicate_provider_is_rejected() {
    let mut app = App::new();
    app.provide(Db).unwrap();
    let err = app.provide(Db).unwrap_err();
    assert_eq!(err.code(), "SWK-E007");
}

#[test]
fn every_framework_code_is_unique_and_well_formed() {
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    for code in steelwake_core::codes::ALL {
        assert!(
            code.id.starts_with("SWK-E") && code.id.len() == 8,
            "{}",
            code.id
        );
        assert!(seen.insert(code.id), "duplicate code {}", code.id);
        let startup = code.id.as_bytes()[5] == b'0';
        assert_eq!(
            startup,
            code.phase == steelwake_core::codes::ErrorPhase::Startup,
            "{}",
            code.id
        );
    }
}
