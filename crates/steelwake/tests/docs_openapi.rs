//! Route documentation, `OpenAPI` generation edge cases, SDK generator safety and compatibility checks.

#![allow(missing_docs, dead_code, unreachable_pub)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use serde::Deserialize;
use serde_json::{Value, json};
use steelwake::prelude::*;
use steelwake::{RouteDoc, ServerConfig, codes, compat, openapi, sdk};
use steelwake_testing::TestClient;

#[derive(Deserialize, serde::Serialize, Schema)]
struct Item {
    id: u32,
    label: String,
}

#[derive(Deserialize, Schema)]
struct Loose {
    payload: serde_json::Value,
}

mod other {
    use super::{Deserialize, Schema};
    #[derive(Deserialize, Schema)]
    pub struct Item {
        pub z: u8,
    }
}

#[derive(Deserialize, Schema)]
struct Collider {
    a: Item,
    b: other::Item,
}

fn base() -> App {
    let mut app = App::new();
    app.get("/items/{id}", |Path(id): Path<u32>| async move {
        Json(Item {
            id,
            label: "x".into(),
        })
    })
    .unwrap();
    app
}

fn item_doc(id: &str) -> RouteDoc {
    RouteDoc::new(id)
        .path_param::<u32>("id")
        .response::<Item>(200, "The item")
}

async fn build_err(app: App) -> AppError {
    app.build().await.unwrap_err()
}

#[test]
fn documentation_for_an_unknown_route_is_an_error() {
    let mut app = base();
    app.document(Method::GET, "/nope", item_doc("nope"));
    let error = app.describe().unwrap_err();
    assert_eq!(error.code(), "SWK-E016");
    assert!(error.detail().contains("GET /nope"), "{}", error.detail());
}

#[test]
fn invalid_documentation_is_reported_with_the_reason() {
    let cases: Vec<(RouteDoc, &str)> = vec![
        (
            RouteDoc::new("1bad").response::<Item>(200, "ok"),
            "operation id",
        ),
        (item_doc("a").path_param::<u8>("missing"), "`missing`"),
        (
            RouteDoc::new("noSuccess")
                .path_param::<u32>("id")
                .error(&codes::NOT_FOUND),
            "2xx",
        ),
        (
            item_doc("dup").response::<Item>(200, "again"),
            "documented twice",
        ),
    ];
    for (doc, needle) in cases {
        let mut app = base();
        app.document(Method::GET, "/items/{id}", doc);
        let error = app.describe().unwrap_err();
        assert_eq!(error.code(), "SWK-E017", "{needle}");
        assert!(
            error.detail().contains(needle),
            "{needle}: {}",
            error.detail()
        );
    }
}

#[test]
fn duplicate_operation_ids_and_double_documentation_are_errors() {
    let mut app = base();
    app.get("/other", || async { "x" }).unwrap();
    app.document(Method::GET, "/items/{id}", item_doc("same"));
    app.document(
        Method::GET,
        "/other",
        RouteDoc::new("same").empty_response(204, "ok"),
    );
    let error = app.describe().unwrap_err();
    assert_eq!(error.code(), "SWK-E017");
    assert!(
        error.detail().contains("Operation id `same`"),
        "{}",
        error.detail()
    );

    let mut app = base();
    app.document(Method::GET, "/items/{id}", item_doc("one"));
    app.document(Method::GET, "/items/{id}", item_doc("two"));
    assert!(
        app.describe()
            .unwrap_err()
            .detail()
            .contains("more than once")
    );
}

#[test]
fn two_types_with_one_schema_name_fail_the_build() {
    let mut app = App::new();
    app.post("/c", || async { "x" }).unwrap();
    app.document(
        Method::POST,
        "/c",
        RouteDoc::new("c")
            .body::<Collider>()
            .empty_response(204, "ok"),
    );
    assert_eq!(app.describe().unwrap_err().code(), "SWK-E018");
}

#[test]
fn module_documentation_resolves_against_the_prefix() {
    let module = Module::new("items")
        .prefix("/api/items")
        .get("/{id}", |Path(id): Path<u32>| async move {
            Json(Item {
                id,
                label: "x".into(),
            })
        })
        .document(Method::GET, "/{id}", item_doc("getItem").tag("items"));
    let mut app = App::new();
    app.register(module).unwrap();
    let descriptor = app.describe().unwrap();
    let route = &descriptor.routes[0];
    assert_eq!(route.id, "GET /api/items/{id}");
    assert_eq!(route.doc.as_ref().unwrap().operation_id, "getItem");
    assert!(descriptor.schemas.contains_key("Item"));
}

