//! The application side of the Steelwake CLI contract.
//!
//! A Steelwake project's `main` calls [`run`]. The `steelwake` command-line tool never links user code: it
//! spawns the project's binary with one of the subcommands below, so introspection (`routes`,
//! `describe`, `openapi`, `check`) works from the *declared* app without initialising providers or
//! opening sockets.
//!
//! ```text
//! <bin> [serve [--port N]]      run the server (default)
//! <bin> describe                 the full descriptor graph as JSON
//! <bin> routes [--format text]   routes as JSON (default) or a table
//! <bin> openapi                  the OpenAPI 3.1 document
//! <bin> check                    validate declarations, print {"ok":true}
//! <bin> manifest                 the unsealed agent manifest (the CLI adds project facts and seals it)
//! ```
//!
//! Exit codes: `0` success, `1` runtime failure (bind, serve), `2` invalid arguments,
//! `3` declaration/validation failure. Machine output goes to stdout, diagnostics to stderr.

use std::process::ExitCode;

use serde_json::json;

use crate::app::App;
use crate::error::{AppError, Result};
use crate::manifest::Manifest;
use crate::openapi::{OpenApiOptions, generate, to_pretty_json};

/// Options for [`run`].
#[derive(Debug, Clone)]
pub struct CliOptions {
    /// Port used by `serve` when `--port` is not given.
    pub default_port: u16,
    /// Title/version/servers/security for `openapi`.
    pub openapi: OpenApiOptions,
}

fn fail(code: u8, message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(code)
}

fn declaration_failure(error: &AppError) -> ExitCode {
    let issues: Vec<_> = error
        .issues()
        .iter()
        .map(|i| json!({"path": i.path, "code": i.code, "message": i.message}))
        .collect();
    eprintln!(
        "{}",
        json!({"ok": false, "code": error.code(), "message": error.detail(), "issues": issues})
    );
    ExitCode::from(3)
}

/// Runs the app according to `std::env::args`.
pub async fn run(app: Result<App>, options: CliOptions) -> ExitCode {
    run_with_args(app, options, std::env::args().skip(1).collect()).await
}

/// Like [`run`] with explicit arguments (without the program name); used by tests.
pub async fn run_with_args(app: Result<App>, options: CliOptions, args: Vec<String>) -> ExitCode {
    let command = args.first().map_or("serve", String::as_str);
    let rest = if args.is_empty() { &[][..] } else { &args[1..] };
    let app = match app {
        Ok(app) => app,
        Err(error) => return declaration_failure(&error),
    };
    match command {
        "serve" => serve(app, &options, rest).await,
        "describe" | "routes" | "openapi" | "check" | "manifest" => {
            let descriptor = match app.describe() {
                Ok(d) => d,
                Err(error) => return declaration_failure(&error),
            };
            match command {
                "describe" => println!(
                    "{}",
                    serde_json::to_string_pretty(&descriptor).unwrap_or_default()
                ),
                "manifest" => print!("{}", Manifest::from_descriptor(&descriptor).to_json()),
                "openapi" => print!(
                    "{}",
                    to_pretty_json(&generate(&descriptor, &options.openapi))
                ),
                "check" => println!(
                    "{}",
                    json!({"ok": true, "routes": descriptor.routes.len(), "modules": descriptor.modules.len()})
                ),
                _ => {
                    let text = match rest {
                        [] => false,
                        [flag, value]
                            if flag == "--format" && (value == "text" || value == "json") =>
                        {
                            value == "text"
                        }
                        _ => return fail(2, "usage: routes [--format text|json]"),
                    };
                    if text {
                        for r in &descriptor.routes {
                            let documented =
                                r.doc.as_ref().map_or("-", |d| d.operation_id.as_str());
                            println!("{:<7} {:<40} {documented}", r.method, r.path);
                        }
                    } else {
                        let routes: Vec<_> = descriptor
                            .routes
                            .iter()
                            .map(|r| json!({"method": r.method, "path": r.path, "module": r.module_id, "operation_id": r.doc.as_ref().map(|d| d.operation_id.clone()), "source": r.source}))
                            .collect();
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&json!({"routes": routes}))
                                .unwrap_or_default()
                        );
                    }
                }
            }
            ExitCode::SUCCESS
        }
        other => fail(
            2,
            &format!(
                "unknown command `{other}`; expected serve, describe, routes, openapi, check or manifest"
            ),
        ),
    }
}

#[cfg(feature = "server")]
async fn serve(app: App, options: &CliOptions, rest: &[String]) -> ExitCode {
    let port = match rest {
        [] => options.default_port,
        [flag, value] if flag == "--port" => match value.parse::<u16>() {
            Ok(p) => p,
            Err(_) => return fail(2, "--port must be an integer between 0 and 65535"),
        },
        _ => return fail(2, "usage: serve [--port N]"),
    };
    match app.listen(port).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error)
            if error.status().is_server_error()
                && error.code() != "SWK-E005"
                && error.code() != "SWK-E008" =>
        {
            declaration_failure(&error)
        }
        Err(error) => fail(1, &format!("{error}")),
    }
}

#[cfg(not(feature = "server"))]
async fn serve(_app: App, _options: &CliOptions, _rest: &[String]) -> ExitCode {
    fail(
        2,
        "this build has no `server` feature, so `serve` is unavailable",
    )
}
