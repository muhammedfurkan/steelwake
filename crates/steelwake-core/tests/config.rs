//! Typed configuration: precedence, typing, diagnostics, redaction, isolation.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::json;
use steelwake_core::prelude::*;
use steelwake_core::{ConfigBuilder, ConfigSource, Secret, ServerSettings};
use steelwake_testing::TestClient;

fn vars<const N: usize>(pairs: [(&str, &str); N]) -> Vec<(String, String)> {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[derive(Debug, Deserialize)]
struct Name {
    name: String,
}

#[test]
fn precedence_matrix_over_every_subset_of_layers() {
    // Bit 0 = default, 1 = file, 2 = env, 3 = override. The highest set bit must win.
    for mask in 0u8..16 {
        let mut builder = ConfigBuilder::new().env_prefix("STEELWAKE");
        if mask & 1 != 0 {
            builder = builder.defaults(json!({"name": "default"}));
        }
        if mask & 2 != 0 {
            builder = builder.file_str("steelwake.toml", "name = \"file\"");
        }
        if mask & 4 != 0 {
            builder = builder.env_vars(vars([("STEELWAKE_NAME", "env")]));
        }
        if mask & 8 != 0 {
            builder = builder.set("name", "override");
        }
        let result = builder.load::<Name>();
        if mask == 0 {
            let errors = result.unwrap_err();
            assert_eq!(errors.diagnostics()[0].code, "SWK-E022", "mask {mask}");
            continue;
        }
        let (expected, source) = if mask & 8 != 0 {
            ("override", ConfigSource::Override)
        } else if mask & 4 != 0 {
            (
                "env",
                ConfigSource::Env {
                    var: "STEELWAKE_NAME".into(),
                    dotenv: false,
                },
            )
        } else if mask & 2 != 0 {
            (
                "file",
                ConfigSource::File {
                    name: "steelwake.toml".into(),
                    line: Some(1),
                },
            )
        } else {
            ("default", ConfigSource::Default)
        };
        let loaded = result.unwrap();
        assert_eq!(loaded.name, expected, "mask {mask:04b}");
        assert_eq!(loaded.source_of("name"), Some(&source), "mask {mask:04b}");
    }
}

#[derive(Debug, Deserialize)]
struct Nested {
    server: NestedServer,
}

#[derive(Debug, Deserialize)]
struct NestedServer {
    a: u32,
    b: u32,
    c: u32,
}

#[test]
fn layers_merge_per_leaf_not_per_table() {
    let loaded = ConfigBuilder::new()
        .defaults(json!({"server": {"a": 1, "b": 1, "c": 1}}))
        .file_str("f.toml", "[server]\nb = 2\nc = 2\n")
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_SERVER__C", "3")]))
        .load::<Nested>()
        .unwrap();
    assert_eq!(
        (loaded.server.a, loaded.server.b, loaded.server.c),
        (1, 2, 3)
    );
    assert_eq!(loaded.source_of("server.a"), Some(&ConfigSource::Default));
    assert_eq!(
        loaded.source_of("server.b"),
        Some(&ConfigSource::File {
            name: "f.toml".into(),
            line: Some(2)
        })
    );
    assert_eq!(
        loaded.source_of("server.c"),
        Some(&ConfigSource::Env {
            var: "STEELWAKE_SERVER__C".into(),
            dotenv: false
        })
    );
}

#[derive(Debug, Deserialize)]
struct Typed {
    text: String,
    port: u16,
    on: bool,
    ratio: f64,
    ids: Vec<u16>,
    maybe: Option<u16>,
    mode: Mode,
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Fast,
    Safe,
}

#[test]
fn environment_text_is_parsed_by_the_target_type() {
    let loaded = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([
            ("STEELWAKE_TEXT", "12345"), // a String field keeps digits as text
            ("STEELWAKE_PORT", "8080"),
            ("STEELWAKE_ON", "true"),
            ("STEELWAKE_RATIO", "0.5"),
            ("STEELWAKE_IDS", "1, 2,3"),
            ("STEELWAKE_MODE", "safe"),
            ("STEELWAKE_LABELS__team", "core"),
            ("UNRELATED", "ignored"),
        ]))
        .load::<Typed>()
        .unwrap();
    assert_eq!(loaded.text, "12345");
    assert_eq!((loaded.port, loaded.on, loaded.ratio), (8080, true, 0.5));
    assert_eq!(loaded.ids, [1, 2, 3]);
    assert_eq!(loaded.maybe, None);
    assert_eq!(loaded.mode, Mode::Safe);
    assert_eq!(loaded.labels["team"], "core");
    let _ = Mode::Fast;
}