#[test]
fn undocumented_and_wildcard_routes_are_never_presented_as_typed() {
    let mut app = base();
    app.document(Method::GET, "/items/{id}", item_doc("getItem"));
    app.get("/files/{name}", || async { "f" }).unwrap();
    app.get("/static/{*rest}", || async { "s" }).unwrap();
    let document = openapi::generate(
        &app.describe().unwrap(),
        &openapi::OpenApiOptions::new("T", "1"),
    );
    let undocumented = &document["paths"]["/files/{name}"]["get"];
    assert_eq!(undocumented["x-steelwake-undocumented"], true);
    assert_eq!(undocumented["operationId"], "get_files_name");
    assert_eq!(
        undocumented["parameters"][0],
        json!({"name": "name", "in": "path", "required": true, "schema": {"type": "string"}})
    );
    assert!(undocumented.get("requestBody").is_none());
    assert!(
        document["paths"].get("/static/{*rest}").is_none(),
        "OpenAPI cannot express wildcards"
    );
    assert_eq!(
        document["x-steelwake-unrepresentable"],
        json!(["GET /static/{*rest}"])
    );
    // The SDK skips both.
    let client = sdk::typescript(&document).unwrap();
    assert!(client.code.contains("getItem("));
    assert!(!client.code.contains("get_files_name"));
}

#[test]
fn security_requirements_use_declared_schemes_only() {
    let mut app = base();
    app.document(
        Method::GET,
        "/items/{id}",
        item_doc("getItem")
            .secured("bearerAuth")
            .error(&codes::UNAUTHORIZED),
    );
    let options = openapi::OpenApiOptions::new("T", "1")
        .bearer_jwt("bearerAuth")
        .api_key_header("unused", "x-key");
    let document = openapi::generate(&app.describe().unwrap(), &options);
    assert_eq!(
        document["paths"]["/items/{id}"]["get"]["security"],
        json!([{"bearerAuth": []}])
    );
    assert_eq!(
        document["components"]["securitySchemes"]["bearerAuth"]["scheme"],
        "bearer"
    );
    assert!(
        document["components"]["securitySchemes"]
            .get("unused")
            .is_none()
    );
}

async fn endpoint_status(production: bool, allow: bool) -> StatusCode {
    let mut config = ServerConfig::default();
    config.production = production;
    let mut app = App::with_config(config);
    app.get("/ping", || async { "pong" }).unwrap();
    app.openapi(
        "/openapi.json",
        openapi::OpenApiOptions::new("T", "1"),
        allow,
    );
    let client = TestClient::new(&app.build().await.unwrap());
    client.get("/openapi.json").send().await.unwrap().status()
}

#[tokio::test]
async fn the_openapi_endpoint_is_off_in_production_unless_allowed() {
    assert_eq!(endpoint_status(false, false).await, StatusCode::OK);
    assert_eq!(endpoint_status(true, false).await, StatusCode::NOT_FOUND);
    assert_eq!(endpoint_status(true, true).await, StatusCode::OK);
}

#[tokio::test]
async fn the_served_document_equals_the_offline_one() {
    let mut app = base();
    app.document(Method::GET, "/items/{id}", item_doc("getItem"));
    app.openapi(
        "/openapi.json",
        openapi::OpenApiOptions::new("T", "1"),
        false,
    );
    let running = app.build().await.unwrap();
    let served: Value = TestClient::new(&running)
        .get("/openapi.json")
        .send()
        .await
        .unwrap()
        .json()
        .unwrap();
    let mut offline_app = base();
    offline_app.document(Method::GET, "/items/{id}", item_doc("getItem"));
    let offline = openapi::generate(
        &offline_app.describe().unwrap(),
        &openapi::OpenApiOptions::new("T", "1"),
    );
    assert_eq!(
        served, offline,
        "the endpoint does not list itself and matches the CLI export"
    );
}

#[test]
fn untypeable_schemas_become_unknown_with_a_warning_never_any() {
    let mut app = App::new();
    app.post("/loose", || async { "x" }).unwrap();
    app.document(
        Method::POST,
        "/loose",
        RouteDoc::new("sendLoose")
            .body::<Loose>()
            .empty_response(204, "ok"),
    );
    let document = openapi::generate(
        &app.describe().unwrap(),
        &openapi::OpenApiOptions::new("T", "1"),
    );
    let client = sdk::typescript(&document).unwrap();
    assert!(client.code.contains("payload: unknown;"), "{}", client.code);
    assert!(!client.code.contains(": any"));
    assert!(
        client
            .warnings
            .iter()
            .any(|w| w.contains("Loose.payload") && w.contains("unknown")),
        "{:?}",
        client.warnings
    );
}

