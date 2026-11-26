//! Locating a project and running its binary (argv only, never through a shell).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::output::CliError;

/// A resolved project root with its package name.
pub(crate) struct Project {
    pub(crate) root: PathBuf,
    pub(crate) name: String,
}

pub(crate) fn locate(path: &Path) -> Result<Project, CliError> {
    let root = path.canonicalize().map_err(|e| {
        CliError::usage(
            "SWKC-001",
            format!(
                "project path `{}` is not accessible: {}",
                path.display(),
                e.kind()
            ),
        )
    })?;
    let manifest = root.join("Cargo.toml");
    let text = std::fs::read_to_string(&manifest).map_err(|_| {
        CliError::usage(
            "SWKC-002",
            format!("`{}` has no Cargo.toml", root.display()),
        )
    })?;
    let parsed: toml::Table = toml::from_str(&text).map_err(|e| {
        CliError::usage(
            "SWKC-003",
            format!("Cargo.toml is not valid TOML: {}", e.message()),
        )
    })?;
    let name = parsed
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .ok_or_else(|| CliError::usage("SWKC-003", "Cargo.toml has no [package] name"))?
        .to_owned();
    Ok(Project { root, name })
}

impl Project {
    pub(crate) fn manifest(&self) -> PathBuf {
        self.root.join("Cargo.toml")
    }

    /// Runs `cargo run --quiet -- <args>` and returns stdout. Child exit code 3 is a validation failure.
    pub(crate) fn run_app(&self, args: &[&str]) -> Result<String, CliError> {
        let output = Command::new("cargo")
            .args(["run", "--quiet", "--manifest-path"])
            .arg(self.manifest())
            .arg("--")
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| {
                CliError::operation("SWKC-010", format!("could not run cargo: {}", e.kind()))
            })?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        match output.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
            Some(3) => Err(CliError::validation("SWKC-011", stderr_summary(&stderr))),
            _ => Err(CliError::operation(
                "SWKC-012",
                format!("running the project failed: {}", stderr_summary(&stderr)),
            )),
        }
    }

    /// `run_app` + JSON parse.
    pub(crate) fn run_app_json(&self, args: &[&str]) -> Result<Value, CliError> {
        let text = self.run_app(args)?;
        serde_json::from_str(&text).map_err(|_| {
            CliError::operation(
                "SWKC-013",
                "the project printed output that is not JSON; is `main` using `steelwake::cli::run`?",
            )
        })
    }
}

/// The last non-empty lines of a stderr capture, enough to explain a failure.
fn stderr_summary(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(12);
    lines[start..].join("\n")
}
