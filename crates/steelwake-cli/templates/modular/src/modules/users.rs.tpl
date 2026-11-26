//! The `users` module: a prefix, its routes, and (later) its private providers.

use steelwake::prelude::*;

/// The module definition.
pub fn module() -> Module {
    Module::new("users")
        .prefix("/users")
        .get("/", || async { "users" })
}
