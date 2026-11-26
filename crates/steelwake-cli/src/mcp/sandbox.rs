//! What the MCP server is allowed to touch: paths inside the project, a scrubbed child environment,
//! bounded output, and redaction of secret-looking values.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};

/// Resolves a project-relative path, refusing absolute paths, `..`, and anything whose real location
/// (after following symlinks) is outside `root`. `root` must already be canonical.
pub(crate) fn resolve_inside(root: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.is_empty() || rel.contains('\0') {
        return Err("empty or invalid path".to_owned());
    }
    let relative = Path::new(rel);
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("must be a relative path without `..`".to_owned());
    }
    let real = root
        .join(relative)
        .canonicalize()
        .map_err(|_| "does not exist".to_owned())?;
    if real.starts_with(root) {
        Ok(real)
    } else {
        Err("resolves outside the project (symbolic link?)".to_owned())
    }
}

const SECRET_NAME_PARTS: [&str; 7] = [
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "COOKIE",
];
const MIN_SECRET_LEN: usize = 6;

/// Replaces secret values from the server's own environment, the project path and the home directory.
#[derive(Debug, Clone, Default)]
pub(crate) struct Redactor {
    secrets: Vec<String>,
    root: Option<String>,
    /// The project path as the file system reports it (symlinks and short names resolved, no `\\?\` prefix): a child's
    /// own paths use this form, which can differ from the one the server was started with (8.3 names on Windows).
    resolved_root: Option<String>,
    home: Option<String>,
}

