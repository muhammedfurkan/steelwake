//! SQLite adapter against real database files in a temporary directory (SQLite is in-process: nothing is simulated).

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use sqlx::Row;
use steelwake_core::{App, AppError, Service};
use steelwake_sqlite::{DbResultExt, Sqlite, SqliteConfig, Synchronous, constraint_of, map_error};
use steelwake_testing::TestClient;

fn file_config(dir: &tempfile::TempDir) -> SqliteConfig {
    SqliteConfig::new(dir.path().join("app.db").to_str().unwrap()).create_if_missing()
}

async fn open(dir: &tempfile::TempDir) -> Sqlite {
    let db = Sqlite::connect(&file_config(dir)).await.unwrap();
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS users (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE, age INTEGER CHECK (age >= 0));
         CREATE TABLE IF NOT EXISTS posts (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id), title TEXT NOT NULL);",
    )
    .execute(db.pool())
    .await
    .unwrap();
    db
}

async fn count(db: &Sqlite, table: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[test]
fn configuration_is_validated() {
    assert!(SqliteConfig::new("data/app.db").validate().is_ok());
    assert!(SqliteConfig::memory().validate().is_ok());
    type Mutation = Box<dyn Fn(&mut SqliteConfig)>;
    let cases: Vec<(&str, Mutation)> = vec![
        ("sqlite.path", Box::new(|c| c.path = String::new())),
        (
            "sqlite.path",
            Box::new(|c| c.path = "sqlite://app.db".into()),
        ),
        (
            "sqlite.path",
            Box::new(|c| c.path = "file:app.db?mode=rw".into()),
        ),
        (
            "sqlite.path",
            Box::new(|c| c.path = "app.db?cache=shared".into()),
        ),
        ("sqlite.path", Box::new(|c| c.path = "a\0b.db".into())),
        ("sqlite.path", Box::new(|c| c.path = "a\nb.db".into())),
        (
            "sqlite.path",
            Box::new(|c| {
                c.path = ":memory:".into();
                c.read_only = true;
            }),
        ),
        (
            "sqlite.read_only",
            Box::new(|c| {
                c.read_only = true;
                c.create_if_missing = true;
            }),
        ),
        (
            "sqlite.max_connections",
            Box::new(|c| c.max_connections = 0),
        ),
        (
            "sqlite.max_connections",
            Box::new(|c| c.max_connections = 65),
        ),
        (
            "sqlite.acquire_timeout_ms",
            Box::new(|c| c.acquire_timeout_ms = 1),
        ),
        (
            "sqlite.busy_timeout_ms",
            Box::new(|c| c.busy_timeout_ms = 400_000),
        ),
    ];
    for (field, change) in cases {
        let mut config = SqliteConfig::new("app.db");
        change(&mut config);
        let error = config.validate().expect_err(field);
        assert_eq!(error.code(), "SWK-E004");
        assert!(
            format!("{:?}", error.issues()).contains(field),
            "{field}: {:?}",
            error.issues()
        );
    }
    assert!(
        serde_json::from_str::<SqliteConfig>(r#"{"path":"a.db","extensions":["x"]}"#).is_err(),
        "unknown keys are rejected"
    );
    assert_eq!(
        serde_json::from_str::<SqliteConfig>(r#"{"path":"a.db","synchronous":"full"}"#)
            .unwrap()
            .synchronous,
        Synchronous::Full
    );
}

#[tokio::test]
async fn a_missing_file_is_an_error_unless_creation_is_explicit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("typo.db");
    let error = Sqlite::connect(&SqliteConfig::new(path.to_str().unwrap()))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "SWK-E009");
    assert!(
        !format!("{:?}", error.detail()).contains("typo.db"),
        "the path is not echoed: {}",
        error.detail()
    );
    assert!(!path.exists(), "a typo did not create an empty database");
    let created = Sqlite::connect(&SqliteConfig::new(path.to_str().unwrap()).create_if_missing())
        .await
        .unwrap();
    created.ping().await.unwrap();
    assert!(path.exists());
    // A directory that does not exist is an error even with create_if_missing.
    assert!(
        Sqlite::connect(
            &SqliteConfig::new(dir.path().join("no/such/dir/x.db").to_str().unwrap())
                .create_if_missing()
        )
        .await
        .is_err()
    );
    // A file that is not a database.
    let junk = dir.path().join("junk.db");
    std::fs::write(
        &junk,
        "this is not a sqlite database, just text that is long enough to look like a header",
    )
    .unwrap();
    let db = Sqlite::connect(&SqliteConfig::new(junk.to_str().unwrap())).await;
    if let Ok(db) = db {
        assert!(
            db.ping().await.is_err()
                || sqlx::query("SELECT count(*) FROM sqlite_master")
                    .fetch_one(db.pool())
                    .await
                    .is_err()
        );
    }
}

#[tokio::test]
async fn data_round_trips_and_survives_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    sqlx::query("INSERT INTO users (email, age) VALUES (?, ?)")
        .bind("ayse@example.test")
        .bind(31)
        .execute(db.pool())
        .await
        .db()
        .unwrap();
    let row = sqlx::query("SELECT id, email, age FROM users WHERE email = ?")
        .bind("ayse@example.test")
        .fetch_one(db.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(
        (row.get::<String, _>("email"), row.get::<i64, _>("age")),
        ("ayse@example.test".to_owned(), 31)
    );
    // Pragmas the adapter promises.
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(mode.to_lowercase(), "wal");
    let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(fk, 1);
    db.close().await;
    assert!(db.ping().await.is_err(), "a closed pool does not answer");
    let again = Sqlite::connect(&SqliteConfig::new(
        dir.path().join("app.db").to_str().unwrap(),
    ))
    .await
    .unwrap();
    assert_eq!(count(&again, "users").await, 1);
}

#[tokio::test]
async fn constraint_violations_map_to_client_errors_without_leaking_sql() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    sqlx::query("INSERT INTO users (id, email, age) VALUES (1, 'a@example.test', 10)")
        .execute(db.pool())
        .await
        .unwrap();

    let unique = sqlx::query("INSERT INTO users (email, age) VALUES ('a@example.test', 1)")
        .execute(db.pool())
        .await
        .unwrap_err();
    assert!(constraint_of(&unique).is_some() || unique.as_database_error().is_some());
    let mapped = map_error(unique);
    assert_eq!(mapped.status().as_u16(), 409);
    let pk = map_error(
        sqlx::query("INSERT INTO users (id, email) VALUES (1, 'b@example.test')")
            .execute(db.pool())
            .await
            .unwrap_err(),
    );
    assert_eq!(pk.status().as_u16(), 409);
    let fk = map_error(
        sqlx::query("INSERT INTO posts (user_id, title) VALUES (999, 't')")
            .execute(db.pool())
            .await
            .unwrap_err(),
    );
    assert_eq!(
        fk.status().as_u16(),
        409,
        "foreign keys are enforced by default"
    );
    let not_null = map_error(
        sqlx::query("INSERT INTO users (email) VALUES (NULL)")
            .execute(db.pool())
            .await
            .unwrap_err(),
    );
    assert_eq!(not_null.status().as_u16(), 422);
    let check = map_error(
        sqlx::query("INSERT INTO users (email, age) VALUES ('c@example.test', -5)")
            .execute(db.pool())
            .await
            .unwrap_err(),
    );
    assert_eq!(check.status().as_u16(), 422);
    let missing = map_error(
        sqlx::query("SELECT * FROM users WHERE id = 12345")
            .fetch_one(db.pool())
            .await
            .err()
            .expect("no such row"),
    );
    assert_eq!(missing.status().as_u16(), 404);
    // Nothing about the schema or the SQL reaches the public detail.
    for error in [&mapped, &pk, &fk, &not_null, &check, &missing] {
        let text = format!("{} {}", error.detail(), error.code());
        assert!(
            !text.contains("users")
                && !text.contains("email")
                && !text.contains("INSERT")
                && !text.contains("UNIQUE"),
            "{text}"
        );
    }
    // A syntax error is an internal error with no detail.
    let internal = map_error(
        sqlx::query("SELEKT 1")
            .execute(db.pool())
            .await
            .unwrap_err(),
    );
    assert_eq!(internal.status().as_u16(), 500);
    assert!(!internal.detail().to_lowercase().contains("selekt"));
}

