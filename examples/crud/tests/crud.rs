//! The CRUD example over a real socket and in-process.

#![allow(clippy::unwrap_used)]

use example_crud::{User, app};
use serde_json::{Value, json};
use steelwake::prelude::*;
use steelwake_testing::{TestClient, TestServer};

#[tokio::test]
async fn full_lifecycle_over_real_http() {
    let server = TestServer::start(app().unwrap()).await.unwrap();

    let created = server
        .post("/users")
        .json(&json!({"name": "Ada", "email": "ada@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let ada: User = created.json().unwrap();
    assert_eq!(ada.id, 1);

    // Unique email: second create conflicts.
    let dup = server
        .post("/users")
        .json(&json!({"name": "Eve", "email": "ada@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), StatusCode::CONFLICT);
    assert_eq!(dup.json::<Value>().unwrap()["code"], "SWK-E130");

    let grace = server
        .post("/users")
        .json(&json!({"name": "Grace", "email": "grace@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(grace.status(), StatusCode::CREATED);

    // Pagination.
    let page = server.get("/users?limit=1&offset=1").send().await.unwrap();
    let users: Vec<User> = page.json().unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(users[0].name, "Grace");

    // Replace, with email-uniqueness ignoring self.
    let put = TestClient::new(&app().unwrap().build().await.unwrap());
    assert_eq!(
        put.get("/users/1").send().await.unwrap().status(),
        StatusCode::NOT_FOUND,
        "separate app instance is empty"
    );

    let updated = server
        .request(Method::PUT, "/users/1")
        .json(&json!({"name": "Ada L.", "email": "ada@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    assert_eq!(updated.json::<User>().unwrap().name, "Ada L.");

    // Validation failure carries field issues, never the input.
    let bad = server
        .post("/users")
        .json(&json!({"name": "", "email": "nope"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = bad.json().unwrap();
    assert_eq!(body["errors"][0]["path"], "name");
    assert!(!bad.text().contains("nope"));

    // Delete then 404.
    let deleted = server
        .request(Method::DELETE, "/users/1")
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    assert!(deleted.bytes().is_empty());
    assert_eq!(
        server.get("/users/1").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_id_and_method_errors() {
    let client = TestClient::new(&app().unwrap().build().await.unwrap());
    assert_eq!(
        client.get("/users/abc").send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let res = client.post("/users/1").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        res.header("allow"),
        Some("GET, HEAD, PUT, PATCH, DELETE, OPTIONS")
    );
}

#[tokio::test]
async fn patch_keeps_clears_or_replaces_a_nullable_field() {
    let client = TestClient::new(&app().unwrap().build().await.unwrap());
    let created = client
        .post("/users")
        .json(&json!({"name": "Ada", "email": "ada@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.json::<User>().unwrap().nickname, None);

    let patch = |body: Value| {
        let client = &client;
        async move {
            let res = client
                .request(Method::PATCH, "/users/1")
                .json(&body)
                .send()
                .await
                .unwrap();
            (res.status(), res.json::<Value>().unwrap())
        }
    };

    // Replace.
    let (status, user) = patch(json!({"nickname": "lovelace"})).await;
    assert_eq!(
        (status, &user["nickname"]),
        (StatusCode::OK, &json!("lovelace"))
    );
    // A missing key keeps the stored value, here and for the other field.
    let (_, user) = patch(json!({"name": "Ada L."})).await;
    assert_eq!(
        (&user["name"], &user["nickname"]),
        (&json!("Ada L."), &json!("lovelace"))
    );
    let (_, user) = patch(json!({})).await;
    assert_eq!(user["nickname"], json!("lovelace"));
    // `null` clears it.
    let (status, user) = patch(json!({"nickname": null})).await;
    assert_eq!((status, &user["nickname"]), (StatusCode::OK, &Value::Null));
    assert_eq!(
        user["name"],
        json!("Ada L."),
        "the other field is untouched"
    );
    // Clearing a field that cannot be cleared is a validation error, and nothing changes.
    let (status, problem) = patch(json!({"name": null})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["path"], "name");
    let (_, user) = patch(json!({})).await;
    assert_eq!(user["name"], json!("Ada L."));
    // Unknown user.
    let missing = client
        .request(Method::PATCH, "/users/99")
        .json(&json!({"nickname": "x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}