#[test]
fn an_optional_value_can_come_from_the_environment() {
    #[derive(Deserialize)]
    struct C {
        maybe: Option<u16>,
    }
    let loaded = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_MAYBE", "7")]))
        .load::<C>()
        .unwrap();
    assert_eq!(loaded.maybe, Some(7));
    let none = ConfigBuilder::new()
        .file_str("f.toml", "")
        .load::<C>()
        .unwrap();
    assert_eq!(none.maybe, None);
}

fn typed_base() -> ConfigBuilder {
    ConfigBuilder::new().env_prefix("STEELWAKE").defaults(json!({
        "text": "t", "port": 80, "on": false, "ratio": 1.0, "ids": [], "maybe": null, "mode": "fast", "labels": {}
    }))
}

#[test]
fn invalid_values_name_the_key_the_source_and_never_the_value() {
    // (builder, key, source description fragment)
    let cases: Vec<(ConfigBuilder, &str, &str)> = vec![
        (
            typed_base().file_str("steelwake.toml", "\nport = 70000\n"),
            "port",
            "file steelwake.toml:2",
        ),
        (
            typed_base().file_str("steelwake.toml", "port = \"hunter2\""),
            "port",
            "file steelwake.toml:1",
        ),
        (
            typed_base().env_vars(vars([("STEELWAKE_PORT", "hunter2")])),
            "port",
            "env STEELWAKE_PORT",
        ),
        (
            typed_base().env_vars(vars([("STEELWAKE_PORT", "-1")])),
            "port",
            "env STEELWAKE_PORT",
        ),
        (
            typed_base().env_vars(vars([("STEELWAKE_ON", "hunter2")])),
            "on",
            "env STEELWAKE_ON",
        ),
        (
            typed_base().env_vars(vars([("STEELWAKE_RATIO", "hunter2")])),
            "ratio",
            "env STEELWAKE_RATIO",
        ),
        (
            typed_base().env_vars(vars([("STEELWAKE_IDS", "1,hunter2")])),
            "ids",
            "env STEELWAKE_IDS",
        ),
        (
            typed_base().env_vars(vars([("STEELWAKE_MODE", "hunter2")])),
            "mode",
            "env STEELWAKE_MODE",
        ),
        (typed_base().set("port", "hunter2"), "port", "override"),
    ];
    for (builder, key, source) in cases {
        let errors = builder.load::<Typed>().unwrap_err();
        let rendered = format!("{errors}{}", errors.to_json());
        assert!(!rendered.contains("hunter2"), "value leaked: {rendered}");
        let d = &errors.diagnostics()[0];
        assert_eq!(d.code, "SWK-E021", "{rendered}");
        assert!(
            d.key == key
                || d.key.starts_with(&format!("{key}."))
                || d.key.starts_with(&format!("{key}[")),
            "{} vs {key}",
            d.key
        );
        assert!(
            d.source.as_ref().unwrap().to_string().starts_with(source),
            "{:?} vs {source}",
            d.source
        );
    }
}

#[test]
fn missing_required_values_say_how_to_provide_them() {
    #[derive(Debug, Deserialize)]
    struct Db {
        url: Secret<String>,
    }
    #[derive(Debug, Deserialize)]
    struct C {
        #[allow(dead_code)]
        token: Secret<String>,
        db: Db,
    }
    let errors = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .load::<C>()
        .unwrap_err();
    let d = &errors.diagnostics()[0];
    assert_eq!((d.code, d.key.as_str()), ("SWK-E022", "token"));
    assert!(
        d.hint.as_deref().unwrap().contains("STEELWAKE_TOKEN"),
        "{d}"
    );

    let errors = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_TOKEN", "t"), ("STEELWAKE_DB__X", "y")]))
        .strict(false)
        .load::<C>()
        .unwrap_err();
    let d = &errors.diagnostics()[0];
    assert_eq!((d.code, d.key.as_str()), ("SWK-E022", "db.url"));
    assert!(
        d.hint.as_deref().unwrap().contains("STEELWAKE_DB__URL"),
        "{d}"
    );

    let ok = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([
            ("STEELWAKE_TOKEN", "t"),
            ("STEELWAKE_DB__URL", "postgres://x"),
        ]))
        .load::<C>()
        .unwrap();
    assert_eq!(ok.db.url.expose(), "postgres://x");
}

