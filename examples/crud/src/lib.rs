//! Typed in-memory CRUD: extractors, a provider, conflict (409), pagination and 404/204 handling.
//!
//! `app()` is shared by `main.rs` and the tests so both exercise exactly the same routes.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use steelwake::prelude::*;
use steelwake::{Patch, RouteDoc, codes, openapi};

/// A stored user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Schema)]
pub struct User {
    /// Server-assigned identifier.
    pub id: u64,
    /// Display name.
    pub name: String,
    /// Unique email address.
    pub email: String,
    /// Optional nickname; `null` when none is set.
    pub nickname: Option<String>,
}

/// Request body for create and replace.
#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UserInput {
    #[validate(length(min = 1, max = 100))]
    name: String,
    #[validate(email, length(max = 254))]
    email: String,
}

/// Request body for a partial update.
///
/// `Patch` tells a missing key (keep the value) from `null` (clear it) from a value (replace it);
/// `Option` cannot, because serde reads a missing key and `null` as the same `None`.
#[derive(Debug, Deserialize, Schema, Validate)]
#[serde(deny_unknown_fields)]
pub struct UserPatch {
    /// A name cannot be cleared, so `null` is rejected with 422.
    #[serde(default)]
    #[validate(length(min = 1, max = 100))]
    name: Patch<String>,
    /// `null` removes the nickname.
    #[serde(default)]
    #[validate(length(min = 1, max = 50))]
    nickname: Patch<String>,
}

/// Pagination query.
#[derive(Debug, Deserialize, Schema)]
pub struct Page {
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    users: BTreeMap<u64, User>,
}

/// The in-memory store, registered once as a provider.
#[derive(Default)]
pub struct UserStore(Mutex<Inner>);

impl UserStore {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A poisoned lock only means another request panicked; the data is still consistent.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn email_taken(inner: &Inner, email: &str, except: Option<u64>) -> bool {
        inner
            .users
            .values()
            .any(|u| u.email == email && Some(u.id) != except)
    }
}

async fn create(
    Service(store): Service<UserStore>,
    ValidatedBody(input): ValidatedBody<UserInput>,
) -> Result<(StatusCode, Json<User>)> {
    let mut inner = store.lock();
    if UserStore::email_taken(&inner, &input.email, None) {
        return Err(AppError::conflict("A user with this email already exists."));
    }
    inner.next_id += 1;
    let user = User {
        id: inner.next_id,
        name: input.name,
        email: input.email,
        nickname: None,
    };
    inner.users.insert(user.id, user.clone());
    Ok((StatusCode::CREATED, Json(user)))
}

async fn list(Service(store): Service<UserStore>, Query(page): Query<Page>) -> Json<Vec<User>> {
    let limit = page.limit.unwrap_or(50).min(100);
    let offset = page.offset.unwrap_or(0);
    Json(
        store
            .lock()
            .users
            .values()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect(),
    )
}

async fn fetch(Service(store): Service<UserStore>, Path(id): Path<u64>) -> Result<Json<User>> {
    store
        .lock()
        .users
        .get(&id)
        .cloned()
        .map(Json)
        .ok_or_else(|| AppError::not_found("User not found."))
}

async fn replace(
    Service(store): Service<UserStore>,
    Path(id): Path<u64>,
    ValidatedBody(input): ValidatedBody<UserInput>,
) -> Result<Json<User>> {
    let mut inner = store.lock();
    if !inner.users.contains_key(&id) {
        return Err(AppError::not_found("User not found."));
    }
    if UserStore::email_taken(&inner, &input.email, Some(id)) {
        return Err(AppError::conflict("A user with this email already exists."));
    }
    let nickname = inner.users.get(&id).and_then(|u| u.nickname.clone());
    let user = User {
        id,
        name: input.name,
        email: input.email,
        nickname,
    };
    inner.users.insert(id, user.clone());
    Ok(Json(user))
}

async fn change(
    Service(store): Service<UserStore>,
    Path(id): Path<u64>,
    ValidatedBody(patch): ValidatedBody<UserPatch>,
) -> Result<Json<User>> {
    if matches!(patch.name, Patch::Null) {
        return Err(AppError::unprocessable("The request body is invalid.")
            .with_issue(FieldIssue::new("name", "null", "cannot be cleared")));
    }
    let mut inner = store.lock();
    let user = inner
        .users
        .get_mut(&id)
        .ok_or_else(|| AppError::not_found("User not found."))?;
    if let Patch::Value(name) = patch.name {
        user.name = name;
    }
    user.nickname = patch.nickname.apply(user.nickname.take());
    Ok(Json(user.clone()))
}

async fn remove(Service(store): Service<UserStore>, Path(id): Path<u64>) -> Result<StatusCode> {
    match store.lock().users.remove(&id) {
        Some(_) => Ok(StatusCode::NO_CONTENT),
        None => Err(AppError::not_found("User not found.")),
    }
}

/// `OpenAPI` options for this API.
pub fn openapi_options() -> openapi::OpenApiOptions {
    openapi::OpenApiOptions::new("Users API", "1.0.0")
}

/// Builds the CRUD application.
///
/// # Errors
///
/// Returns an error if the user store provider or one of the routes cannot be registered
/// (for example a duplicate provider or a conflicting route).
pub fn app() -> Result<App> {
    let mut app = App::new();
    app.provide(UserStore::default())?;
    app.post("/users", create)?;
    app.get("/users", list)?;
    app.get("/users/{id}", fetch)?;
    app.put("/users/{id}", replace)?;
    app.patch("/users/{id}", change)?;
    app.delete("/users/{id}", remove)?;

    app.document(
        Method::POST,
        "/users",
        RouteDoc::new("createUser")
            .summary("Create a user")
            .tag("users")
            .body::<UserInput>()
            .response::<User>(201, "The created user")
            .error(&codes::UNPROCESSABLE)
            .error(&codes::CONFLICT),
    );
    app.document(
        Method::GET,
        "/users",
        RouteDoc::new("listUsers")
            .summary("List users")
            .tag("users")
            .query::<Page>()
            .response::<Vec<User>>(200, "A page of users"),
    );
    app.document(
        Method::GET,
        "/users/{id}",
        RouteDoc::new("getUser")
            .summary("Fetch a user")
            .tag("users")
            .path_param::<u64>("id")
            .response::<User>(200, "The user")
            .error(&codes::NOT_FOUND)
            .error(&codes::INVALID_PATH_PARAM),
    );
    app.document(
        Method::PUT,
        "/users/{id}",
        RouteDoc::new("replaceUser")
            .summary("Replace a user")
            .tag("users")
            .path_param::<u64>("id")
            .body::<UserInput>()
            .response::<User>(200, "The updated user")
            .error(&codes::NOT_FOUND)
            .error(&codes::UNPROCESSABLE)
            .error(&codes::CONFLICT),
    );
    app.document(
        Method::PATCH,
        "/users/{id}",
        RouteDoc::new("updateUser")
            .summary("Change some fields of a user")
            .tag("users")
            .path_param::<u64>("id")
            .body::<UserPatch>()
            .response::<User>(200, "The updated user")
            .error(&codes::NOT_FOUND)
            .error(&codes::UNPROCESSABLE),
    );
    app.document(
        Method::DELETE,
        "/users/{id}",
        RouteDoc::new("deleteUser")
            .summary("Delete a user")
            .tag("users")
            .path_param::<u64>("id")
            .empty_response(204, "Deleted")
            .error(&codes::NOT_FOUND),
    );
    Ok(app)
}
