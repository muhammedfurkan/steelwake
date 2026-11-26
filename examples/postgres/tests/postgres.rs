//! The users API over real HTTP against a disposable PostgreSQL. Fails (does not skip) without the
//! PostgreSQL server binaries; see `steelwake_postgres::testing`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::process::Command;
use std::time::{Duration, Instant};

use example_postgres::{User, UserPage, app, migrations};
use serde_json::{Value, json};
use steelwake::prelude::*;
use steelwake_postgres::sqlx;
use steelwake_postgres::testing::TestPostgres;
use steelwake_postgres::{Postgres, PostgresConfig};
use steelwake_testing::TestServer;

fn database() -> TestPostgres {
    TestPostgres::start().expect(
        "a local PostgreSQL is required: put initdb/pg_ctl on PATH or set STEELWAKE_PG_BIN_DIR",
    )
}

fn config(db: &TestPostgres) -> PostgresConfig {
    let mut config = PostgresConfig::new(db.url("postgres"));
    config.application_name = "users-api".into();
    config.auto_migrate = true;
    config
}

async fn start(db: &TestPostgres) -> TestServer {
    TestServer::start(app(config(db)).unwrap()).await.unwrap()
}

async fn admin(db: &TestPostgres) -> Postgres {
    let mut config = PostgresConfig::new(db.url("postgres"));
    config.application_name = "admin".into();
    Postgres::connect(&config).await.unwrap()
}

