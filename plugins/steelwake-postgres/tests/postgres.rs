//! Against a real, disposable PostgreSQL (see `steelwake_postgres::testing`). These tests fail, they do not
//! skip, when the server binaries are missing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::error::Error as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sqlx::Row;
use steelwake_core::{App, AppError};
use steelwake_postgres::testing::TestPostgres;
use steelwake_postgres::{
    DbResultExt, MigrationError, Migrations, Postgres, PostgresConfig, constraint_of, install,
    map_error,
};

fn server() -> TestPostgres {
    TestPostgres::start().expect(
        "a local PostgreSQL is required: put initdb/pg_ctl on PATH or set STEELWAKE_PG_BIN_DIR",
    )
}

async fn connect(server: &TestPostgres, tweak: impl FnOnce(&mut PostgresConfig)) -> Postgres {
    let mut config = PostgresConfig::new(server.url("postgres"));
    config.application_name = "steelwake-test".into();
    tweak(&mut config);
    Postgres::connect(&config).await.unwrap()
}

fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = format!("{error} | {error:?}");
    let mut source = error.source();
    while let Some(s) = source {
        text.push_str(&format!(" | {s} | {s:?}"));
        source = s.source();
    }
    text
}

#[test]
fn configuration_is_validated_field_by_field_without_echoing_values() {
    type Tweak = Box<dyn Fn(&mut PostgresConfig)>;

    const CANARY: &str = "CANARY-pw-91ab";
    let good = PostgresConfig::new(format!("postgres://u:{CANARY}@db.internal:5432/app"));
    assert!(good.validate().is_ok());
    assert!(
        !format!("{good:?}").contains(CANARY),
        "Debug must redact the URL"
    );
    assert!(!serde_json::to_string(&good.url).unwrap().contains(CANARY));

    let cases: Vec<(&str, Tweak)> = vec![
        (
            "postgres.url",
            Box::new(|c| c.url = steelwake_core::Secret::new("mysql://x".into())),
        ),
        (
            "postgres.url",
            Box::new(|c| {
                c.url =
                    steelwake_core::Secret::new(format!("postgres://u:{CANARY}@host:notaport/db"));
            }),
        ),
        (
            "postgres.max_connections",
            Box::new(|c| c.max_connections = 0),
        ),
        (
            "postgres.max_connections",
            Box::new(|c| c.max_connections = 5000),
        ),
        (
            "postgres.min_connections",
            Box::new(|c| c.min_connections = 11),
        ),
        (
            "postgres.acquire_timeout_ms",
            Box::new(|c| c.acquire_timeout_ms = 0),
        ),
        (
            "postgres.connect_timeout_ms",
            Box::new(|c| c.connect_timeout_ms = 99_999_999),
        ),
        (
            "postgres.statement_timeout_ms",
            Box::new(|c| c.statement_timeout_ms = 0),
        ),
        (
            "postgres.application_name",
            Box::new(|c| c.application_name = "x".repeat(64)),
        ),
        (
            "postgres.application_name",
            Box::new(|c| c.application_name = "a\nb".into()),
        ),
        (
            "postgres.auto_migrate",
            Box::new(|c| {
                c.auto_migrate = true;
                c.production = true;
            }),
        ),
    ];
    for (path, tweak) in cases {
        let mut config = PostgresConfig::new(format!("postgres://u:{CANARY}@h:5432/d"));
        tweak(&mut config);
        let error = config.validate().unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{path}");
        assert!(
            error.issues().iter().any(|i| i.path == path),
            "{path}: {:?}",
            error.issues()
        );
        assert!(
            !chain(&error).contains(CANARY),
            "{path}: the URL leaked into the error"
        );
    }
    // Unknown keys are rejected when the config comes from JSON/TOML-like sources.
    let unknown: Result<PostgresConfig, _> =
        serde_json::from_str(r#"{"url":"postgres://h/d","max_connection":3}"#);
    assert!(unknown.is_err());
    let defaults: PostgresConfig = serde_json::from_str(r#"{"url":"postgres://h/d"}"#).unwrap();
    assert_eq!(
        (
            defaults.max_connections,
            defaults.auto_migrate,
            defaults.production
        ),
        (10, false, false)
    );
}

#[tokio::test]
async fn an_unreachable_database_fails_fast_with_a_safe_message() {
    const CANARY: &str = "CANARY-pw-77cd";
    let started = Instant::now();
    let mut config = PostgresConfig::new(format!("postgres://app:{CANARY}@127.0.0.1:1/appdb"));
    config.connect_timeout_ms = 1500;
    let error = Postgres::connect(&config).await.unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(error.code(), "SWK-E009");
    let text = chain(&error);
    assert!(
        !text.contains(CANARY) && !text.contains("appdb") && !text.contains("127.0.0.1:1"),
        "{text}"
    );

    // A black-hole address is bounded by connect_timeout_ms, not by the OS.
    let mut slow = PostgresConfig::new(format!("postgres://app:{CANARY}@10.255.255.1:5432/appdb"));
    slow.connect_timeout_ms = 500;
    slow.acquire_timeout_ms = 60_000;
    let started = Instant::now();
    let error = Postgres::connect(&slow).await.unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(error.code(), "SWK-E009");
    assert!(!chain(&error).contains(CANARY));
}

#[tokio::test]
async fn create_read_update_delete_with_bound_parameters() {
    let server = server();
    let pg = connect(&server, |_| {}).await;
    sqlx::query("CREATE TABLE notes (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL)")
        .execute(pg.pool())
        .await
        .db()
        .unwrap();

    let id: i64 = sqlx::query_scalar("INSERT INTO notes (body) VALUES ($1) RETURNING id")
        .bind("first")
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap();
    let body: String = sqlx::query_scalar("SELECT body FROM notes WHERE id = $1")
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(body, "first");
    let updated = sqlx::query("UPDATE notes SET body = $1 WHERE id = $2")
        .bind("second")
        .bind(id)
        .execute(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(updated.rows_affected(), 1);
    let body: String = sqlx::query_scalar("SELECT body FROM notes WHERE id = $1")
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(body, "second");
    let deleted = sqlx::query("DELETE FROM notes WHERE id = $1")
        .bind(id)
        .execute(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(deleted.rows_affected(), 1);
    let missing = sqlx::query_scalar::<_, String>("SELECT body FROM notes WHERE id = $1")
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(
        (missing.code(), missing.status().as_u16()),
        ("SWK-E120", 404)
    );

    // Hostile input is data, never SQL.
    let hostile = "x'); DROP TABLE notes; --";
    sqlx::query("INSERT INTO notes (body) VALUES ($1)")
        .bind(hostile)
        .execute(pg.pool())
        .await
        .db()
        .unwrap();
    let stored: String = sqlx::query_scalar("SELECT body FROM notes")
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(stored, hostile);
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_name = 'notes'",
    )
    .fetch_one(pg.pool())
    .await
    .db()
    .unwrap();
    assert_eq!(tables, 1);
    assert!(pg.ping().await.is_ok());
}

#[tokio::test]
async fn database_errors_become_safe_application_errors() {
    let server = server();
    let pg = connect(&server, |_| {}).await;
    sqlx::query("CREATE TABLE people (id BIGSERIAL PRIMARY KEY, email TEXT NOT NULL, age INT CHECK (age >= 0), team BIGINT REFERENCES people(id))")
        .execute(pg.pool()).await.db().unwrap();
    sqlx::query("CREATE UNIQUE INDEX people_email_key ON people (lower(email))")
        .execute(pg.pool())
        .await
        .db()
        .unwrap();
    sqlx::query("INSERT INTO people (email) VALUES ($1)")
        .bind("A@x.io")
        .execute(pg.pool())
        .await
        .db()
        .unwrap();

    let raw = sqlx::query("INSERT INTO people (email) VALUES ($1)")
        .bind("a@X.io")
        .execute(pg.pool())
        .await
        .unwrap_err();
    assert_eq!(
        constraint_of(&raw),
        Some("people_email_key"),
        "callers can map the constraint to a field"
    );
    let conflict = map_error(raw);
    assert_eq!(
        (conflict.code(), conflict.status().as_u16()),
        ("SWK-E130", 409)
    );
    assert!(
        !conflict.detail().contains("people")
            && !conflict.detail().to_lowercase().contains("insert"),
        "{}",
        conflict.detail()
    );

    let check = sqlx::query("INSERT INTO people (email, age) VALUES ('b@x.io', -1)")
        .execute(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(check.status().as_u16(), 422);
    let not_null = sqlx::query("INSERT INTO people (email) VALUES (NULL)")
        .execute(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(not_null.status().as_u16(), 422);
    let fk = sqlx::query("INSERT INTO people (email, team) VALUES ('c@x.io', 999)")
        .execute(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(fk.status().as_u16(), 409);
    let syntax = sqlx::query("SELEKT 1")
        .execute(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(syntax.status().as_u16(), 500);
    assert!(
        !syntax.detail().contains("SELEKT"),
        "SQL text never reaches the client: {}",
        syntax.detail()
    );
    assert!(
        syntax.source().is_some(),
        "the cause stays available to operators"
    );
}

#[tokio::test]
async fn transactions_commit_roll_back_on_error_panic_and_cancellation() {
    let server = server();
    let pg = connect(&server, |_| {}).await;
    sqlx::query("CREATE TABLE ledger (id BIGSERIAL PRIMARY KEY, memo TEXT NOT NULL UNIQUE)")
        .execute(pg.pool())
        .await
        .db()
        .unwrap();
    let count = |pg: Postgres| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM ledger")
            .fetch_one(pg.pool())
            .await
            .unwrap()
    };

    // Commit.
    pg.transaction(|tx| {
        Box::pin(async move {
            sqlx::query("INSERT INTO ledger (memo) VALUES ('a')")
                .execute(&mut *tx)
                .await
                .db()?;
            sqlx::query("INSERT INTO ledger (memo) VALUES ('b')")
                .execute(&mut *tx)
                .await
                .db()?;
            Ok(())
        })
    })
    .await
    .unwrap();
    assert_eq!(count(pg.clone()).await, 2);

    // A handler error rolls back everything done so far.
    let failed: Result<(), AppError> = pg
        .transaction(|tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO ledger (memo) VALUES ('c')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                Err(AppError::bad_request("changed my mind"))
            })
        })
        .await;
    assert_eq!(failed.unwrap_err().status().as_u16(), 400);
    assert_eq!(count(pg.clone()).await, 2);

    // A database conflict half way rolls the first statement back too.
    let conflict: Result<(), AppError> = pg
        .transaction(|tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO ledger (memo) VALUES ('d')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                sqlx::query("INSERT INTO ledger (memo) VALUES ('a')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                Ok(())
            })
        })
        .await;
    assert_eq!(conflict.unwrap_err().status().as_u16(), 409);
    assert_eq!(
        count(pg.clone()).await,
        2,
        "'d' was rolled back with the failed statement"
    );

    // A panic inside the closure still rolls back (the transaction is dropped) and the pool survives.
    let pg2 = pg.clone();
    let panicked = tokio::spawn(async move {
        pg2.transaction(|tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO ledger (memo) VALUES ('e')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                assert!(Instant::now().elapsed().as_secs() > 1_000_000, "boom");
                Ok(())
            })
        })
        .await
    })
    .await;
    assert!(panicked.unwrap_err().is_panic());
    assert_eq!(count(pg.clone()).await, 2);

    // Dropping the future (a cancelled request) rolls back and returns the connection to the pool.
    let slow = pg.transaction(|tx| {
        Box::pin(async move {
            sqlx::query("INSERT INTO ledger (memo) VALUES ('f')")
                .execute(&mut *tx)
                .await
                .db()?;
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(())
        })
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(300), slow)
            .await
            .is_err()
    );
    assert_eq!(count(pg.clone()).await, 2);
    assert!(pg.stats().size <= pg.stats().max);
}

