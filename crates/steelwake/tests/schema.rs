//! Derived schemas and validators: golden fixtures, boundaries, nested paths, no value echo.

#![allow(missing_docs, dead_code, unreachable_pub)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};
use steelwake::Patch;
use steelwake::prelude::*;
use steelwake::schema::SchemaContext;

#[derive(Debug, Deserialize, Schema, Validate)]
struct Address {
    #[validate(length(min = 5, max = 5))]
    zip: String,
}

#[derive(Debug, Deserialize, Schema)]
#[serde(rename_all = "snake_case")]
enum Role {
    Admin,
    #[serde(rename = "reader")]
    Viewer,
}

fn no_spaces(value: &str) -> std::result::Result<(), &'static str> {
    if value.contains(' ') {
        Err("must not contain spaces")
    } else {
        Ok(())
    }
}

#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateUser {
    #[validate(length(min = 3, max = 100), custom = "no_spaces")]
    #[schema(description = "Display name")]
    name: String,
    #[validate(email)]
    email: String,
    #[validate(range(min = 18, max = 120))]
    age: Option<u8>,
    #[validate(length(min = 8))]
    #[schema(write_only)]
    password: String,
    #[validate(pattern = "^[a-z0-9_]+$")]
    handle_name: String,
    #[serde(default)]
    #[validate(length(max = 3))]
    tags: Vec<String>,
    #[validate(nested)]
    address: Address,
    #[validate(nested)]
    others: Vec<Address>,
    role: Role,
    score: f64,
}

fn valid() -> CreateUser {
    CreateUser {
        name: "Ada".into(),
        email: "ada@example.com".into(),
        age: Some(36),
        password: "correct horse".into(),
        handle_name: "ada_l".into(),
        tags: vec![],
        address: Address {
            zip: "12345".into(),
        },
        others: vec![],
        role: Role::Admin,
        score: 1.0,
    }
}

fn components<T: Schema>() -> BTreeMap<String, Value> {
    let mut cx = SchemaContext::new();
    let _ = T::schema(&mut cx);
    cx.finish()
        .unwrap()
        .into_iter()
        .map(|(k, v)| (k, v.to_json()))
        .collect()
}

#[test]
fn derived_schema_matches_the_golden_fixture() {
    let actual = serde_json::to_value(components::<CreateUser>()).unwrap();
    let golden: Value =
        serde_json::from_str(include_str!("fixtures/create_user.schema.json")).unwrap();
    assert_eq!(
        actual,
        golden,
        "actual:\n{}",
        serde_json::to_string_pretty(&actual).unwrap()
    );
}

#[test]
fn schema_output_is_deterministic() {
    let a = serde_json::to_string(&components::<CreateUser>()).unwrap();
    let b = serde_json::to_string(&components::<CreateUser>()).unwrap();
    assert_eq!(a, b);
}

#[test]
fn a_valid_value_passes() {
    assert!(valid().validate().is_ok());
}

fn issues(user: &CreateUser) -> Vec<(String, String, String)> {
    user.validate()
        .unwrap_err()
        .into_iter()
        .map(|i| (i.path, i.code.into_owned(), i.message.into_owned()))
        .collect()
}

#[test]
fn length_boundaries_count_unicode_scalar_values() {
    let mut user = valid();
    for (name, ok) in [
        ("ab", false),
        ("abc", true),
        ("日本語", true),
        ("👍👍👍", true),
        (&"x".repeat(100), true),
        (&"x".repeat(101), false),
    ] {
        user.name = name.to_owned();
        assert_eq!(
            user.validate().is_ok(),
            ok,
            "{} chars",
            name.chars().count()
        );
    }
    user.name = "a b".into();
    assert_eq!(
        issues(&user),
        [(
            "name".into(),
            "custom".into(),
            "must not contain spaces".into()
        )]
    );
}

#[test]
fn range_boundaries_are_inclusive_and_optional_values_may_be_absent() {
    let mut user = valid();
    for (age, ok) in [
        (Some(17), false),
        (Some(18), true),
        (Some(120), true),
        (Some(121), false),
        (None, true),
    ] {
        user.age = age;
        assert_eq!(user.validate().is_ok(), ok, "{age:?}");
    }
}

#[test]
fn collection_length_email_and_pattern() {
    let mut user = valid();
    user.tags = vec!["a".into(); 4];
    user.email = "not-an-email".into();
    user.handle_name = "Bad Handle".into();
    assert_eq!(
        issues(&user),
        [
            (
                "email".into(),
                "email".into(),
                "must be a valid email address".into()
            ),
            (
                "handleName".into(),
                "pattern".into(),
                "has an invalid format".into()
            ),
            (
                "tags".into(),
                "length".into(),
                "must be at most 3 items".into()
            ),
        ],
        "issues follow field declaration order and use serialised (camelCase) names"
    );
}