#[tokio::test]
async fn transactions_commit_roll_back_and_are_cancellation_safe() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;

    db.transaction(|tx| {
        Box::pin(async move {
            sqlx::query("INSERT INTO users (email) VALUES ('commit@example.test')")
                .execute(&mut *tx)
                .await
                .db()?;
            Ok(())
        })
    })
    .await
    .unwrap();
    assert_eq!(count(&db, "users").await, 1);

    // Err rolls back.
    let result: Result<(), AppError> = db
        .transaction(|tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO users (email) VALUES ('rollback@example.test')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                Err(AppError::bad_request("changed my mind"))
            })
        })
        .await;
    assert_eq!(result.unwrap_err().status().as_u16(), 400);
    assert_eq!(count(&db, "users").await, 1);

    // A constraint violation half-way through undoes the earlier statements.
    let result = db
        .transaction(|tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO users (email) VALUES ('first@example.test')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                sqlx::query("INSERT INTO users (email) VALUES ('commit@example.test')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                Ok(())
            })
        })
        .await;
    assert_eq!(result.unwrap_err().status().as_u16(), 409);
    assert_eq!(
        count(&db, "users").await,
        1,
        "the first insert was rolled back too"
    );

    // Cancellation: the future is dropped while the transaction is open (a request timeout, a client disconnect).
    let cancelled = tokio::time::timeout(
        Duration::from_millis(150),
        db.transaction(|tx| {
            Box::pin(async move {
                sqlx::query("INSERT INTO users (email) VALUES ('cancelled@example.test')")
                    .execute(&mut *tx)
                    .await
                    .db()?;
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(())
            })
        }),
    )
    .await;
    assert!(cancelled.is_err(), "the timeout fired");
    // The connection came back clean: the write lock is free and the half-done insert is gone.
    let started = Instant::now();
    db.transaction_immediate(|tx| {
        Box::pin(async move {
            sqlx::query("INSERT INTO users (email) VALUES ('after@example.test')")
                .execute(&mut *tx)
                .await
                .db()?;
            Ok(())
        })
    })
    .await
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    let emails: Vec<String> = sqlx::query_scalar("SELECT email FROM users ORDER BY id")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(emails, ["commit@example.test", "after@example.test"]);

    // A panic inside the closure also rolls back.
    let db2 = db.clone();
    let task = tokio::spawn(async move {
        let _ = db2
            .transaction(|tx| {
                Box::pin(async move {
                    sqlx::query("INSERT INTO users (email) VALUES ('panic@example.test')")
                        .execute(&mut *tx)
                        .await
                        .db()?;
                    panic!("handler bug (expected by the test)");
                    #[allow(unreachable_code)]
                    Ok(())
                })
            })
            .await;
    });
    assert!(task.await.unwrap_err().is_panic());
    assert_eq!(count(&db, "users").await, 2);
}