#[tokio::test]
async fn pool_exhaustion_fails_fast_with_503_and_recovers() {
    let server = server();
    let pg = connect(&server, |c| {
        c.max_connections = 2;
        c.acquire_timeout_ms = 400;
    })
    .await;
    let first = pg.pool().acquire().await.unwrap();
    let second = pg.pool().acquire().await.unwrap();
    assert_eq!(pg.stats().idle, 0);

    let started = Instant::now();
    let error = pg.ping().await.unwrap_err();
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(300) && waited < Duration::from_secs(3),
        "{waited:?}"
    );
    assert_eq!((error.code(), error.status().as_u16()), ("SWK-E180", 503));
    assert!(error.headers().contains_key("retry-after"));
    let mapped = sqlx::query("SELECT 1")
        .execute(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(mapped.status().as_u16(), 503);

    drop(first);
    assert!(
        pg.ping().await.is_ok(),
        "a released connection serves the next request"
    );
    drop(second);
    assert!(pg.stats().size <= 2);
}

#[tokio::test]
async fn a_slow_query_hits_the_server_side_statement_timeout() {
    let server = server();
    let pg = connect(&server, |c| c.statement_timeout_ms = 300).await;
    let started = Instant::now();
    let error = sqlx::query("SELECT pg_sleep(5)")
        .execute(pg.pool())
        .await
        .db()
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!((error.code(), error.status().as_u16()), ("SWK-E181", 504));
    assert!(
        pg.ping().await.is_ok(),
        "the connection is usable after a cancelled statement"
    );
    let shown: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(shown, "300ms");
    let name: String = sqlx::query_scalar("SHOW application_name")
        .fetch_one(pg.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(name, "steelwake-test");
}

const V1: &str = "CREATE TABLE seed (n INT NOT NULL); INSERT INTO seed VALUES (1);";
const V2: &str = "CREATE TABLE extra (id INT PRIMARY KEY);";
static SET_A: &[(i64, &str, &str)] = &[(1, "seed", V1), (2, "extra", V2)];
static SET_TAMPERED: &[(i64, &str, &str)] = &[
    (
        1,
        "seed",
        "CREATE TABLE seed (n INT NOT NULL); INSERT INTO seed VALUES (999);",
    ),
    (2, "extra", V2),
];
static SET_ONLY_2: &[(i64, &str, &str)] = &[(2, "extra", V2)];
static SET_BROKEN: &[(i64, &str, &str)] = &[
    (1, "seed", V1),
    (2, "extra", V2),
    (
        3,
        "broken",
        "CREATE TABLE half (id INT); SELECT * FROM does_not_exist;",
    ),
];

#[tokio::test]
async fn migrations_apply_once_report_status_and_reject_tampering() {
    let server = server();
    let pg = connect(&server, |_| {}).await;
    let migrations = Migrations::embedded(SET_A);

    let before = migrations.status(&pg).await.unwrap();
    assert!(before.iter().all(|s| !s.applied));
    let first = migrations.up(&pg).await.unwrap();
    assert_eq!(
        (first.applied.clone(), first.already_applied),
        (vec![1, 2], 0)
    );
    let again = migrations.up(&pg).await.unwrap();
    assert_eq!(
        (again.applied.clone(), again.already_applied),
        (Vec::<i64>::new(), 2),
        "repeating changes nothing"
    );
    let seeded: i64 = sqlx::query_scalar("SELECT count(*) FROM seed")
        .fetch_one(pg.pool())
        .await
        .unwrap();
    assert_eq!(seeded, 1, "the seed row exists once");
    let status = migrations.status(&pg).await.unwrap();
    assert!(status.iter().all(|s| s.applied && !s.checksum_mismatch));
    assert_eq!(status[0].checksum.len(), 96, "SHA-384 hex");

    // The same SQL from files has the same checksums.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("0001_seed.sql"), V1).unwrap();
    std::fs::write(dir.path().join("0002_extra.sql"), V2).unwrap();
    let from_files = Migrations::from_dir(dir.path()).await.unwrap();
    let file_status = from_files.status(&pg).await.unwrap();
    assert_eq!(
        file_status.iter().map(|s| &s.checksum).collect::<Vec<_>>(),
        status.iter().map(|s| &s.checksum).collect::<Vec<_>>()
    );
    assert_eq!(from_files.up(&pg).await.unwrap().applied, Vec::<i64>::new());

    // A migration edited after it was applied is refused, and nothing changes.
    let tampered = Migrations::embedded(SET_TAMPERED);
    let flagged = tampered.status(&pg).await.unwrap();
    assert!(flagged[0].checksum_mismatch && !flagged[1].checksum_mismatch);
    assert!(matches!(
        tampered.up(&pg).await,
        Err(MigrationError::ChecksumMismatch(1))
    ));
    let seeded: i64 = sqlx::query_scalar("SELECT count(*) FROM seed")
        .fetch_one(pg.pool())
        .await
        .unwrap();
    assert_eq!(seeded, 1);

    // A database that is ahead of this build is refused too.
    let behind = Migrations::embedded(&SET_ONLY_2[..0]);
    assert!(matches!(
        behind.up(&pg).await,
        Err(MigrationError::MissingMigration(_))
    ));
}

#[tokio::test]
async fn a_failing_migration_rolls_back_cleanly_and_never_leaves_the_database_dirty() {
    let server = server();
    let pg = connect(&server, |_| {}).await;
    let broken = Migrations::embedded(SET_BROKEN);
    let error = broken.up(&pg).await.unwrap_err();
    let text = error.to_string();
    assert!(matches!(error, MigrationError::Database(_)), "{text}");
    assert!(
        text.contains("migration 3 failed") && text.contains("SQLSTATE 42P01"),
        "{text}"
    );
    assert!(
        !text.contains("127.0.0.1") && !text.contains("steelwake_test"),
        "{text}"
    );
    let half: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_name = 'half'",
    )
    .fetch_one(pg.pool())
    .await
    .unwrap();
    assert_eq!(half, 0, "the failed migration was rolled back");
    let status = broken.status(&pg).await.unwrap();
    assert_eq!(
        status
            .iter()
            .filter(|s| s.applied)
            .map(|s| s.version)
            .collect::<Vec<_>>(),
        vec![1, 2],
        "the earlier ones stayed applied"
    );
    // Fixing it (a new version) works.
    let fixed = Migrations::embedded(&[
        (1, "seed", V1),
        (2, "extra", V2),
        (4, "fixed", "CREATE TABLE half (id INT);"),
    ]);
    // v3 was never recorded, so the fixed set is a valid continuation.
    assert_eq!(fixed.up(&pg).await.unwrap().applied, vec![4]);
}

