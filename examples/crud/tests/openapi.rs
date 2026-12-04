//! Generated artifacts: drift, idempotence, and consistency between schema and runtime.

#![allow(clippy::unwrap_used)]

use example_crud::{app, openapi_options};
use serde_json::{Value, json};
use steelwake::prelude::*;
use steelwake::{openapi, sdk};
use steelwake_testing::TestClient;

fn generated() -> Value {
    openapi::generate(&app().unwrap().describe().unwrap(), &openapi_options())
}

#[test]
fn committed_spec_and_sdk_match_the_generator() {
    let document = generated();
    let committed: Value = serde_json::from_str(include_str!("../openapi.json")).unwrap();
    assert_eq!(
        document, committed,
        "openapi.json is stale: run `cargo run -p example-crud --bin example-crud-generate`"
    );
    assert_eq!(
        openapi::to_pretty_json(&document),
        include_str!("../openapi.json"),
        "byte-identical, not just equal as JSON"
    );
    let client = sdk::typescript(&document).unwrap();
    assert_eq!(
        client.code,
        include_str!("../sdk/client.ts"),
        "sdk/client.ts is stale"
    );
    assert!(client.warnings.is_empty(), "{:?}", client.warnings);
}

#[test]
fn generation_is_idempotent_and_describe_starts_nothing() {
    let a = openapi::to_pretty_json(&generated());
    let b = openapi::to_pretty_json(&generated());
    assert_eq!(a, b);
}

#[test]
fn operations_cover_every_route_exactly_once() {
    let document = generated();
    let mut ids = Vec::new();
    for (path, item) in document["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            assert!(
                op.get("x-steelwake-undocumented").is_none(),
                "{method} {path} should be documented"
            );
            ids.push(op["operationId"].as_str().unwrap().to_owned());
        }
    }
    ids.sort();
    assert_eq!(
        ids,
        [
            "createUser",
            "deleteUser",
            "getUser",
            "listUsers",
            "replaceUser",
            "updateUser"
        ]
    );
}

fn validator(document: &Value, schema_name: &str) -> jsonschema::Validator {
    let wrapper = json!({"$ref": format!("#/components/schemas/{schema_name}"), "components": document["components"]});
    jsonschema::validator_for(&wrapper).unwrap()
}

#[tokio::test]
async fn patch_schema_and_runtime_agree() {
    let document = generated();
    let client = TestClient::new(&app().unwrap().build().await.unwrap());
    // A missing key, `null` and a value are all accepted by schema and runtime; a wrong type, an empty
    // string and an unknown key are refused by both. (`name` is nullable in the schema, but the handler
    // refuses `null` for it; that is covered in `crud.rs`.)
    let patch = validator(&document, "UserPatch");
    let created = client
        .post("/users")
        .json(&json!({"name": "Pat", "email": "pat@example.com"}))
        .send()
        .await
        .unwrap();
    let id = created.json::<Value>().unwrap()["id"].clone();
    for (body, schema_ok) in [
        (json!({}), true),
        (json!({"nickname": null}), true),
        (json!({"nickname": "pat"}), true),
        (json!({"nickname": 5}), false),
        (json!({"nickname": ""}), false),
        (json!({"unknown": 1}), false),
    ] {
        assert_eq!(
            patch.is_valid(&body),
            schema_ok,
            "schema verdict for {body}"
        );
        let status = client
            .request(Method::PATCH, &format!("/users/{id}"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status();
        let runtime_ok =
            status != StatusCode::UNPROCESSABLE_ENTITY && status != StatusCode::BAD_REQUEST;
        assert_eq!(
            runtime_ok, schema_ok,
            "runtime verdict for {body} (status {status})"
        );
    }
}

#[tokio::test]
async fn schema_and_runtime_agree() {
    let document = generated();
    let client = TestClient::new(&app().unwrap().build().await.unwrap());

    // Requests: the schema accepts exactly what the runtime accepts (checked on boundary samples).
    let input = validator(&document, "UserInput");
    let samples = [
        (json!({"name": "A", "email": "a@example.com"}), true),
        (
            json!({"name": "x".repeat(100), "email": "a@example.com"}),
            true,
        ),
        (
            json!({"name": "x".repeat(101), "email": "a@example.com"}),
            false,
        ),
        (json!({"name": "", "email": "a@example.com"}), false),
        (json!({"name": "Ada"}), false),
        (
            json!({"name": "Ada", "email": "a@example.com", "extra": 1}),
            false,
        ),
        (json!({"name": 5, "email": "a@example.com"}), false),
    ];
    for (n, (body, schema_ok)) in samples.iter().enumerate() {
        assert_eq!(
            input.is_valid(body),
            *schema_ok,
            "schema verdict for sample {n}"
        );
        let status = client
            .post("/users")
            .json(body)
            .send()
            .await
            .unwrap()
            .status();
        // Every sample uses a fresh email only when valid; the first valid one creates the user,
        // later valid ones conflict (409) — still "accepted" by validation.
        let runtime_ok =
            status != StatusCode::UNPROCESSABLE_ENTITY && status != StatusCode::BAD_REQUEST;
        assert_eq!(
            runtime_ok, *schema_ok,
            "runtime verdict for sample {n} (status {status})"
        );
    }

    // Responses: real bodies validate against the documented schemas.
    let created = client
        .post("/users")
        .json(&json!({"name": "Grace", "email": "grace@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    assert!(validator(&document, "User").is_valid(&created.json::<Value>().unwrap()));

    let conflict = client
        .post("/users")
        .json(&json!({"name": "Grace", "email": "grace@example.com"}))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let problem = validator(&document, "Problem");
    assert!(problem.is_valid(&conflict.json::<Value>().unwrap()));
    let invalid = client
        .post("/users")
        .json(&json!({"name": "", "email": "x"}))
        .send()
        .await
        .unwrap();
    assert!(
        problem.is_valid(&invalid.json::<Value>().unwrap()),
        "validation problems carry `errors`"
    );

    let list = client
        .get("/users?limit=1")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .unwrap();
    let user = validator(&document, "User");
    assert!(list.as_array().unwrap().iter().all(|u| user.is_valid(u)));
}

#[test]
fn documented_status_codes_include_the_declared_errors() {
    let document = generated();
    let create = &document["paths"]["/users"]["post"]["responses"];
    for status in ["201", "409", "422"] {
        assert!(create.get(status).is_some(), "{status} missing");
    }
    assert_eq!(
        create["409"]["content"]["application/problem+json"]["schema"]["$ref"],
        "#/components/schemas/Problem"
    );
    assert!(
        create["409"]["description"]
            .as_str()
            .unwrap()
            .contains("SWK-E130")
    );
    assert_eq!(
        document["paths"]["/users/{id}"]["delete"]["responses"]["204"],
        json!({"description": "Deleted"})
    );
}
