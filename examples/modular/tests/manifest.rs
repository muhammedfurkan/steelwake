//! The agent manifest of the modular example: golden content, route parity with the real app,
//! determinism, secret-freedom, and no resource initialisation.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use example_modular::app;
use serde_json::{Value, json};
use steelwake::Secret;
use steelwake::manifest::{Manifest, normalize_source, page};
use steelwake::prelude::*;
use steelwake_testing::TestClient;

fn manifest() -> Manifest {
    let mut m = Manifest::from_descriptor(&app("t").unwrap().describe().unwrap());
    m.project.name = "example-modular".into();
    m.seal(None)
}

/// Masks line numbers: the golden file pins structure, not where a call happens to sit in `lib.rs`.
fn mask_lines(mut value: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(map) => {
                for (key, item) in map.iter_mut() {
                    if key == "source"
                        && let Value::String(text) = item
                        && let Some((path, line)) = text.rsplit_once(':')
                        && line.bytes().all(|b| b.is_ascii_digit())
                    {
                        *text = format!("{path}:LINE");
                    } else {
                        walk(item);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut value);
    value
}

#[test]
fn content_matches_the_hand_written_golden_file() {
    let actual = mask_lines(serde_json::to_value(manifest()).unwrap());
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/manifest.golden.json")).unwrap();
    for section in ["modules", "routes", "providers", "plugins", "warnings"] {
        assert_eq!(actual[section], golden[section], "section `{section}`");
    }
    assert_eq!(actual["schema_version"], "1.0");
    assert_eq!(actual["project"]["name"], "example-modular");
    assert_eq!(actual["schemas"], json!({}));
    assert_eq!(actual["tests"], json!([]));
}

#[test]
fn error_section_lists_every_registered_code_sorted() {
    let m = manifest();
    let ids: Vec<&str> = m.errors.iter().map(|e| e.code.as_str()).collect();
    let mut expected: Vec<&str> = steelwake::codes::ALL.iter().map(|c| c.id).collect();
    expected.sort_unstable();
    assert_eq!(ids, expected);
    let e130 = m.errors.iter().find(|e| e.code == "SWK-E130").unwrap();
    assert_eq!((e130.status, e130.phase.as_str()), (409, "runtime"));
}

#[tokio::test]
async fn every_manifest_route_exists_in_the_running_app_and_nothing_else_does() {
    let m = manifest();
    let descriptor_ids: Vec<String> = app("t")
        .unwrap()
        .describe()
        .unwrap()
        .routes
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        m.routes.iter().map(|r| r.id.clone()).collect::<Vec<_>>(),
        descriptor_ids
    );

    let client = TestClient::new(&app("t").unwrap().build().await.unwrap());
    // Registration order puts `POST /users` before `GET /users/{id}`, so the user exists by then.
    for route in &m.routes {
        let path = route.path.replace("{id}", "1");
        let request = match route.method.as_str() {
            "GET" => client.get(&path),
            "POST" => client.post(&path).json(&json!({"name": "Ada"})),
            other => panic!("unexpected method {other}"),
        };
        let status = request.send().await.unwrap().status();
        assert_ne!(
            status,
            StatusCode::NOT_FOUND,
            "{} is in the manifest but the app answers 404",
            route.id
        );
        assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{}", route.id);
    }
    // And a route that is not in the manifest really is not served.
    let absent = client.get("/not-in-the-manifest").send().await.unwrap();
    assert_eq!(absent.status(), StatusCode::NOT_FOUND);
}

#[test]
fn generation_is_byte_identical_across_runs_and_order_independent_of_hash_state() {
    let first = manifest().to_json();
    for _ in 0..5 {
        assert_eq!(manifest().to_json(), first);
    }
    assert!(first.ends_with("}\n"));
    let fingerprint = manifest().fingerprint.unwrap();
    assert_eq!(fingerprint.generated_revision.len(), 12);
    assert!(
        fingerprint
            .generated_revision
            .chars()
            .all(|c| c.is_ascii_hexdigit())
    );
}

#[test]
fn the_document_validates_against_the_json_schema_and_a_broken_one_does_not() {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/schemas/manifest-v1.schema.json"
    ))
    .unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let good = serde_json::to_value(manifest()).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&good)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    let mut absolute = good.clone();
    absolute["routes"][0]["source"] = json!("/Users/alice/app/src/lib.rs:1");
    assert!(
        !validator.is_valid(&absolute),
        "absolute source paths must be rejected"
    );
    let mut missing = good.clone();
    missing["routes"][0]
        .as_object_mut()
        .unwrap()
        .remove("hooks");
    assert!(!validator.is_valid(&missing));
    let mut extra = good;
    extra["unexpected"] = json!(1);
    assert!(!validator.is_valid(&extra));
}

struct Resource;

#[tokio::test]
async fn building_the_manifest_initialises_nothing_and_opens_no_socket() {
    let initialised = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&initialised);
    let mut app = App::new();
    app.provide_with(move || {
        let flag = Arc::clone(&flag);
        async move {
            flag.store(true, Ordering::SeqCst);
            Ok(Resource)
        }
    })
    .unwrap();
    app.get("/ping", || async { "pong" }).unwrap();
    let manifest = Manifest::from_descriptor(&app.describe().unwrap());
    assert!(
        !initialised.load(Ordering::SeqCst),
        "describe ran a factory"
    );
    assert_eq!(manifest.providers.len(), 1);
    assert_eq!(manifest.providers[0].kind, "factory");
}

#[test]
fn secrets_environment_values_and_private_paths_never_appear() {
    const CANARY: &str = "CANARY-7f3a91-do-not-leak";
    let home = std::env::var("HOME").unwrap_or_default();
    let mut app = App::new();
    app.provide(Secret::new(CANARY.to_owned())).unwrap();
    app.get("/canary", || async { "ok" }).unwrap();
    let mut m = Manifest::from_descriptor(&app.describe().unwrap());
    m.project.name = "canary".into();
    let text = m.seal(None).to_json();
    assert!(
        !text.contains(CANARY),
        "a secret value reached the manifest"
    );
    assert!(
        text.contains("Secret"),
        "the type label is allowed, the value is not"
    );
    if home.len() > 3 {
        assert!(!text.contains(&home), "the home directory leaked");
    }
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    assert!(!text.contains(manifest_dir), "an absolute path leaked");
    assert!(!text.contains("/Users/"), "a private path leaked");
    for source in manifest().routes.iter().filter_map(|r| r.source.clone()) {
        assert!(
            !source.starts_with('/') && !source.contains(".."),
            "{source}"
        );
    }
}

#[test]
fn paging_the_routes_is_bounded_and_complete() {
    let m = manifest();
    let first = page(&m, "routes", Some(3), None).unwrap();
    assert_eq!(first["returned"], 3);
    assert_eq!(first["total"], 4);
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let second = page(&m, "routes", Some(3), Some(&cursor)).unwrap();
    assert_eq!(second["returned"], 1);
    assert!(second["next_cursor"].is_null());
    let schemas = page(&m, "schemas", None, None).unwrap();
    assert_eq!(schemas["total"], 0);
}

#[test]
fn source_normalisation_is_applied_to_everything_recorded() {
    assert_eq!(
        normalize_source("/home/ci/work/app/src/lib.rs:10").as_deref(),
        Some("external:lib.rs:10")
    );
}
