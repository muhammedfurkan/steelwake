//! Locating a project and running its binary (argv only, never through a shell).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::output::CliError;

/// Most stdout `run_app` will hold in memory (a manifest or `OpenAPI` document is far smaller).
const MAX_STDOUT_BYTES: usize = 32 * 1024 * 1024;
/// How much of the end of stderr `run_app` keeps; the error summary only needs the last lines.
const STDERR_TAIL_BYTES: usize = 64 * 1024;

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
    /// Output is bounded: stdout past [`MAX_STDOUT_BYTES`] ends the run with an error, stderr keeps its tail.
    pub(crate) fn run_app(&self, args: &[&str]) -> Result<String, CliError> {
        let run_error = |e: std::io::Error| {
            CliError::operation("SWKC-010", format!("could not run cargo: {}", e.kind()))
        };
        let mut child = Command::new("cargo")
            .args(["run", "--quiet", "--manifest-path"])
            .arg(self.manifest())
            .arg("--")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(run_error)?;
        let stderr_pipe = child.stderr.take();
        let stderr_reader = std::thread::spawn(move || {
            stderr_pipe.map_or_else(Default::default, |pipe| {
                read_bounded(pipe, STDERR_TAIL_BYTES, Keep::Tail)
            })
        });
        let (stdout, too_long) = child.stdout.take().map_or_else(Default::default, |pipe| {
            read_bounded(pipe, MAX_STDOUT_BYTES, Keep::Head)
        });
        if too_long {
            let _ = child.kill();
        }
        let status = child.wait().map_err(run_error)?;
        let (stderr, _) = stderr_reader.join().unwrap_or_default();
        if too_long {
            return Err(CliError::operation(
                "SWKC-012",
                format!(
                    "running the project failed: it printed more than {} MiB on stdout; refusing to buffer it",
                    MAX_STDOUT_BYTES / (1024 * 1024)
                ),
            ));
        }
        let stderr = String::from_utf8_lossy(&stderr);
        match status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&stdout).into_owned()),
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

/// Which end of a stream [`read_bounded`] keeps.
#[derive(Clone, Copy)]
enum Keep {
    /// The first `cap` bytes; reading stops there and the flag reports that more was available.
    Head,
    /// The last `cap` bytes; the whole stream is consumed.
    Tail,
}

/// Reads `reader` holding at most about `cap` bytes in memory. The flag is true when bytes were left out.
fn read_bounded(mut reader: impl Read, cap: usize, keep: Keep) -> (Vec<u8>, bool) {
    let mut kept: Vec<u8> = Vec::new();
    let mut left_out = false;
    let mut chunk = [0u8; 8192];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        match keep {
            Keep::Head => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..n.min(room)]);
                if n > room {
                    return (kept, true);
                }
            }
            Keep::Tail => {
                kept.extend_from_slice(&chunk[..n]);
                if kept.len() > cap * 2 {
                    kept.drain(..kept.len() - cap);
                    left_out = true;
                }
            }
        }
    }
    if kept.len() > cap {
        kept.drain(..kept.len() - cap);
        left_out = true;
    }
    (kept, left_out)
}

/// The last non-empty lines of a stderr capture, enough to explain a failure.
fn stderr_summary(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(12);
    lines[start..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::{Keep, read_bounded};

    #[test]
    fn head_stops_at_the_cap_and_tail_keeps_the_end() {
        let data: Vec<u8> = (0..100_000u32).map(|i| b'a' + (i % 26) as u8).collect();
        let (head, over) = read_bounded(&data[..], 1000, Keep::Head);
        assert!(over);
        assert_eq!(head, &data[..1000]);
        let (tail, left_out) = read_bounded(&data[..], 1000, Keep::Tail);
        assert!(left_out);
        assert_eq!(tail, &data[data.len() - 1000..]);
        let (small, over) = read_bounded(&b"hello"[..], 1000, Keep::Head);
        assert!(!over);
        assert_eq!(small, b"hello");
        let (exact, over) = read_bounded(&data[..1000], 1000, Keep::Head);
        assert!(!over);
        assert_eq!(exact.len(), 1000);
    }
}