#[tokio::test]
async fn a_locked_database_fails_within_the_busy_timeout_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = file_config(&dir);
    config.busy_timeout_ms = 300;
    let db = Sqlite::connect(&config).await.unwrap();
    sqlx::raw_sql("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
        .execute(db.pool())
        .await
        .unwrap();

    // Writer A holds the write lock.
    let mut holder = db.pool().acquire().await.unwrap();
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("INSERT INTO t (v) VALUES ('a')")
        .execute(&mut *holder)
        .await
        .unwrap();

    // Writer B waits for the busy timeout and then fails with a retryable 503, not a hang.
    let started = Instant::now();
    let error = sqlx::query("INSERT INTO t (v) VALUES ('b')")
        .execute(db.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 503, "{error:?}");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(250) && waited < Duration::from_secs(3),
        "waited {waited:?}"
    );
    // Readers are not blocked by the writer in WAL mode.
    assert_eq!(count(&db, "t").await, 0);

    sqlx::query("COMMIT").execute(&mut *holder).await.unwrap();
    drop(holder);
    sqlx::query("INSERT INTO t (v) VALUES ('b')")
        .execute(db.pool())
        .await
        .db()
        .unwrap();
    assert_eq!(count(&db, "t").await, 2);
}

#[tokio::test]
async fn pool_exhaustion_is_a_503_not_a_hang() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = file_config(&dir);
    config.max_connections = 1;
    config.acquire_timeout_ms = 200;
    let db = Sqlite::connect(&config).await.unwrap();
    let held = db.pool().acquire().await.unwrap();
    let started = Instant::now();
    let error = db.ping().await.unwrap_err();
    assert_eq!(error.status().as_u16(), 503);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    drop(held);
    db.ping().await.unwrap();
}

