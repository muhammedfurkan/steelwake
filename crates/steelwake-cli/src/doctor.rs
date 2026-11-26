//! `steelwake doctor`: environment and project checks with stable JSON output.

use std::process::Command;

use serde_json::{Value, json};

use crate::project::Project;

pub(crate) const MSRV: (u32, u32) = (1, 85);

fn check(name: &str, status: &str, message: impl Into<String>) -> Value {
    json!({"name": name, "status": status, "message": message.into()})
}

fn tool_version(tool: &str) -> Option<String> {
    let out = Command::new(tool).arg("--version").output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `rustc 1.99.1 (...)` → (1, 99).
pub(crate) fn parse_rustc(text: &str) -> Option<(u32, u32)> {
    let version = text.split_whitespace().nth(1)?;
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

pub(crate) fn run(project: &Project, skip_app_check: bool) -> Vec<Value> {
    let mut checks = Vec::new();

    match tool_version("rustc") {
        Some(v) => match parse_rustc(&v) {
            Some(found) if found >= MSRV => checks.push(check("rustc", "ok", v)),
            Some(_) => checks.push(check(
                "rustc",
                "fail",
                format!("{v}: Steelwake needs Rust {}.{} or newer", MSRV.0, MSRV.1),
            )),
            None => checks.push(check("rustc", "warn", format!("could not parse `{v}`"))),
        },
        None => checks.push(check("rustc", "fail", "`rustc` was not found on PATH")),
    }
    match tool_version("cargo") {
        Some(v) => checks.push(check("cargo", "ok", v)),
        None => checks.push(check("cargo", "fail", "`cargo` was not found on PATH")),
    }

    let manifest = std::fs::read_to_string(project.manifest()).unwrap_or_default();
    let uses_steelwake = manifest.parse::<toml::Table>().ok().is_some_and(|t| {
        t.get("dependencies")
            .and_then(|d| d.get("steelwake"))
            .is_some()
    });
    checks.push(if uses_steelwake {
        check(
            "steelwake-dependency",
            "ok",
            "Cargo.toml depends on `steelwake`",
        )
    } else {
        check(
            "steelwake-dependency",
            "fail",
            "Cargo.toml has no `steelwake` dependency",
        )
    });

    let config = project.root.join("steelwake.toml");
    if config.exists() {
        match steelwake::ConfigBuilder::new()
            .file(&config)
            .strict(false)
            .load::<serde_json::Value>()
        {
            Ok(_) => checks.push(check("steelwake.toml", "ok", "parses")),
            Err(errors) => checks.push(check("steelwake.toml", "fail", errors.to_string())),
        }
    } else {
        checks.push(check(
            "steelwake.toml",
            "warn",
            "not found (defaults apply)",
        ));
    }

    let dotenv = project.root.join(".env");
    if dotenv.exists() {
        let ignored = std::fs::read_to_string(project.root.join(".gitignore"))
            .unwrap_or_default()
            .lines()
            .any(|l| matches!(l.trim(), ".env" | "/.env" | ".env*"));
        checks.push(if ignored {
            check(".env", "ok", "present and listed in .gitignore")
        } else {
            check(
                ".env",
                "fail",
                "`.env` exists but is not listed in .gitignore: secrets could be committed",
            )
        });
    }
    if !project.root.join(".env.example").exists() {
        checks.push(check(
            ".env.example",
            "warn",
            "no .env.example documenting the variables (placeholders only)",
        ));
    }

    if skip_app_check {
        checks.push(check("declarations", "skip", "skipped (--no-build)"));
    } else {
        match project.run_app(&["check"]) {
            Ok(_) => checks.push(check(
                "declarations",
                "ok",
                "the declared app validates (no providers were initialised)",
            )),
            Err(e) => checks.push(check("declarations", "fail", e.message)),
        }
    }
    checks
}

#[cfg(test)]
mod tests {
    use super::parse_rustc;

    #[test]
    fn rustc_version_parsing() {
        assert_eq!(parse_rustc("rustc 1.99.1 (abc 2026-01-01)"), Some((1, 99)));
        assert_eq!(parse_rustc("rustc 1.85.0"), Some((1, 85)));
        assert_eq!(parse_rustc("garbage"), None);
    }
}