impl Redactor {
    pub(crate) fn from_env(root: &Path) -> Self {
        let mut secrets: Vec<String> = std::env::vars()
            .filter(|(name, value)| {
                value.len() >= MIN_SECRET_LEN
                    && SECRET_NAME_PARTS
                        .iter()
                        .any(|part| name.to_ascii_uppercase().contains(part))
            })
            .map(|(_, value)| value)
            .collect();
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        Self {
            secrets,
            root: Some(root.to_string_lossy().into_owned()),
            resolved_root: root.canonicalize().ok().map(|p| {
                let text = p.to_string_lossy().into_owned();
                text.strip_prefix(r"\\?\")
                    .map_or(text.clone(), str::to_owned)
            }),
            home: std::env::var("HOME").ok().filter(|h| h.len() > 3),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_secrets(secrets: &[&str]) -> Self {
        Self {
            secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
            root: None,
            resolved_root: None,
            home: None,
        }
    }

    pub(crate) fn apply(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for secret in &self.secrets {
            out = out.replace(secret.as_str(), "[REDACTED]");
        }
        for root in [&self.root, &self.resolved_root].into_iter().flatten() {
            out = out.replace(root.as_str(), "<project>");
        }
        if let Some(home) = &self.home {
            out = out.replace(home.as_str(), "~");
        }
        out
    }
}

/// The only variables a child `cargo` inherits; everything else (cloud keys, tokens, cookies) is dropped. None of these is a secret: the toolchain locations, the temp directory and, on Windows, what the
/// MSVC linker and the C runtime need to run at all (Rust locates the MSVC linker through `vswhere` under `ProgramFiles(x86)`, and without it falls back to whatever `link` is on `PATH`).
const ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO_TARGET_DIR",
    "RUSTC_WRAPPER",
    "RUSTFLAGS",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "DEVELOPER_DIR",
    "SDKROOT",
    "TERM",
    "SystemRoot",
    "WINDIR",
    "ComSpec",
    "PATHEXT",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "ProgramData",
    "ALLUSERSPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LIB",
    "LIBPATH",
    "INCLUDE",
    "VCINSTALLDIR",
    "VSINSTALLDIR",
    "VCToolsInstallDir",
    "WindowsSdkDir",
    "WindowsSdkVersion",
    "UniversalCRTSdkDir",
    "UCRTVersion",
];

/// Captured output of a bounded command.
#[derive(Debug)]
pub(crate) struct ExecOutput {
    pub(crate) status: Option<i32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) truncated: bool,
    pub(crate) timed_out: bool,
}

impl ExecOutput {
    pub(crate) fn to_json(&self, redactor: &Redactor) -> Value {
        json!({
            "exit_code": self.status,
            "timed_out": self.timed_out,
            "truncated": self.truncated,
            "stdout_tail": redactor.apply(&self.stdout),
            "stderr_tail": redactor.apply(&self.stderr),
        })
    }
}

/// Arguments for `kill` that send SIGKILL to the process group `pid`.
///
/// `-s KILL -- -<pgid>` on purpose: the shorter `kill -KILL -<pgid>` is mis-parsed by procps-ng `kill` on Linux once the group id
/// has four digits, and then signals *every* process the user may signal (observed: it killed a whole container). `--` ends option
/// parsing, so the negative number can only be read as a process group.
#[cfg(unix)]
fn group_kill_args(pid: u32) -> [String; 4] {
    [
        "-s".to_owned(),
        "KILL".to_owned(),
        "--".to_owned(),
        format!("-{pid}"),
    ]
}

/// Kills the child's whole process group unless disarmed; runs when the owning future is dropped
/// (cancellation, timeout, shutdown), so `cargo test` never leaves its test binary behind.
struct GroupKiller(Option<u32>);

impl GroupKiller {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for GroupKiller {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.take() {
            let _ = std::process::Command::new("kill")
                .args(group_kill_args(pid))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

async fn read_tail<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> (Vec<u8>, bool) {
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                kept.extend_from_slice(&chunk[..n]);
                if kept.len() > cap * 2 {
                    let drop = kept.len() - cap;
                    kept.drain(..drop);
                    truncated = true;
                }
            }
        }
    }
    if kept.len() > cap {
        let drop = kept.len() - cap;
        kept.drain(..drop);
        truncated = true;
    }
    (kept, truncated)
}

/// Runs `cargo <args>` in `root` with a scrubbed environment, offline, no stdin, a deadline and a
/// per-stream output cap (the tail is kept). Dropping the future kills the whole process group.
pub(crate) async fn run_cargo(
    root: &Path,
    args: &[&str],
    timeout: Duration,
    cap: usize,
) -> Result<ExecOutput, String> {
    let mut command = Command::new("cargo");
    command
        .args(args)
        .current_dir(root)
        .env_clear()
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for name in ENV_ALLOWLIST {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    #[cfg(unix)]
    command.process_group(0);
    let mut child: Child = command
        .spawn()
        .map_err(|e| format!("could not start cargo: {}", e.kind()))?;
    let mut killer = GroupKiller(child.id());
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    let out_task = tokio::spawn(read_tail(stdout, cap));
    let err_task = tokio::spawn(read_tail(stderr, cap));

    let waited = tokio::time::timeout(timeout, child.wait()).await;
    let (status, timed_out) = match waited {
        Ok(Ok(status)) => {
            killer.disarm();
            (status.code(), false)
        }
        Ok(Err(e)) => return Err(format!("waiting for cargo failed: {}", e.kind())),
        Err(_) => {
            drop(killer); // kills the group
            let _ = child.wait().await;
            (None, true)
        }
    };
    let (stdout, t1) = out_task.await.unwrap_or_default();
    let (stderr, t2) = err_task.await.unwrap_or_default();
    Ok(ExecOutput {
        status,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        truncated: t1 || t2,
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn group_kill_ends_option_parsing_before_the_negative_group_id() {
        // Regression: `kill -KILL -1072` killed every process on Linux (procps-ng); the group id must come after `--`.
        assert_eq!(group_kill_args(1072), ["-s", "KILL", "--", "-1072"]);
        let args = group_kill_args(7);
        let dashes = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(args[dashes + 1], "-7");
    }

    #[test]
    fn resolve_inside_refuses_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(root.join("src/lib.rs"), "x").unwrap();
        assert!(resolve_inside(&root, "src/lib.rs").is_ok());
        for bad in [
            "",
            "../x",
            "src/../../x",
            "/etc/passwd",
            "src/nope.rs",
            "a\0b",
            "./src/../src/lib.rs",
        ] {
            assert!(resolve_inside(&root, bad).is_err(), "{bad:?}");
        }
        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("secret.txt"), "s").unwrap();
            std::os::unix::fs::symlink(outside.path(), root.join("link")).unwrap();
            let err = resolve_inside(&root, "link/secret.txt").unwrap_err();
            assert!(err.contains("outside"), "{err}");
        }
    }

    #[test]
    fn redaction_masks_secrets_longest_first_and_paths() {
        let r = Redactor::with_secrets(&["abcdef-long-secret", "abcdef"]);
        assert_eq!(
            r.apply("x abcdef-long-secret y abcdef"),
            "x [REDACTED] y [REDACTED]"
        );
        let real = Redactor {
            secrets: vec![],
            root: Some("/work/app".into()),
            resolved_root: None,
            home: Some("/home/me".into()),
        };
        assert_eq!(
            real.apply("at /work/app/src and /home/me/.cargo"),
            "at <project>/src and ~/.cargo"
        );
    }

    #[tokio::test]
    async fn tail_reader_keeps_the_end_and_reports_truncation() {
        let data: Vec<u8> = (0..100_000u32).map(|i| b'a' + (i % 26) as u8).collect();
        let (kept, truncated) = read_tail(&data[..], 1000).await;
        assert!(truncated);
        assert_eq!(kept.len(), 1000);
        assert_eq!(&kept[..], &data[data.len() - 1000..]);
        let (small, truncated) = read_tail(&b"hello"[..], 1000).await;
        assert!(!truncated);
        assert_eq!(small, b"hello");
    }
}
