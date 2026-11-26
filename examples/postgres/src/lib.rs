//! Users CRUD on PostgreSQL: bound parameters only, unique-email conflict (409 with a field issue),
//! keyset pagination, an atomic bulk insert (transaction rollback), bounded timeouts and a pool that
//! closes at shutdown. Migrations are run explicitly (`example-postgres-migrate up`), never at start
//! in production.
//!
//! `app()` is shared by `main.rs` and the tests so both exercise exactly the same routes.

use serde::{Deserialize, Serialize};
use steelwake::prelude::*;
use steelwake_postgres::sqlx;
use steelwake_postgres::{
    DbResultExt, Migrations, Postgres, PostgresConfig, constraint_of, install, map_error,
};

/// The users migrations, compiled into the binary (the same files live in `migrations/`).
pub fn migrations() -> Migrations {
    Migrations::embedded(&[(
        1,
        "create_users",
        include_str!("../migrations/0001_create_users.sql"),
    )])
}

/// A stored user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Schema)]
pub struct User {
    /// Server-assigned identifier.
    pub id: i64,
    /// Unique (case-insensitive) email address.
    pub email: String,
    /// Display name.
    pub name: String,
}

/// Request body for creating a user.
#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
pub struct NewUser {
    #[validate(email, length(max = 254))]
    email: String,
    #[validate(length(min = 1, max = 100))]
    name: String,
}

/// Request body for changing a user.
#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UserPatch {
    #[validate(length(min = 1, max = 100))]
    name: Option<String>,
}

/// Request body for the atomic bulk insert.
#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
pub struct BulkUsers {
    // `nested` is explicit: without it the elements are not validated, only the list length.
    #[validate(length(min = 1, max = 100), nested)]
    users: Vec<NewUser>,
}

/// Keyset pagination query.
#[derive(Debug, Deserialize, Schema)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    /// Page size, 1 to 100 (default 20).
    limit: Option<u32>,
    /// Return users with an id greater than this.
    after: Option<i64>,
}

/// One page of users.
#[derive(Debug, Serialize, Deserialize, Schema)]
pub struct UserPage {
    /// The users, ascending by id.
    pub items: Vec<User>,
    /// Pass as `after` to get the next page; `null` on the last page.
    pub next_after: Option<i64>,
}

type Row = (i64, String, String);

fn user(row: Row) -> User {
    User {
        id: row.0,
        email: row.1,
        name: row.2,
    }
}

/// Maps a database error, naming the `email` field when the unique index was the cause.
fn user_error(error: sqlx::Error) -> AppError {
    let email_taken = constraint_of(&error) == Some("users_email_key");
    let mapped = map_error(error);
    if email_taken {
        mapped.with_issue(FieldIssue::new("email", "unique", "is already registered"))
    } else {
        mapped
    }
}

const INSERT: &str = "INSERT INTO users (email, name) VALUES ($1, $2) RETURNING id, email, name";

async fn create(
    Service(pg): Service<Postgres>,
    ValidatedBody(input): ValidatedBody<NewUser>,
) -> Result<(StatusCode, Json<User>)> {
    let row: Row = sqlx::query_as(INSERT)
        .bind(&input.email)
        .bind(&input.name)
        .fetch_one(pg.pool())
        .await
        .map_err(user_error)?;
    Ok((StatusCode::CREATED, Json(user(row))))
}

async fn bulk(
    Service(pg): Service<Postgres>,
    ValidatedBody(input): ValidatedBody<BulkUsers>,
) -> Result<(StatusCode, Json<Vec<User>>)> {
    let created = pg
        .transaction(|tx| {
            Box::pin(async move {
                let mut created = Vec::with_capacity(input.users.len());
                for new in &input.users {
                    let row: Row = sqlx::query_as(INSERT)
                        .bind(&new.email)
                        .bind(&new.name)
                        .fetch_one(&mut *tx)
                        .await
                        .map_err(user_error)?;
                    created.push(user(row));
                }
                Ok(created)
            })
        })
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn fetch(Service(pg): Service<Postgres>, Path(id): Path<i64>) -> Result<Json<User>> {
    let row: Row = sqlx::query_as("SELECT id, email, name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(pg.pool())
        .await
        .db()?;
    Ok(Json(user(row)))
}

async fn patch(
    Service(pg): Service<Postgres>,
    Path(id): Path<i64>,
    ValidatedBody(input): ValidatedBody<UserPatch>,
) -> Result<Json<User>> {
    let row: Row = sqlx::query_as(
        "UPDATE users SET name = COALESCE($1, name) WHERE id = $2 RETURNING id, email, name",
    )
    .bind(input.name)
    .bind(id)
    .fetch_one(pg.pool())
    .await
    .db()?;
    Ok(Json(user(row)))
}

async fn remove(Service(pg): Service<Postgres>, Path(id): Path<i64>) -> Result<StatusCode> {
    let done = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(id)
        .execute(pg.pool())
        .await
        .db()?;
    if done.rows_affected() == 0 {
        return Err(AppError::not_found("The requested record was not found."));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list(
    Service(pg): Service<Postgres>,
    Query(query): Query<ListQuery>,
) -> Result<Json<UserPage>> {
    let limit = query.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(
            AppError::unprocessable("The query is invalid.").with_issue(FieldIssue::new(
                "limit",
                "range",
                "must be between 1 and 100",
            )),
        );
    }
    // Keyset pagination: stable under concurrent inserts and deletes, unlike OFFSET.
    let mut rows: Vec<Row> =
        sqlx::query_as("SELECT id, email, name FROM users WHERE id > $1 ORDER BY id LIMIT $2")
            .bind(query.after.unwrap_or(0))
            .bind(i64::from(limit) + 1)
            .fetch_all(pg.pool())
            .await
            .db()?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let items: Vec<User> = rows.into_iter().map(user).collect();
    let next_after = if has_more {
        items.last().map(|u| u.id)
    } else {
        None
    };
    Ok(Json(UserPage { items, next_after }))
}

async fn health(Service(pg): Service<Postgres>) -> Result<&'static str> {
    pg.ping().await?;
    Ok("ok")
}

/// Builds the application around a validated configuration.
///
/// The pool connects while the app is built; `config.auto_migrate` applies [`migrations`] once
/// (refused when `config.production` is set).
///
/// # Errors
/// If the configuration is invalid or a registration is inconsistent.
pub fn app(config: PostgresConfig) -> Result<App> {
    let mut app = App::new();
    install(&mut app, config, Some(migrations()))?;
    app.get("/health", health)?;
    app.get("/users", list)?;
    app.post("/users", create)?;
    app.post("/users/bulk", bulk)?;
    app.get("/users/{id}", fetch)?;
    app.patch("/users/{id}", patch)?;
    app.delete("/users/{id}", remove)?;
    Ok(app)
}

/// Reads the configuration from the environment: `DATABASE_URL` (required), `STEELWAKE_ENV`.
///
/// # Errors
/// If `DATABASE_URL` is missing.
pub fn config_from_env() -> Result<PostgresConfig> {
    let url = std::env::var("DATABASE_URL").map_err(|_| {
        AppError::from_code(
            &steelwake::codes::INVALID_CONFIG,
            "DATABASE_URL is not set (see .env.example).",
        )
    })?;
    let mut config = PostgresConfig::new(url);
    config.production = std::env::var("STEELWAKE_ENV").is_ok_and(|v| v == "production");
    Ok(config)
}
