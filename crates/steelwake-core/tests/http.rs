//! Routing, HTTP semantics and error contract, asserted on BOTH transports.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

mod common;

use common::{User, targets};
use serde_json::Value;
use steelwake_core::prelude::*;

#[tokio::test]
async fn hello_world_over_both_transports() {
    for (name, t) in targets(common::app).await {
        let res = t.get("/").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "{name}");
        assert_eq!(res.text(), "Hello World", "{name}");
        assert_eq!(
            res.header("content-type"),
            Some("text/plain; charset=utf-8"),
            "{name}"
        );
        assert!(res.header("x-request-id").is_some(), "{name}");
    }
}

#[tokio::test]
async fn precedence_static_over_param_and_param_over_wildcard() {
    for (name, t) in targets(common::app).await {
        assert_eq!(
            t.get("/users/me").send().await.unwrap().text(),
            "me",
            "{name}"
        );
        let res = t.get("/users/7").send().await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::NOT_FOUND,
            "{name} (unknown user, route matched)"
        );
        assert_eq!(res.json::<Value>().unwrap()["code"], "SWK-E120");
        assert_eq!(
            t.get("/users/3/posts/9").send().await.unwrap().text(),
            "3/9",
            "{name}"
        );
        assert_eq!(
            t.get("/tuple/ab/5").send().await.unwrap().text(),
            "ab:5",
            "{name}"
        );
        assert_eq!(
            t.get("/files/a/b/c.txt").send().await.unwrap().text(),
            "a/b/c.txt",
            "{name}"
        );
    }
}

#[tokio::test]
async fn unknown_path_is_404_problem_json() {
    for (name, t) in targets(common::app).await {
        let res = t.get("/nope").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{name}");
        assert_eq!(
            res.header("content-type"),
            Some("application/problem+json"),
            "{name}"
        );
        let body: Value = res.json().unwrap();
        assert_eq!(body["status"], 404);
        assert_eq!(body["code"], "SWK-E120");
        assert_eq!(body["type"], "urn:steelwake:error:SWK-E120");
        assert_eq!(body["request_id"], res.header("x-request-id").unwrap());
    }
}

#[tokio::test]
async fn method_not_allowed_has_deterministic_allow() {
    for (name, t) in targets(common::app).await {
        let res = t.request(Method::DELETE, "/users").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED, "{name}");
        assert_eq!(
            res.header("allow"),
            Some("GET, HEAD, POST, OPTIONS"),
            "{name}"
        );
        assert_eq!(res.json::<Value>().unwrap()["code"], "SWK-E121");

        let res = t.request(Method::PUT, "/").send().await.unwrap();
        assert_eq!(res.header("allow"), Some("GET, HEAD, OPTIONS"), "{name}");
    }
}

#[tokio::test]
async fn options_is_automatic_for_matched_routes_only() {
    for (name, t) in targets(common::app).await {
        let res = t.options("/users").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT, "{name}");
        assert_eq!(
            res.header("allow"),
            Some("GET, HEAD, POST, OPTIONS"),
            "{name}"
        );
        assert!(res.bytes().is_empty());
        let res = t.options("/missing").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{name}");
    }
}

#[tokio::test]
async fn head_falls_back_to_get_without_body_but_with_length() {
    for (name, t) in targets(common::app).await {
        let get = t.get("/").send().await.unwrap();
        let head = t.head("/").send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK, "{name}");
        assert!(head.bytes().is_empty(), "{name}");
        assert_eq!(head.header("content-length"), Some("11"), "{name}");
        assert_eq!(
            head.header("content-type"),
            get.header("content-type"),
            "{name}"
        );
    }
}

#[tokio::test]
async fn explicit_head_overrides_get_fallback() {
    for (name, t) in targets(common::app).await {
        let head = t.head("/explicit-head").send().await.unwrap();
        assert_eq!(head.status(), StatusCode::OK, "{name}");
        assert!(head.bytes().is_empty(), "{name}");
        // The explicit HEAD handler's representation length ("ignored body"), not GET's.
        assert_eq!(head.header("content-length"), Some("12"), "{name}");
    }
}