#[test]
fn generated_files_never_overwrite_hand_written_ones() {
    let dir = std::env::temp_dir().join(format!("steelwake-sdk-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let hand = dir.join("hand.ts");
    std::fs::write(&hand, "export const mine = 1;\n").unwrap();
    let error = sdk::write_generated(&hand, "// generated\n").unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(
        std::fs::read_to_string(&hand).unwrap(),
        "export const mine = 1;\n"
    );

    let generated = dir.join("gen.ts");
    let content = format!("{}\nbody\n", sdk::GENERATED_MARKER);
    assert_eq!(
        sdk::write_generated(&generated, &content).unwrap(),
        sdk::WriteOutcome::Created
    );
    assert_eq!(
        sdk::write_generated(&generated, &content).unwrap(),
        sdk::WriteOutcome::Unchanged
    );
    let newer = format!("{}\nnew body\n", sdk::GENERATED_MARKER);
    assert_eq!(
        sdk::write_generated(&generated, &newer).unwrap(),
        sdk::WriteOutcome::Updated
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

fn spec(properties: Value, required: Value, extra: Value) -> Value {
    let mut schema = json!({"type": "object", "properties": null, "required": null});
    schema["properties"] = properties;
    schema["required"] = required;
    if let Value::Object(extra) = extra {
        schema.as_object_mut().unwrap().extend(extra);
    }
    json!({
        "paths": {"/things": {"post": {
            "requestBody": {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}},
            "responses": {"201": {"description": "ok", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Thing"}}}}}
        }}},
        "components": {"schemas": {"Thing": schema}}
    })
}

fn kinds(old: &Value, new: &Value) -> Vec<(&'static str, bool)> {
    compat::diff(old, new)
        .into_iter()
        .map(|c| (c.kind, c.severity == compat::Severity::Breaking))
        .collect()
}

#[test]
fn compatibility_checker_flags_the_documented_breaking_changes() {
    let old = spec(
        json!({"a": {"type": "string", "maxLength": 10}, "mode": {"type": "string", "enum": ["x", "y"]}}),
        json!(["a"]),
        json!({}),
    );
    assert!(compat::diff(&old, &old).is_empty());

    // Removed property.
    let new = spec(
        json!({"a": {"type": "string", "maxLength": 10}}),
        json!(["a"]),
        json!({}),
    );
    assert!(kinds(&old, &new).contains(&("property_removed", true)));
    // Enum narrowing (breaking) and widening (compatible, with a caveat).
    let narrowed = spec(
        json!({"a": {"type": "string", "maxLength": 10}, "mode": {"type": "string", "enum": ["x"]}}),
        json!(["a"]),
        json!({}),
    );
    assert!(kinds(&old, &narrowed).contains(&("enum_narrowed", true)));
    let widened = spec(
        json!({"a": {"type": "string", "maxLength": 10}, "mode": {"type": "string", "enum": ["x", "y", "z"]}}),
        json!(["a"]),
        json!({}),
    );
    let widened_changes = compat::diff(&old, &widened);
    assert!(widened_changes.iter().any(|c| c.kind == "enum_widened"
        && c.severity == compat::Severity::Compatible
        && c.detail.contains("exhaustive")));
    // Newly required property, new optional property, retyped property.
    let required = spec(
        json!({"a": {"type": "string", "maxLength": 10}, "mode": {"type": "string", "enum": ["x", "y"]}, "b": {"type": "integer"}}),
        json!(["a", "b"]),
        json!({}),
    );
    assert!(kinds(&old, &required).contains(&("required_property_added", true)));
    let optional = spec(
        json!({"a": {"type": "string", "maxLength": 10}, "mode": {"type": "string", "enum": ["x", "y"]}, "b": {"type": "integer"}}),
        json!(["a"]),
        json!({}),
    );
    assert_eq!(kinds(&old, &optional), [("property_added", false)]);
    let retyped = spec(
        json!({"a": {"type": "integer"}, "mode": {"type": "string", "enum": ["x", "y"]}}),
        json!(["a"]),
        json!({}),
    );
    assert!(kinds(&old, &retyped).contains(&("type_changed", true)));
    // Tightened vs loosened constraints.
    let tight = spec(
        json!({"a": {"type": "string", "maxLength": 5}, "mode": {"type": "string", "enum": ["x", "y"]}}),
        json!(["a"]),
        json!({}),
    );
    assert!(kinds(&old, &tight).contains(&("constraint_tightened", true)));
    let loose = spec(
        json!({"a": {"type": "string", "maxLength": 50}, "mode": {"type": "string", "enum": ["x", "y"]}}),
        json!(["a"]),
        json!({}),
    );
    assert_eq!(kinds(&old, &loose), [("constraint_loosened", false)]);
}

#[test]
fn compatibility_checker_flags_operation_status_and_parameter_changes() {
    let old = json!({"paths": {"/a": {"get": {"parameters": [{"name": "q", "in": "query", "required": false}], "responses": {"200": {"description": "ok"}}}}, "/b": {"get": {"responses": {"200": {"description": "ok"}}}}}});
    let new = json!({"paths": {"/a": {"get": {"parameters": [{"name": "q", "in": "query", "required": false}, {"name": "must", "in": "query", "required": true}], "responses": {"201": {"description": "ok"}}}}, "/c": {"get": {"responses": {"200": {"description": "ok"}}}}}});
    let found = kinds(&old, &new);
    for expected in [
        ("operation_removed", true),
        ("status_removed", true),
        ("required_parameter_added", true),
        ("operation_added", false),
    ] {
        assert!(found.contains(&expected), "{expected:?} in {found:?}");
    }
    // Output order is deterministic.
    assert_eq!(compat::diff(&old, &new), compat::diff(&old, &new));
}

#[test]
fn recursive_schemas_do_not_loop_the_checker() {
    let node = json!({"paths": {}, "components": {"schemas": {"N": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/N"}}}}}});
    let doc = json!({"paths": {"/n": {"get": {"responses": {"200": {"description": "ok", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/N"}}}}}}}}, "components": node["components"]});
    assert!(compat::diff(&doc, &doc).is_empty());
}