async fn create(server: &TestServer, email: &str, name: &str) -> steelwake_testing::TestResponse {
    server
        .post("/users")
        .json(&json!({"email": email, "name": name}))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn crud_over_http() {
    let db = database();
    let server = start(&db).await;

    let created = create(&server, "ada@example.com", "Ada").await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let ada = created.json::<User>().unwrap();
    assert_eq!(
        (ada.email.as_str(), ada.name.as_str()),
        ("ada@example.com", "Ada")
    );

    let fetched = server
        .get(&format!("/users/{}", ada.id))
        .send()
        .await
        .unwrap();
    assert_eq!(fetched.json::<User>().unwrap(), ada);

    let patched = server
        .request(Method::PATCH, &format!("/users/{}", ada.id))
        .json(&json!({"name": "Ada L."}))
        .send()
        .await
        .unwrap();
    assert_eq!(patched.status(), StatusCode::OK);
    assert_eq!(patched.json::<User>().unwrap().name, "Ada L.");
    let untouched = server
        .request(Method::PATCH, &format!("/users/{}", ada.id))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        untouched.json::<User>().unwrap().name,
        "Ada L.",
        "an empty patch changes nothing"
    );

    let listed = server
        .get("/users")
        .send()
        .await
        .unwrap()
        .json::<UserPage>()
        .unwrap();
    assert_eq!(listed.items.len(), 1);
    assert!(listed.next_after.is_none());

    let deleted = server
        .request(Method::DELETE, &format!("/users/{}", ada.id))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);
    for response in [
        server
            .get(&format!("/users/{}", ada.id))
            .send()
            .await
            .unwrap(),
        server
            .request(Method::DELETE, &format!("/users/{}", ada.id))
            .send()
            .await
            .unwrap(),
        server
            .request(Method::PATCH, "/users/424242")
            .json(&json!({"name": "x"}))
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.json::<Value>().unwrap()["code"], "SWK-E120");
    }
    assert_eq!(server.get("/health").send().await.unwrap().text(), "ok");
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_input_is_rejected_before_the_database() {
    let db = database();
    let server = start(&db).await;
    for (body, field) in [
        (json!({"email": "not-an-email", "name": "A"}), "email"),
        (json!({"email": "a@b.io", "name": ""}), "name"),
        (json!({"email": "a@b.io", "name": "x".repeat(101)}), "name"),
    ] {
        let response = server.post("/users").json(&body).send().await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}"
        );
        assert_eq!(
            response.json::<Value>().unwrap()["errors"][0]["path"],
            field
        );
    }
    let extra = server
        .post("/users")
        .json(&json!({"email": "a@b.io", "name": "A", "admin": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(extra.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let malformed = server
        .post("/users")
        .header("content-type", "application/json")
        .body("{nope")
        .send()
        .await
        .unwrap();
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    let none: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(admin(&db).await.pool())
        .await
        .unwrap();
    assert_eq!(none, 0);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn a_duplicate_email_is_a_409_naming_the_field_and_hiding_the_schema() {
    let db = database();
    let server = start(&db).await;
    assert_eq!(
        create(&server, "dup@example.com", "First").await.status(),
        StatusCode::CREATED
    );
    for email in ["dup@example.com", "DUP@Example.COM"] {
        let response = create(&server, email, "Second").await;
        assert_eq!(response.status(), StatusCode::CONFLICT, "{email}");
        assert_eq!(
            response.header("content-type"),
            Some("application/problem+json")
        );
        let body = response.json::<Value>().unwrap();
        assert_eq!(body["code"], "SWK-E130");
        assert_eq!(body["errors"][0]["path"], "email");
        assert_eq!(body["errors"][0]["code"], "unique");
        let text = body.to_string().to_lowercase();
        for leaked in [
            "users_email_key",
            "insert",
            "constraint",
            "sqlstate",
            "23505",
            "postgres",
        ] {
            assert!(!text.contains(leaked), "`{leaked}` leaked into {text}");
        }
    }
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(admin(&db).await.pool())
        .await
        .unwrap();
    assert_eq!(n, 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_duplicate_creates_yield_exactly_one_winner() {
    let db = database();
    let server = start(&db).await;
    let mut tasks = Vec::new();
    for i in 0..12 {
        let request = server
            .post("/users")
            .json(&json!({"email": "race@example.com", "name": format!("racer {i}")}));
        tasks.push(tokio::spawn(async move {
            request.send().await.unwrap().status()
        }));
    }
    let mut statuses = Vec::new();
    for task in tasks {
        statuses.push(task.await.unwrap());
    }
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::CREATED)
            .count(),
        1,
        "{statuses:?}"
    );
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count(),
        11,
        "{statuses:?}"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn keyset_pagination_visits_every_user_once_even_while_users_are_added() {
    let db = database();
    let server = start(&db).await;
    for i in 0..25 {
        assert_eq!(
            create(
                &server,
                &format!("user{i:02}@example.com"),
                &format!("User {i}")
            )
            .await
            .status(),
            StatusCode::CREATED
        );
    }
    let mut ids = Vec::new();
    let mut after: Option<i64> = None;
    let mut pages = 0;
    loop {
        let path = match after {
            Some(a) => format!("/users?limit=10&after={a}"),
            None => "/users?limit=10".to_owned(),
        };
        let page = server
            .get(&path)
            .send()
            .await
            .unwrap()
            .json::<UserPage>()
            .unwrap();
        pages += 1;
        assert!(page.items.len() <= 10);
        ids.extend(page.items.iter().map(|u| u.id));
        if pages == 1 {
            // A user created between pages shows up later; nobody is repeated or skipped.
            assert_eq!(
                create(&server, "late@example.com", "Late").await.status(),
                StatusCode::CREATED
            );
        }
        after = page.next_after;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(
        ids.len(),
        26,
        "25 original users plus the late one: {ids:?}"
    );
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "strictly increasing, so no duplicates: {ids:?}"
    );
    assert_eq!(pages, 3);
    for bad in [
        "/users?limit=0",
        "/users?limit=101",
        "/users?limit=-1",
        "/users?after=abc",
        "/users?surprise=1",
    ] {
        let status = server.get(bad).send().await.unwrap().status();
        assert!(
            status == StatusCode::UNPROCESSABLE_ENTITY || status == StatusCode::BAD_REQUEST,
            "{bad}: {status}"
        );
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn the_bulk_insert_is_atomic_a_conflict_rolls_everything_back() {
    let db = database();
    let server = start(&db).await;
    assert_eq!(
        create(&server, "existing@example.com", "Existing")
            .await
            .status(),
        StatusCode::CREATED
    );
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users")
            .fetch_one(admin(&db).await.pool())
            .await
            .unwrap()
    };

    let conflicting = json!({"users": [
        {"email": "one@example.com", "name": "One"},
        {"email": "two@example.com", "name": "Two"},
        {"email": "EXISTING@example.com", "name": "Clash"},
        {"email": "four@example.com", "name": "Four"},
    ]});
    let response = server
        .post("/users/bulk")
        .json(&conflicting)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        count().await,
        1,
        "none of the first two users survived the rollback"
    );

    let invalid = json!({"users": [{"email": "ok@example.com", "name": "Ok"}, {"email": "bad", "name": "Bad"}]});
    assert_eq!(
        server
            .post("/users/bulk")
            .json(&invalid)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(count().await, 1);

    let fine = json!({"users": [{"email": "a1@example.com", "name": "A1"}, {"email": "a2@example.com", "name": "A2"}]});
    let created = server.post("/users/bulk").json(&fine).send().await.unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    assert_eq!(created.json::<Vec<User>>().unwrap().len(), 2);
    assert_eq!(count().await, 3);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn hostile_strings_are_stored_as_data() {
    let db = database();
    let server = start(&db).await;
    let name = "Robert'); DROP TABLE users;--";
    let created = create(&server, "bobby@example.com", name).await;
    assert_eq!(created.status(), StatusCode::CREATED);
    let id = created.json::<User>().unwrap().id;
    let back = server
        .get(&format!("/users/{id}"))
        .send()
        .await
        .unwrap()
        .json::<User>()
        .unwrap();
    assert_eq!(back.name, name);
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_name = 'users'",
    )
    .fetch_one(admin(&db).await.pool())
    .await
    .unwrap();
    assert_eq!(tables, 1);
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn pool_exhaustion_is_a_fast_503_with_retry_after_then_recovers() {
    let db = database();
    let mut config = config(&db);
    config.max_connections = 2;
    config.acquire_timeout_ms = 300;
    let mut app = app(config).unwrap();
    app.get("/hold", |Service(pg): Service<Postgres>| async move {
        let _connection = pg
            .pool()
            .acquire()
            .await
            .map_err(steelwake_postgres::map_error)?;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        Ok::<_, AppError>("held")
    })
    .unwrap();
    let server = TestServer::start(app).await.unwrap();

    let holders: Vec<_> = (0..2)
        .map(|_| {
            let request = server.get("/hold");
            tokio::spawn(async move { request.send().await.unwrap().status() })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let started = Instant::now();
    let rejected = server.get("/users").send().await.unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(rejected.header("retry-after"), Some("1"));
    assert_eq!(rejected.json::<Value>().unwrap()["code"], "SWK-E180");
    for holder in holders {
        assert_eq!(holder.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(
        server.get("/users").send().await.unwrap().status(),
        StatusCode::OK,
        "recovered"
    );
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn internal_database_errors_never_reach_the_client_and_secrets_stay_secret() {
    const CANARY: &str = "CANARY-dbpw-31f0";
    let db = database();
    let mut config = PostgresConfig::new(format!(
        "postgres://steelwake_test:{CANARY}@127.0.0.1:{}/postgres",
        db.port()
    ));
    config.auto_migrate = true;
    assert!(!format!("{config:?}").contains(CANARY));
    let mut app = app(config).unwrap();
    app.get("/broken", |Service(pg): Service<Postgres>| async move {
        sqlx::query("SELECT nonexistent_column FROM users")
            .execute(pg.pool())
            .await
            .map_err(steelwake_postgres::map_error)?;
        Ok::<_, AppError>("never")
    })
    .unwrap();
    let server = TestServer::start(app).await.unwrap();
    let response = server.get("/broken").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let text = response.text();
    for leaked in [
        CANARY,
        "nonexistent_column",
        "users",
        "SELECT",
        "127.0.0.1",
        "postgres",
    ] {
        assert!(!text.contains(leaked), "`{leaked}` leaked: {text}");
    }
    server.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_fails_with_a_safe_error_when_the_database_is_unreachable() {
    const CANARY: &str = "CANARY-dbpw-8e22";
    let mut config = PostgresConfig::new(format!("postgres://app:{CANARY}@127.0.0.1:1/appdb"));
    config.connect_timeout_ms = 1500;
    let started = Instant::now();
    let error = app(config).unwrap().build().await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(error.code(), "SWK-E009");
    let text = format!("{error} {error:?} {}", error.detail());
    assert!(!text.contains(CANARY) && !text.contains("appdb"), "{text}");
}

#[tokio::test]
async fn shutdown_closes_every_database_connection() {
    let db = database();
    let admin = admin(&db).await;
    let server = start(&db).await;
    assert_eq!(
        create(&server, "s@example.com", "S").await.status(),
        StatusCode::CREATED
    );
    let open = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'users-api'",
        )
        .fetch_one(admin.pool())
        .await
        .unwrap()
    };
    assert!(open().await >= 1);
    server.shutdown().await.unwrap();
    let started = Instant::now();
    while open().await > 0 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "connections stayed open after shutdown"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn migrate(db: &TestPostgres, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_example-postgres-migrate"));
    command
        .args(args)
        .env("DATABASE_URL", db.url("postgres"))
        .env_remove("STEELWAKE_ENV");
    for (k, v) in env {
        command.env(k, v);
    }
    command.output().unwrap()
}

#[tokio::test]
async fn the_explicit_migration_command_reports_applies_repeats_and_guards_production() {
    let db = database();
    let status = migrate(&db, &["status"], &[]);
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("pending"));

    // Production: refused unless it is done on purpose.
    let refused = migrate(&db, &["up"], &[("STEELWAKE_ENV", "production")]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("--allow-production"));
    let none: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_name = 'users'",
    )
    .fetch_one(admin(&db).await.pool())
    .await
    .unwrap();
    assert_eq!(none, 0, "the refused run changed nothing");

    let first = migrate(&db, &["up"], &[]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(String::from_utf8_lossy(&first.stdout).contains("applied [1]"));
    let again = migrate(&db, &["up"], &[]);
    assert!(String::from_utf8_lossy(&again.stdout).contains("applied []; 1 already applied"));
    assert!(String::from_utf8_lossy(&migrate(&db, &["status"], &[]).stdout).contains("applied"));
    let allowed = migrate(
        &db,
        &["up", "--allow-production"],
        &[("STEELWAKE_ENV", "production")],
    );
    assert!(allowed.status.success());
    assert_eq!(migrate(&db, &["wat"], &[]).status.code(), Some(2));
    assert_eq!(migrate(&db, &["up", "--force"], &[]).status.code(), Some(2));
    // Neither stdout nor stderr ever shows connection details.
    let all = [&first, &again, &refused]
        .map(|o| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        })
        .join("");
    assert!(
        !all.contains("127.0.0.1") && !all.contains("steelwake_test"),
        "{all}"
    );
    let _ = migrations();
}
