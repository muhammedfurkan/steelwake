//! Shared fixtures: a CRUD-ish app used over both transports.

#![allow(dead_code, unreachable_pub, missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use steelwake_core::prelude::*;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct User {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateUser {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Page {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Deserialize)]
pub struct PostPath {
    pub user_id: u64,
    pub post_id: u64,
}

#[derive(Default)]
pub struct UserStore {
    inner: Mutex<(u64, BTreeMap<u64, User>)>,
}

impl UserStore {
    pub fn create(&self, name: String) -> User {
        let mut guard = self.inner.lock().unwrap();
        guard.0 += 1;
        let user = User { id: guard.0, name };
        guard.1.insert(user.id, user.clone());
        user
    }

    pub fn get(&self, id: u64) -> Option<User> {
        self.inner.lock().unwrap().1.get(&id).cloned()
    }

    pub fn list(&self, offset: usize, limit: usize) -> Vec<User> {
        self.inner
            .lock()
            .unwrap()
            .1
            .values()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect()
    }
}

async fn create_user(
    Service(store): Service<UserStore>,
    Body(input): Body<CreateUser>,
) -> Result<(StatusCode, Json<User>)> {
    if input.name.trim().is_empty() {
        return Err(AppError::unprocessable("name must not be empty"));
    }
    Ok((StatusCode::CREATED, Json(store.create(input.name))))
}

async fn get_user(Service(store): Service<UserStore>, Path(id): Path<u64>) -> Result<Json<User>> {
    store
        .get(id)
        .map(Json)
        .ok_or_else(|| AppError::not_found("user not found"))
}

async fn list_users(
    Service(store): Service<UserStore>,
    Query(page): Query<Page>,
) -> Json<Vec<User>> {
    Json(store.list(
        page.offset.unwrap_or(0) as usize,
        page.limit.unwrap_or(50) as usize,
    ))
}

async fn post_path(Path(p): Path<PostPath>) -> String {
    format!("{}/{}", p.user_id, p.post_id)
}

async fn tuple_path(Path((a, b)): Path<(String, u32)>) -> String {
    format!("{a}:{b}")
}

async fn file_path(ctx: Context) -> Result<String> {
    ctx.param::<String>("rest")
}

async fn echo_len(mut ctx: Context) -> Result<String> {
    let bytes = ctx.bytes().await?;
    Ok(bytes.len().to_string())
}

async fn boom() -> Result<String> {
    Err(AppError::internal(
        "db password is hunter2 at /srv/secret/path",
    ))
}

async fn panics() -> &'static str {
    panic!("handler exploded with secret-token-123");
}

async fn conflict() -> Result<String> {
    Err(AppError::conflict("email already exists"))
}

pub fn app() -> App {
    let mut app = App::new();
    app.provide(UserStore::default()).unwrap();
    app.get("/", || async { "Hello World" }).unwrap();
    app.get("/users", list_users).unwrap();
    app.post("/users", create_user).unwrap();
    app.get("/users/{id}", get_user).unwrap();
    app.get("/users/me", || async { "me" }).unwrap();
    app.get("/users/{user_id}/posts/{post_id}", post_path)
        .unwrap();
    app.get("/tuple/{a}/{b}", tuple_path).unwrap();
    app.get("/files/{*rest}", file_path).unwrap();
    app.post("/len", echo_len).unwrap();
    app.get("/boom", boom).unwrap();
    app.get("/panic", panics).unwrap();
    app.get("/conflict", conflict).unwrap();
    app.get("/trailing/", || async { "with slash" }).unwrap();
    app.head("/explicit-head", || async { "ignored body" })
        .unwrap();
    app.get("/explicit-head", || async { "get body" }).unwrap();
    app
}

use steelwake_testing::{RequestBuilder, TestClient, TestServer};

/// One way of reaching the app: in-process or over a real socket.
pub enum Target {
    InProcess(TestClient),
    Socket(TestServer),
}

impl Target {
    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        match self {
            Self::InProcess(client) => client.request(method, path),
            Self::Socket(server) => server.request(method, path),
        }
    }

    pub fn get(&self, path: &str) -> RequestBuilder {
        self.request(Method::GET, path)
    }

    pub fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
    }

    pub fn head(&self, path: &str) -> RequestBuilder {
        self.request(Method::HEAD, path)
    }

    pub fn options(&self, path: &str) -> RequestBuilder {
        self.request(Method::OPTIONS, path)
    }
}

/// Builds the same app twice and returns both transports, labelled for assertion messages.
pub async fn targets(make: fn() -> App) -> Vec<(&'static str, Target)> {
    let in_process = TestClient::new(&make().build().await.unwrap());
    let socket = TestServer::start(make()).await.unwrap();
    vec![
        ("in-process", Target::InProcess(in_process)),
        ("socket", Target::Socket(socket)),
    ]
}