#[test]
fn nested_paths_are_deterministic() {
    let mut user = valid();
    user.address.zip = "1".into();
    user.others = vec![
        Address {
            zip: "12345".into(),
        },
        Address { zip: "".into() },
    ];
    let found = issues(&user);
    assert_eq!(
        found.iter().map(|(p, ..)| p.as_str()).collect::<Vec<_>>(),
        ["address.zip", "others[1].zip"]
    );
    assert_eq!(found[0].2, "must be between 5 and 5 characters");
}

#[test]
fn rejected_values_are_never_echoed() {
    let mut user = valid();
    user.password = "pw12345".into(); // 7 chars: one short
    user.email = "hunter2@@".into();
    user.name = "secret name".into();
    let rendered = format!("{:?}", user.validate().unwrap_err());
    for leaked in ["pw12345", "hunter2", "secret name"] {
        assert!(!rendered.contains(leaked), "{leaked} leaked in {rendered}");
    }
    assert!(rendered.contains("password"));
}

#[test]
fn required_and_nullable_are_distinct() {
    let schema = &components::<CreateUser>()["CreateUser"];
    let required: Vec<_> = schema["required"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(!required.contains(&"age"), "Option fields are not required");
    assert!(
        !required.contains(&"tags"),
        "serde(default) fields are not required"
    );
    assert!(required.contains(&"role"));
    assert_eq!(
        schema["properties"]["age"]["type"],
        json!(["integer", "null"])
    );
    assert_eq!(schema["properties"]["tags"]["type"], json!("array"));
}

#[test]
fn password_is_write_only_and_enum_names_follow_serde() {
    let all = components::<CreateUser>();
    assert_eq!(
        all["CreateUser"]["properties"]["password"]["writeOnly"],
        json!(true)
    );
    assert_eq!(all["Role"]["enum"], json!(["admin", "reader"]));
}

#[derive(Debug, Deserialize, Schema, Validate)]
struct Node {
    #[validate(length(max = 4))]
    label: String,
    #[validate(nested)]
    children: Vec<Node>,
}

#[test]
fn recursive_types_terminate_and_validate_with_indexed_paths() {
    let all = components::<Node>();
    assert_eq!(
        all["Node"]["properties"]["children"]["items"],
        json!({"$ref": "#/components/schemas/Node"})
    );
    let tree = Node {
        label: "root".into(),
        children: vec![Node {
            label: "ok".into(),
            children: vec![Node {
                label: "too long".into(),
                children: vec![],
            }],
        }],
    };
    let found = tree.validate().unwrap_err();
    assert_eq!(found[0].path, "children[0].children[0].label");
}

mod other {
    use super::{Deserialize, Schema};
    #[derive(Deserialize, Schema)]
    pub struct Address {
        pub line: String,
    }
}

#[derive(Deserialize, Schema)]
struct Clash {
    a: Address,
    b: other::Address,
}

#[test]
fn two_types_with_one_schema_name_are_a_reported_collision() {
    #[derive(Deserialize, Schema)]
    #[schema(name = "OtherAddress")]
    struct Renamed {
        #[allow(dead_code)]
        line: String,
    }

    let mut cx = SchemaContext::new();
    let _ = Clash::schema(&mut cx);
    let errors = cx.finish().unwrap_err();
    assert!(errors[0].contains("both named `Address`"), "{errors:?}");

    let mut cx = SchemaContext::new();
    let _ = Renamed::schema(&mut cx);
    let _ = Address::schema(&mut cx);
    assert!(cx.finish().is_ok());
}

#[test]
fn skip_attributes_map_to_read_and_write_only() {
    #[derive(Deserialize, Schema)]
    struct Mixed {
        #[serde(skip_deserializing, default)]
        id: u64,
        #[serde(skip_serializing, default)]
        secret: String,
        #[serde(skip)]
        #[allow(dead_code)]
        internal: String,
        name: String,
    }
    let p = &components::<Mixed>()["Mixed"];
    assert_eq!(p["properties"]["id"]["readOnly"], json!(true));
    assert_eq!(p["properties"]["secret"]["writeOnly"], json!(true));
    assert!(p["properties"].get("internal").is_none());
    assert_eq!(p["required"], json!(["name"]));
}

#[test]
fn numeric_ranges_are_exact_for_large_integers_and_reject_nan() {
    #[derive(Deserialize, Schema, Validate)]
    struct N {
        #[validate(range(min = 0, max = 9007199254740993))]
        big: i64,
        #[validate(range(min = 0.5, max = 1.5))]
        ratio: f64,
    }
    assert!(
        N {
            big: 9_007_199_254_740_993,
            ratio: 1.0
        }
        .validate()
        .is_ok()
    );
    assert!(
        N {
            big: 9_007_199_254_740_994,
            ratio: 1.0
        }
        .validate()
        .is_err(),
        "exact integer comparison past 2^53"
    );
    assert!(
        N {
            big: 1,
            ratio: f64::NAN
        }
        .validate()
        .is_err()
    );
    assert!(N { big: 1, ratio: 0.5 }.validate().is_ok());
    assert!(N { big: 1, ratio: 1.5 }.validate().is_ok());
    assert!(N { big: 1, ratio: 1.6 }.validate().is_err());
}

#[tokio::test]
async fn validated_body_maps_failures_to_422_and_malformed_json_to_400() {
    let mut app = App::new();
    app.post("/users", |ValidatedBody(user): ValidatedBody<CreateUser>| async move { Json(json!({"name": user.name})) }).unwrap();
    let running = app.build().await.unwrap();
    let client = steelwake_testing_client(&running);

    let good = json!({
        "name": "Ada", "email": "ada@example.com", "password": "correct horse", "handleName": "ada",
        "address": {"zip": "12345"}, "others": [], "role": "admin", "score": 2.5
    });
    assert_eq!(
        client
            .post("/users")
            .json(&good)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let mut bad = good.clone();
    bad["name"] = json!("x");
    bad["password"] = json!("tiny-pw");
    bad["address"]["zip"] = json!("9");
    let res = client.post("/users").json(&bad).send().await.unwrap();
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = res.json().unwrap();
    assert_eq!(body["code"], "SWK-E150");
    let paths: Vec<_> = body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["name", "password", "address.zip"]);
    assert!(!res_text(&body).contains("tiny-pw"));

    let mut unknown = good.clone();
    unknown["extra"] = json!(1);
    assert_eq!(
        client
            .post("/users")
            .json(&unknown)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "deny_unknown_fields is a shape error (422), not malformed JSON"
    );

    let malformed = client
        .post("/users")
        .header("content-type", "application/json")
        .body("{nope")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
}

fn res_text(body: &Value) -> String {
    body.to_string()
}

fn steelwake_testing_client(app: &steelwake::RunningApp) -> steelwake_testing::TestClient {
    steelwake_testing::TestClient::new(app)
}

#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
struct ChangeUser {
    #[serde(default)]
    #[validate(length(min = 2, max = 8))]
    nickname: Patch<String>,
    #[serde(default)]
    #[validate(range(min = 1, max = 5))]
    level: Patch<u8>,
    #[validate(length(min = 2))]
    name: Option<String>,
}

#[test]
fn a_patch_field_is_optional_and_nullable_in_the_schema() {
    let schema = &components::<ChangeUser>()["ChangeUser"];
    assert!(
        schema
            .get("required")
            .is_none_or(|r| r.as_array().unwrap().is_empty()),
        "no field of a patch body is required: {schema}"
    );
    assert_eq!(
        schema["properties"]["nickname"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(schema["properties"]["nickname"]["minLength"], json!(2));
    assert_eq!(
        schema["properties"]["level"]["type"],
        json!(["integer", "null"])
    );
    assert_eq!(schema["properties"]["level"]["maximum"], json!(5));
}

#[test]
fn a_patch_field_is_validated_only_when_it_carries_a_value() {
    let parse = |body: Value| serde_json::from_value::<ChangeUser>(body).unwrap();
    assert!(
        parse(json!({})).validate().is_ok(),
        "absent: nothing to check"
    );
    assert!(
        parse(json!({"nickname": null, "level": null}))
            .validate()
            .is_ok(),
        "null: nothing to check"
    );
    assert!(
        parse(json!({"nickname": "ada", "level": 3}))
            .validate()
            .is_ok()
    );
    let issues: Vec<_> = parse(json!({"nickname": "a", "level": 9}))
        .validate()
        .unwrap_err()
        .into_iter()
        .map(|i| i.path)
        .collect();
    assert_eq!(issues, ["nickname", "level"]);
}

#[test]
fn a_patch_body_tells_absent_from_null_from_a_value() {
    let parse = |body: Value| serde_json::from_value::<ChangeUser>(body).unwrap();
    assert!(parse(json!({})).nickname.is_absent());
    assert_eq!(parse(json!({"nickname": null})).nickname, Patch::Null);
    assert_eq!(
        parse(json!({"nickname": "ada"})).nickname,
        Patch::Value("ada".to_owned())
    );
    // The plain `Option` next to it cannot make that distinction, which is why `Patch` exists.
    assert_eq!(parse(json!({"name": null})).name, parse(json!({})).name);
    assert!(
        serde_json::from_value::<ChangeUser>(json!({"nickname": 5})).is_err(),
        "a wrong type is not null"
    );
}
