//! {{name}}: the application definition, shared by `main` and the tests.

use steelwake::prelude::*;

/// Builds the application. Nothing runs until it is built or listened on.
pub fn app() -> Result<App> {
    let mut app = App::new();
    app.get("/", || async { "Hello from {{name}}" })?;
    app.get("/health", || async { "ok" })?;
    Ok(app)
}

/// Options for the `steelwake` CLI and the generated binary.
pub fn cli_options() -> steelwake::cli::CliOptions {
    steelwake::cli::CliOptions {
        default_port: 3000,
        openapi: steelwake::openapi::OpenApiOptions::new("{{name}}", env!("CARGO_PKG_VERSION")),
    }
}
