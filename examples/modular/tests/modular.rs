//! The modular example: scoping, exports, a guarded sibling module, a global plugin and describe.

#![allow(clippy::unwrap_used)]

use example_modular::{User, app};
use serde_json::{Value, json};
use steelwake::prelude::*;
use steelwake_testing::{TestClient, TestServer};

#[tokio::test]
async fn users_and_admin_cooperate_through_the_export_over_real_http() {
    let server = TestServer::start(app("secret").unwrap()).await.unwrap();

    let created = server
        .post("/users")
        .json(&json!({"name": "Ada"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    assert_eq!(created.json::<User>().unwrap().id, 1);
    server
        .post("/users")
        .json(&json!({"name": "Grace"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        server
            .get("/users/2")
            .send()
            .await
            .unwrap()
            .json::<User>()
            .unwrap()
            .name,
        "Grace"
    );
    assert_eq!(
        server.get("/users/99").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let denied = server.get("/admin/stats").send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let stats = server
        .get("/admin/stats")
        .header("x-admin-token", "secret")
        .send()
        .await
        .unwrap();
    assert_eq!(stats.status(), StatusCode::OK);
    let stats: Value = stats.json().unwrap();
    assert_eq!(stats["users"], 2);
    assert!(
        stats["requests_seen"].as_u64().unwrap() >= 4,
        "the global audit plugin saw earlier requests: {stats}"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_input_reports_field_issues() {
    let client = TestClient::new(&app("t").unwrap().build().await.unwrap());
    let bad = client
        .post("/users")
        .json(&json!({"name": "  "}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad.json::<Value>().unwrap()["errors"][0]["path"], "name");
}

#[tokio::test]
async fn describe_shows_the_structure_without_starting_anything() {
    let descriptor = app("t").unwrap().describe().unwrap();
    let modules: Vec<_> = descriptor
        .modules
        .iter()
        .map(|m| (m.id.as_str(), m.prefix.as_str()))
        .collect();
    assert_eq!(
        modules,
        [("root", ""), ("users", "/users"), ("admin", "/admin")]
    );
    let routes: Vec<_> = descriptor
        .routes
        .iter()
        .map(|r| (r.id.as_str(), r.module_id.as_str()))
        .collect();
    assert!(routes.contains(&("POST /users", "users")));
    assert!(routes.contains(&("GET /admin/stats", "admin")));
    assert!(routes.contains(&("GET /health", "root")));
    assert_eq!(descriptor.plugins.len(), 1);
    assert_eq!(descriptor.plugins[0].id, "audit");
    let service = descriptor
        .providers
        .iter()
        .find(|p| p.type_name.ends_with("UserService"))
        .unwrap();
    assert!(service.exported);
    assert_eq!(service.module_id, "users");
    // Initialisation order: the private store before the service that depends on it.
    let store = descriptor
        .init_order
        .iter()
        .position(|t| t.ends_with("UserStore"))
        .unwrap();
    let svc = descriptor
        .init_order
        .iter()
        .position(|t| t.ends_with("UserService"))
        .unwrap();
    assert!(store < svc);
}
