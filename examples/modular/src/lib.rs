//! A modular app: `users` owns its store privately and exports only the service; `admin` is a
//! sibling that can use that service but never the store; an `audit` plugin counts requests.
//!
//! `app()` is shared by `main.rs` and the tests so both exercise exactly the same graph.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use steelwake::prelude::*;

/// A stored user.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct User {
    /// Server-assigned identifier.
    pub id: u64,
    /// Display name.
    pub name: String,
}

/// Request body for creating a user.
#[derive(Debug, Deserialize)]
pub struct NewUser {
    name: String,
}

/// Private to the `users` module: no other module can name it as a dependency.
#[derive(Default)]
struct UserStore(Mutex<BTreeMap<u64, User>>);

/// The only thing `users` shares: a narrow service over its private store.
pub struct UserService {
    store: Arc<UserStore>,
}

impl UserService {
    fn create(&self, name: String) -> User {
        let mut users = self.store.0.lock().unwrap_or_else(PoisonError::into_inner);
        let id = users.keys().next_back().map_or(1, |last| last + 1);
        let user = User { id, name };
        users.insert(id, user.clone());
        user
    }

    fn get(&self, id: u64) -> Option<User> {
        self.store
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&id)
            .cloned()
    }

    /// Number of stored users.
    pub fn count(&self) -> usize {
        self.store
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Counts finished requests; provided by the audit plugin to the whole app.
#[derive(Default)]
pub struct AuditCounter(Arc<AtomicU64>);

impl AuditCounter {
    /// Requests observed so far.
    pub fn total(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

async fn create_user(
    Service(users): Service<UserService>,
    Body(input): Body<NewUser>,
) -> Result<(StatusCode, Json<User>)> {
    if input.name.trim().is_empty() {
        return Err(
            AppError::unprocessable("The user is invalid.").with_issue(FieldIssue::new(
                "name",
                "length",
                "must not be empty",
            )),
        );
    }
    Ok((StatusCode::CREATED, Json(users.create(input.name))))
}

async fn get_user(Service(users): Service<UserService>, Path(id): Path<u64>) -> Result<Json<User>> {
    users
        .get(id)
        .map(Json)
        .ok_or_else(|| AppError::not_found("User not found."))
}

#[derive(Serialize)]
struct Stats {
    users: usize,
    requests_seen: u64,
}

async fn stats(
    Service(users): Service<UserService>,
    Service(audit): Service<AuditCounter>,
) -> Json<Stats> {
    Json(Stats {
        users: users.count(),
        requests_seen: audit.total(),
    })
}

fn users_module() -> Module {
    Module::new("users")
        .prefix("/users")
        .provide(UserStore::default())
        .provide_with(|store: Arc<UserStore>| async move { Ok(UserService { store }) })
        .export::<UserService>()
        .post("/", create_user)
        .get("/{id}", get_user)
}

fn admin_module(token: &'static str) -> Module {
    Module::new("admin")
        .prefix("/admin")
        .on_request(move |req: HookRequest| {
            let allowed = req
                .headers()
                .get("x-admin-token")
                .and_then(|v| v.to_str().ok())
                == Some(token);
            std::future::ready(if allowed {
                req.proceed()
            } else {
                Err(AppError::forbidden("Admin token required."))
            })
        })
        .get("/stats", stats)
}

fn audit_plugin() -> Plugin {
    let total = Arc::new(AtomicU64::new(0));
    let observer = Arc::clone(&total);
    Plugin::new("audit", "0.1.0")
        .provide(AuditCounter(total))
        .on_response(move |_| {
            observer.fetch_add(1, Ordering::Relaxed);
        })
        .global()
}

/// Builds the declared app. `admin_token` guards the admin module.
///
/// # Errors
/// Returns an error if the declarations are inconsistent (they are not, for this example).
pub fn app(admin_token: &'static str) -> Result<App> {
    let mut app = App::new();
    app.get("/health", || async { "ok" })?;
    app.register(audit_plugin())?;
    app.register(users_module())?;
    app.register(admin_module(admin_token))?;
    Ok(app)
}