#[tokio::test]
async fn concurrent_writers_all_succeed_when_the_busy_timeout_is_generous() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(&dir).await;
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..40 {
        let db = db.clone();
        tasks.spawn(async move {
            db.transaction_immediate(|tx| {
                Box::pin(async move {
                    sqlx::query("INSERT INTO users (email) VALUES (?)")
                        .bind(format!("u{n}@example.test"))
                        .execute(&mut *tx)
                        .await
                        .db()?;
                    Ok(())
                })
            })
            .await
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap().unwrap();
    }
    assert_eq!(count(&db, "users").await, 40);
}

#[tokio::test]
async fn read_only_mode_refuses_writes() {
    let dir = tempfile::tempdir().unwrap();
    drop(open(&dir).await);
    let mut config = SqliteConfig::new(dir.path().join("app.db").to_str().unwrap());
    config.read_only = true;
    let ro = Sqlite::connect(&config).await.unwrap();
    assert_eq!(count(&ro, "users").await, 0);
    let error = sqlx::query("INSERT INTO users (email) VALUES ('x@example.test')")
        .execute(ro.pool())
        .await
        .db()
        .unwrap_err();
    assert_eq!(
        error.status().as_u16(),
        500,
        "a write to a read-only database is a server-side misuse, not a client error"
    );
    assert_eq!(count(&ro, "users").await, 0);
}

#[tokio::test]
async fn in_memory_databases_are_shared_by_the_pool_and_isolated_between_pools() {
    let one = Sqlite::connect(&SqliteConfig::memory()).await.unwrap();
    sqlx::raw_sql("CREATE TABLE t (v INTEGER)")
        .execute(one.pool())
        .await
        .unwrap();
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..10 {
        let one = one.clone();
        tasks.spawn(async move {
            sqlx::query("INSERT INTO t (v) VALUES (?)")
                .bind(n)
                .execute(one.pool())
                .await
                .map(|_| ())
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap().unwrap();
    }
    assert_eq!(
        count(&one, "t").await,
        10,
        "all pool connections see the same in-memory database"
    );
    let two = Sqlite::connect(&SqliteConfig::memory()).await.unwrap();
    assert!(
        sqlx::query("SELECT count(*) FROM t")
            .fetch_one(two.pool())
            .await
            .is_err(),
        "another pool has its own database"
    );
}

#[tokio::test]
async fn install_provides_a_handle_and_closes_it_with_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new();
    steelwake_sqlite::install(&mut app, file_config(&dir)).unwrap();
    app.get("/add", |db: Service<Sqlite>| async move {
        sqlx::raw_sql(
            "CREATE TABLE IF NOT EXISTS notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL UNIQUE)",
        )
        .execute(db.pool())
        .await
        .db()?;
        sqlx::query("INSERT INTO notes (body) VALUES ('hello')")
            .execute(db.pool())
            .await
            .db()?;
        Ok::<_, AppError>("added")
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    assert_eq!(
        client.get("/add").send().await.unwrap().status().as_u16(),
        200
    );
    let duplicate = client.get("/add").send().await.unwrap();
    assert_eq!(
        duplicate.status().as_u16(),
        409,
        "the unique violation reached the client as a 409"
    );
    assert!(!duplicate.text().contains("notes"));
    running.close().await;
    let reopened = Sqlite::connect(&SqliteConfig::new(
        dir.path().join("app.db").to_str().unwrap(),
    ))
    .await
    .unwrap();
    assert_eq!(
        count(&reopened, "notes").await,
        1,
        "the committed row is in the file"
    );
    let mut invalid = file_config(&dir);
    invalid.max_connections = 0;
    assert!(steelwake_sqlite::install(&mut App::new(), invalid).is_err());
}