/// Regression: `SQLx` leaves its session-level advisory lock held when a migration fails, so the next run
/// on a different pooled connection used to wait for the statement timeout (30 s by default).
#[tokio::test]
async fn a_failed_migration_does_not_leave_the_advisory_lock_held() {
    let server = server();
    let pg = connect(&server, |c| c.max_connections = 4).await;
    for _ in 0..3 {
        Migrations::embedded(SET_BROKEN).up(&pg).await.unwrap_err();
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND granted",
        )
        .fetch_one(pg.pool())
        .await
        .unwrap();
        assert_eq!(held, 0, "the failed run released the migration lock");
    }
    let started = Instant::now();
    let fixed = Migrations::embedded(&[
        (1, "seed", V1),
        (2, "extra", V2),
        (4, "fixed", "CREATE TABLE half (id INT);"),
    ]);
    assert_eq!(fixed.up(&pg).await.unwrap().applied, vec![4]);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the next run did not wait on a leaked lock"
    );
}

#[tokio::test]
async fn concurrent_migration_runs_are_serialised_by_the_lock() {
    let server = server();
    let pg = connect(&server, |c| c.max_connections = 16).await;
    let migrations = Arc::new(Migrations::embedded(SET_A));
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let (pg, migrations) = (pg.clone(), Arc::clone(&migrations));
        tasks.push(tokio::spawn(async move { migrations.up(&pg).await }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let seeded: i64 = sqlx::query_scalar("SELECT count(*) FROM seed")
        .fetch_one(pg.pool())
        .await
        .unwrap();
    assert_eq!(seeded, 1, "the seed migration ran exactly once");
    let recorded: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE success")
        .fetch_one(pg.pool())
        .await
        .unwrap();
    assert_eq!(recorded, 2);
}

#[tokio::test]
async fn install_connects_at_build_runs_migrations_only_when_asked_and_closes_at_shutdown() {
    let server = server();
    let url = server.url("postgres");
    let admin = connect(&server, |c| c.application_name = "steelwake-admin".into()).await;
    let table_exists = |name: &'static str| {
        let admin = admin.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM information_schema.tables WHERE table_name = $1",
            )
            .bind(name)
            .fetch_one(admin.pool())
            .await
            .unwrap()
                == 1
        }
    };
    let app_connections = || {
        let admin = admin.clone();
        async move {
            sqlx::query(
                "SELECT count(*) AS n FROM pg_stat_activity WHERE application_name = 'steelwake-app'",
            )
            .fetch_one(admin.pool())
            .await
            .unwrap()
            .get::<i64, _>("n")
        }
    };

    // auto_migrate off: connecting does not touch the schema.
    let mut config = PostgresConfig::new(url.clone());
    config.application_name = "steelwake-app".into();
    let mut app = App::new();
    install(&mut app, config, Some(Migrations::embedded(SET_A))).unwrap();
    let running = app.build().await.unwrap();
    assert!(
        !table_exists("seed").await,
        "no automatic migration unless asked"
    );
    assert!(
        app_connections().await >= 1,
        "the pool connected during build"
    );
    drop(running);

    // auto_migrate on (non-production): applied once at startup.
    let mut config = PostgresConfig::new(url.clone());
    config.application_name = "steelwake-app".into();
    config.auto_migrate = true;
    let mut app = App::new();
    install(&mut app, config, Some(Migrations::embedded(SET_A))).unwrap();
    let running = app.build().await.unwrap();
    assert!(table_exists("seed").await);
    drop(running);

    // Production + auto_migrate is refused before anything connects.
    let mut config = PostgresConfig::new(url);
    config.auto_migrate = true;
    config.production = true;
    let mut app = App::new();
    let error = install(&mut app, config, None).map(|_| ()).unwrap_err();
    assert_eq!(error.code(), "SWK-E004");
}

#[tokio::test]
async fn close_releases_every_server_side_connection() {
    let server = server();
    let admin = connect(&server, |c| c.application_name = "steelwake-admin".into()).await;
    let pg = connect(&server, |c| {
        c.application_name = "steelwake-closing".into();
        c.min_connections = 3;
        c.max_connections = 5;
    })
    .await;
    let open = || {
        let admin = admin.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'steelwake-closing'",
            )
            .fetch_one(admin.pool())
            .await
            .unwrap()
        }
    };
    assert!(open().await >= 3);
    pg.close().await;
    assert!(pg.is_closed());
    let started = Instant::now();
    while open().await > 0 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "connections stayed open after close"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let after = pg.ping().await.unwrap_err();
    assert_eq!(
        after.status().as_u16(),
        503,
        "a closed pool answers 503, it does not hang"
    );
}