#[test]
fn unknown_keys_fail_in_strict_mode_with_their_sources_and_pass_when_lenient() {
    #[derive(Debug, Deserialize)]
    struct C {
        #[allow(dead_code)]
        known: u8,
        #[allow(dead_code)]
        free: BTreeMap<String, String>,
    }
    let build = || {
        ConfigBuilder::new()
            .env_prefix("STEELWAKE")
            .file_str(
                "steelwake.toml",
                "known = 1\n\nbogus = 2\n[free]\nanything = \"goes\"\n",
            )
            .env_vars(vars([
                ("STEELWAKE_ALSO_BOGUS", "1"),
                ("STEELWAKE_FREE__more", "ok"),
            ]))
    };
    let errors = build().load::<C>().unwrap_err();
    let got: Vec<_> = errors
        .diagnostics()
        .iter()
        .map(|d| {
            (
                d.code,
                d.key.as_str(),
                d.source.as_ref().map(ToString::to_string),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "SWK-E023",
                "also_bogus",
                Some("env STEELWAKE_ALSO_BOGUS".to_owned())
            ),
            (
                "SWK-E023",
                "bogus",
                Some("file steelwake.toml:3".to_owned())
            ),
        ],
        "free-form map keys are not unknown; both unknown keys are reported"
    );
    assert!(build().strict(false).load::<C>().is_ok());
}

#[test]
fn secrets_are_redacted_everywhere_but_expose() {
    #[derive(Debug, Deserialize, Serialize)]
    struct C {
        user: String,
        password: Secret<String>,
    }
    let loaded = ConfigBuilder::new()
        .file_str("steelwake.toml", "user = \"ada\"")
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_PASSWORD", "s3cr3t-value")]))
        .load::<C>()
        .unwrap();
    assert_eq!(loaded.password.expose(), "s3cr3t-value");
    for rendered in [
        format!("{loaded:?}"),
        format!("{:?}", *loaded),
        format!("{:#?}", loaded.password),
        format!("{}", loaded.password),
        serde_json::to_string(&*loaded).unwrap(),
        format!("{:?}", loaded.sources()),
    ] {
        assert!(!rendered.contains("s3cr3t-value"), "leaked: {rendered}");
    }
    assert!(
        serde_json::to_string(&*loaded)
            .unwrap()
            .contains("[REDACTED]")
    );
    assert_eq!(
        loaded.source_of("password"),
        Some(&ConfigSource::Env {
            var: "STEELWAKE_PASSWORD".into(),
            dotenv: false
        })
    );
}

#[test]
fn diagnostics_are_deterministic_regardless_of_input_order() {
    #[derive(Debug, Deserialize)]
    struct C {
        #[allow(dead_code)]
        port: u16,
    }
    let a = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .file_str("a.toml", "zeta = 1\nalpha = 2\nport = 1")
        .env_vars(vars([("STEELWAKE_MID", "x"), ("STEELWAKE_BETA", "y")]))
        .load::<C>()
        .unwrap_err();
    let b = ConfigBuilder::new()
        .env_vars(vars([("STEELWAKE_BETA", "y"), ("STEELWAKE_MID", "x")]))
        .env_prefix("STEELWAKE")
        .file_str("a.toml", "port = 1\nalpha = 2\nzeta = 1")
        .load::<C>()
        .unwrap_err();
    let keys: Vec<_> = a.diagnostics().iter().map(|d| d.key.as_str()).collect();
    assert_eq!(keys, ["alpha", "beta", "mid", "zeta"]);
    assert_eq!(
        a.diagnostics()
            .iter()
            .map(|d| (&d.key, d.code))
            .collect::<Vec<_>>(),
        b.diagnostics()
            .iter()
            .map(|d| (&d.key, d.code))
            .collect::<Vec<_>>()
    );
    // Same bytes for identical inputs; line numbers are real positions, so they follow the file text.
    let again = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .file_str("a.toml", "zeta = 1\nalpha = 2\nport = 1")
        .env_vars(vars([("STEELWAKE_MID", "x"), ("STEELWAKE_BETA", "y")]))
        .load::<C>()
        .unwrap_err();
    assert_eq!(a.to_json().to_string(), again.to_json().to_string());
    assert_eq!(
        a.to_json()["errors"][3]["source"],
        json!({"kind": "file", "name": "a.toml", "line": 1})
    );
}

