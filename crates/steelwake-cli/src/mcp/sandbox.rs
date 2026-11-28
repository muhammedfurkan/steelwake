//! What the MCP server is allowed to touch: paths inside the project, a scrubbed child environment,
//! bounded output, and redaction of secret-looking values.

use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::{AbortHandle, JoinHandle};
use tokio::time::{Instant, timeout, timeout_at};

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

const SECRET_NAME_PARTS: [&str; 15] = [
    "KEY",
    "TOKEN",
    "SECRET",
    "PASS", // PASSWORD, PASSWD, PASSPHRASE
    "CREDENTIAL",
    "COOKIE",
    "AUTH",
    "SESSION",
    "PRIVATE",
    "DSN",
    "DATABASE_URL",
    "CONNECTION_STRING",
    "JWT",
    "BEARER",
    "SIGNATURE",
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
            // A one to three character HOME (`/`, `/h`) says nothing and replacing it would mangle unrelated text.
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

    /// Redacts every string (and object key) of `value`. Redacting the values *before* serialisation means a secret
    /// that JSON would escape (quotes, backslashes, newlines) is still matched, and the result is valid JSON by construction.
    pub(crate) fn apply_value(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.apply(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|v| self.apply_value(v)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (self.apply(k), self.apply_value(v)))
                    .collect::<Map<String, Value>>(),
            ),
            other => other.clone(),
        }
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

/// Absolute path of `kill`, looked up once in the system directories only (never through `PATH`, so a relative or
/// attacker-controlled entry cannot substitute it).
#[cfg(unix)]
fn kill_program() -> Option<&'static Path> {
    static KILL: OnceLock<Option<PathBuf>> = OnceLock::new();
    KILL.get_or_init(|| {
        ["/bin/kill", "/usr/bin/kill"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
    })
    .as_deref()
}

/// Absolute path of `cargo`, resolved once from the server's own `PATH`. Relative and empty entries are skipped: the
/// child runs with the project as its working directory, so `.` on `PATH` would let the project provide its own `cargo`.
fn cargo_program() -> Option<&'static Path> {
    static CARGO: OnceLock<Option<PathBuf>> = OnceLock::new();
    CARGO
        .get_or_init(|| {
            let names: &[&str] = if cfg!(windows) {
                &["cargo.exe"]
            } else {
                &["cargo"]
            };
            let path = std::env::var_os("PATH")?;
            std::env::split_paths(&path)
                .filter(|dir| dir.is_absolute())
                .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
                .find(|candidate| candidate.is_file())
        })
        .as_deref()
}

/// Kills the child's whole process group when it goes out of scope; runs when the owning future is dropped
/// (cancellation, timeout, shutdown) and at the end of a normal run, so `cargo test` never leaves its test binary
/// (or anything that binary started in the same group) behind.
// The process id is only used to signal the group on Unix; there is nothing to kill elsewhere.
struct GroupKiller(#[cfg_attr(not(unix), allow(dead_code))] Option<u32>);

impl GroupKiller {
    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.0.take() {
            match kill_program() {
                Some(kill) => {
                    let _ = std::process::Command::new(kill)
                        .args(group_kill_args(pid))
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
                None => super::log("cannot kill a process group: no `kill` in /bin or /usr/bin"),
            }
        }
    }
}

impl Drop for GroupKiller {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Aborts the pipe-reader task when the owning future is dropped, so a cancelled call leaks no task.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// How long the pipes may stay open after the command itself has exited.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
/// How long the readers get to see end-of-file once the process group has been killed.
const KILL_GRACE: Duration = Duration::from_millis(500);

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
    let cargo = cargo_program()
        .ok_or("could not start cargo: not found in an absolute `PATH` entry".to_owned())?;
    run_command(cargo, root, args, timeout, cap).await
}

/// The deadline covers the whole call: waiting for the command, then draining its pipes. A descendant that kept the
/// pipes open (or started its own session) cannot hold the call: after [`DRAIN_GRACE`] the process group is killed, the
/// readers are given [`KILL_GRACE`] to finish and are then aborted.
async fn run_command(
    program: &Path,
    root: &Path,
    args: &[&str],
    deadline: Duration,
    cap: usize,
) -> Result<ExecOutput, String> {
    let mut command = Command::new(program);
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
    let mut readers: JoinHandle<_> =
        tokio::spawn(async move { tokio::join!(read_tail(stdout, cap), read_tail(stderr, cap)) });
    let _abort_readers = AbortOnDrop(readers.abort_handle());

    let limit = Instant::now() + deadline;
    let (status, timed_out) = match timeout_at(limit, child.wait()).await {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(e)) => return Err(format!("waiting for cargo failed: {}", e.kind())),
        Err(_) => {
            killer.kill();
            let _ = timeout(DRAIN_GRACE, child.wait()).await;
            (None, true)
        }
    };

    let drain_until = if timed_out {
        Instant::now() + DRAIN_GRACE
    } else {
        limit.min(Instant::now() + DRAIN_GRACE)
    };
    let mut drained = timeout_at(drain_until, &mut readers).await.ok();
    if drained.is_none() {
        killer.kill();
        drained = timeout(KILL_GRACE, &mut readers).await.ok();
    }
    // `None`: the pipes never closed (a process outside the group kept them); the readers are aborted on return.
    let ((stdout, t1), (stderr, t2), leaked) = match drained {
        Some(Ok((out, err))) => (out, err, false),
        _ => ((Vec::new(), true), (Vec::new(), true), true),
    };
    drop(killer); // a normal exit also ends whatever is left in the group
    Ok(ExecOutput {
        status,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        truncated: t1 || t2 || leaked,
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

    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_process_holding_the_pipes_cannot_hold_the_call() {
        // Regression: the pipe drain after exit was unbounded, so `sleep` below hung the call for its full 60 seconds.
        let dir = tempfile::tempdir().unwrap();
        let script = "sleep 60 & echo $! > bg.pid; echo done";
        let started = std::time::Instant::now();
        let out = run_command(
            Path::new("/bin/sh"),
            dir.path(),
            &["-c", script],
            Duration::from_secs(30),
            1000,
        )
        .await
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(out.status, Some(0));
        assert!(!out.timed_out);
        assert!(out.stdout.contains("done"), "{out:?}");
        let pid: u32 = std::fs::read_to_string(dir.path().join("bg.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The group kill reaches the background process (it may linger as a zombie for a moment).
        for _ in 0..50 {
            let alive = std::process::Command::new("/bin/kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !alive {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the background process survived");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_deadline_kills_a_command_and_still_returns_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        let out = run_command(
            Path::new("/bin/sh"),
            dir.path(),
            &["-c", "echo before; sleep 60"],
            Duration::from_secs(1),
            1000,
        )
        .await
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(out.timed_out);
        assert_eq!(out.status, None);
        assert!(out.stdout.contains("before"), "{out:?}");
    }

    #[test]
    fn values_are_redacted_before_serialisation() {
        let r = Redactor::with_secrets(&["a\"b\\c\nd-secret"]);
        let value = json!({"k": ["x a\"b\\c\nd-secret y", 5, null], "a\"b\\c\nd-secret": true});
        let redacted = r.apply_value(&value);
        assert_eq!(
            redacted,
            json!({"k": ["x [REDACTED] y", 5, null], "[REDACTED]": true})
        );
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