#[tokio::test]
async fn trailing_slash_is_distinct() {
    for (name, t) in targets(common::app).await {
        assert_eq!(
            t.get("/trailing/").send().await.unwrap().text(),
            "with slash",
            "{name}"
        );
        assert_eq!(
            t.get("/trailing").send().await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "{name}"
        );
        assert_eq!(
            t.get("/users/").send().await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "{name}"
        );
    }
}

#[tokio::test]
async fn query_is_ignored_for_matching() {
    for (name, t) in targets(common::app).await {
        let res = t.get("/?a=1&b=2").send().await.unwrap();
        assert_eq!(res.text(), "Hello World", "{name}");
    }
}

#[tokio::test]
async fn path_encoding_policy() {
    for (name, t) in targets(common::app).await {
        // Decoded exactly once.
        assert_eq!(
            t.get("/files/a%20b/c").send().await.unwrap().text(),
            "a b/c",
            "{name}"
        );
        assert_eq!(
            t.get("/files/%2525").send().await.unwrap().text(),
            "%25",
            "{name}"
        );
        // Malformed or forbidden escapes are rejected with a stable code, never routed.
        for bad in [
            "/files/%",
            "/files/%zz",
            "/files/a%2Fb",
            "/files/a%5Cb",
            "/files/%00",
            "/files/%ff",
            "/users/%2F",
        ] {
            let res = t.get(bad).send().await.unwrap();
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{name} {bad}");
            assert_eq!(
                res.json::<Value>().unwrap()["code"],
                "SWK-E101",
                "{name} {bad}"
            );
        }
        // Static segments are matched on the raw path: an encoded static segment does not match.
        assert_eq!(
            t.get("/%75sers/me").send().await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "{name}"
        );
    }
}

#[tokio::test]
async fn invalid_typed_param_is_400_without_echo() {
    for (name, t) in targets(common::app).await {
        let res = t.get("/users/not-a-number").send().await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{name}");
        let body: Value = res.json().unwrap();
        assert_eq!(body["code"], "SWK-E104");
        assert!(
            !res.text().contains("not-a-number"),
            "{name}: rejected value must not be echoed"
        );
    }
}

#[tokio::test]
async fn typed_crud_round_trip() {
    for (name, t) in targets(common::app).await {
        let created = t
            .post("/users")
            .json(&serde_json::json!({"name": "Ada"}))
            .send()
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED, "{name}");
        let user: User = created.json().unwrap();
        assert_eq!(user.name, "Ada");

        let fetched = t.get(&format!("/users/{}", user.id)).send().await.unwrap();
        assert_eq!(fetched.status(), StatusCode::OK, "{name}");
        assert_eq!(fetched.json::<User>().unwrap(), user);

        let listed = t.get("/users?limit=10&offset=0").send().await.unwrap();
        assert_eq!(listed.json::<Vec<User>>().unwrap(), vec![user], "{name}");

        let bad_query = t.get("/users?limit=abc").send().await.unwrap();
        assert_eq!(bad_query.status(), StatusCode::BAD_REQUEST, "{name}");
        assert_eq!(bad_query.json::<Value>().unwrap()["code"], "SWK-E103");
    }
}

#[tokio::test]
async fn request_id_is_propagated_when_valid_and_replaced_when_not() {
    for (name, t) in targets(common::app).await {
        let res = t
            .get("/")
            .header("x-request-id", "client-id-1")
            .send()
            .await
            .unwrap();
        assert_eq!(res.header("x-request-id"), Some("client-id-1"), "{name}");
        let res = t
            .get("/")
            .header("x-request-id", "bad id with spaces")
            .send()
            .await
            .unwrap();
        let id = res.header("x-request-id").unwrap();
        assert_ne!(id, "bad id with spaces", "{name}");
        assert_eq!(id.len(), 32, "{name}");
    }
}