#[test]
fn file_problems_carry_a_line_only_when_the_parser_gave_one() {
    #[derive(Debug, Deserialize)]
    struct C {
        #[allow(dead_code)]
        a: u8,
    }
    let errors = ConfigBuilder::new()
        .file_str("bad.toml", "a = 1\nb = \n")
        .load::<C>()
        .unwrap_err();
    let d = &errors.diagnostics()[0];
    assert_eq!(d.code, "SWK-E020");
    assert_eq!(
        d.source,
        Some(ConfigSource::File {
            name: "bad.toml".into(),
            line: Some(2)
        })
    );

    let missing = ConfigBuilder::new()
        .file("/definitely/not/here/steelwake.toml")
        .load::<C>()
        .unwrap_err();
    let d = &missing.diagnostics()[0];
    assert_eq!(d.code, "SWK-E020");
    assert_eq!(
        d.source, None,
        "no line is invented for a file that could not be read"
    );
    assert!(
        ConfigBuilder::new()
            .optional_file("/definitely/not/here/steelwake.toml")
            .defaults(json!({"a": 1}))
            .load::<C>()
            .is_ok()
    );
}

#[test]
fn real_files_are_read_and_named_by_path() {
    let dir = std::env::temp_dir().join(format!("steelwake-config-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("steelwake.toml");
    std::fs::write(&path, "name = \"from-disk\"\n").unwrap();
    let loaded = ConfigBuilder::new().file(&path).load::<Name>().unwrap();
    assert_eq!(loaded.name, "from-disk");
    assert_eq!(
        loaded.source_of("name"),
        Some(&ConfigSource::File {
            name: path.display().to_string(),
            line: Some(1)
        })
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[derive(Debug, Deserialize)]
struct DotenvConfig {
    name: String,
    other: String,
}

#[test]
fn dotenv_is_opt_in_and_real_environment_wins() {
    let dotenv = "STEELWAKE_NAME=from-dotenv\nSTEELWAKE_OTHER=\"quoted value\"\n";
    let without = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .file_str("f.toml", "name = \"file\"")
        .load::<Name>()
        .unwrap();
    assert_eq!(without.name, "file", "without .dotenv_str nothing is read");

    let loaded = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .dotenv_str(dotenv)
        .load::<DotenvConfig>()
        .unwrap();
    assert_eq!(
        (loaded.name.as_str(), loaded.other.as_str()),
        ("from-dotenv", "quoted value")
    );
    assert_eq!(
        loaded.source_of("name"),
        Some(&ConfigSource::Env {
            var: "STEELWAKE_NAME".into(),
            dotenv: true
        })
    );

    let real = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .dotenv_str(dotenv)
        .env_vars(vars([("STEELWAKE_NAME", "real")]))
        .load::<DotenvConfig>()
        .unwrap();
    assert_eq!(real.name, "real");
    assert_eq!(
        real.source_of("name"),
        Some(&ConfigSource::Env {
            var: "STEELWAKE_NAME".into(),
            dotenv: false
        })
    );

    let bad = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .dotenv_str("STEELWAKE_NAME=ok\nthis is not valid secret-ish\n")
        .load::<Name>()
        .unwrap_err();
    assert_eq!(bad.diagnostics()[0].code, "SWK-E024");
    assert!(bad.diagnostics()[0].message.contains("line 2"));
    assert!(!format!("{bad}").contains("secret-ish"));
}

#[test]
fn malformed_and_conflicting_environment_names_are_reported() {
    let empty_segment = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_A__", "1")]))
        .load::<Name>()
        .unwrap_err();
    assert_eq!(empty_segment.diagnostics()[0].code, "SWK-E024");

    let conflict = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_A", "1"), ("STEELWAKE_A__B", "2")]))
        .load::<Name>()
        .unwrap_err();
    let d = &conflict.diagnostics()[0];
    assert_eq!(d.code, "SWK-E024");
    assert!(d.message.contains("conflicts"), "{d}");

    let bad_override = ConfigBuilder::new()
        .set("a..b", 1)
        .load::<Name>()
        .unwrap_err();
    assert_eq!(bad_override.diagnostics()[0].code, "SWK-E024");
}

#[test]
fn tests_do_not_depend_on_or_touch_the_process_environment() {
    // `env_vars` is the only source here: the loader never consults the real environment itself.
    assert!(std::env::var("STEELWAKE_NAME").is_err());
    let loaded = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_NAME", "isolated")]))
        .load::<Name>()
        .unwrap();
    assert_eq!(loaded.name, "isolated");
    assert!(
        std::env::var("STEELWAKE_NAME").is_err(),
        "loading must not set process variables"
    );

    // `process_env` is an explicit, read-only snapshot; unrelated variables are ignored.
    let none = ConfigBuilder::new()
        .env_prefix("STEELWAKE_NEVER_SET_ZZZ")
        .process_env()
        .defaults(json!({"name": "d"}))
        .load::<Name>()
        .unwrap();
    assert_eq!(none.name, "d");
}

#[test]
fn errors_convert_to_one_startup_app_error_with_issues() {
    let errors = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_PORT", "x")]))
        .defaults(json!({"name": "n"}))
        .load::<Typed>()
        .unwrap_err();
    let error: AppError = errors.into();
    assert_eq!(error.code(), "SWK-E004");
    assert!(!error.issues().is_empty());
    assert!(error.issues().iter().all(|i| i.code.starts_with("SWK-E02")));
}

#[derive(Debug, Default, Deserialize)]
struct AppConfig {
    #[serde(default)]
    server: ServerSettings,
}

#[tokio::test]
async fn server_settings_from_file_and_env_configure_the_real_pipeline() {
    let loaded = ConfigBuilder::new()
        .file_str(
            "steelwake.toml",
            "[server]\nmax_body_bytes = 4096\nhandler_deadline_ms = 5000\n",
        )
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_SERVER__MAX_BODY_BYTES", "64")]))
        .load::<AppConfig>()
        .unwrap();
    assert_eq!(loaded.server.handler_deadline_ms, 5000);
    let config = loaded.into_inner().server.into_config().unwrap();
    assert_eq!(config.max_body_bytes, 64, "environment beat the file");
    assert_eq!(config.handler_deadline, std::time::Duration::from_secs(5));

    let mut app = App::with_config(config);
    app.post("/echo", |Body(v): Body<serde_json::Value>| async move {
        Json(v)
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let small = client
        .post("/echo")
        .json(&json!({"a": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(small.status(), StatusCode::OK);
    let big = client
        .post("/echo")
        .json(&json!({"a": "x".repeat(200)}))
        .send()
        .await
        .unwrap();
    assert_eq!(big.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[test]
fn invalid_server_limits_fail_before_listen_as_startup_errors() {
    for (key, value) in [
        ("max_in_flight", json!(0)),
        ("max_header_bytes", json!(100)),
        ("handler_deadline_ms", json!(0)),
        ("max_body_bytes", json!(0)),
    ] {
        let loaded = ConfigBuilder::new()
            .set(&format!("server.{key}"), value)
            .load::<AppConfig>()
            .unwrap();
        let error = loaded.into_inner().server.into_config().unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{key}");
    }
    // A negative or non-numeric limit never reaches validation: it is a typed diagnostic.
    let errors = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_SERVER__MAX_IN_FLIGHT", "-5")]))
        .load::<AppConfig>()
        .unwrap_err();
    assert_eq!(errors.diagnostics()[0].code, "SWK-E021");
    assert_eq!(errors.diagnostics()[0].key, "server.max_in_flight");
    // Unknown server keys fail in strict mode (a typo must not silently keep the default).
    let typo = ConfigBuilder::new()
        .file_str("steelwake.toml", "[server]\nmax_body_byte = 1\n")
        .load::<AppConfig>()
        .unwrap_err();
    assert_eq!(typo.diagnostics()[0].code, "SWK-E023");
}

#[test]
fn a_port_out_of_range_is_rejected_by_its_type() {
    #[derive(Debug, Deserialize)]
    struct C {
        #[allow(dead_code)]
        port: u16,
    }
    let errors = ConfigBuilder::new()
        .env_prefix("STEELWAKE")
        .env_vars(vars([("STEELWAKE_PORT", "70000")]))
        .load::<C>()
        .unwrap_err();
    assert_eq!(errors.diagnostics()[0].code, "SWK-E021");
}
