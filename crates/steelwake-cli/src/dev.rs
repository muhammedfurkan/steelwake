//! `steelwake dev`: rebuild and restart on change.
//!
//! * Native file watching (`notify`) of `src/`, `Cargo.toml` and `steelwake.toml`, ignoring `target/`,
//!   `.git/` and editor/temp files, debounced.
//! * The built binary is run directly (not through `cargo run`), so killing it cannot orphan a
//!   grandchild; the child is `kill_on_drop` and is always reaped on exit, Ctrl-C, SIGTERM or SIGHUP.
//! * A failed rebuild keeps the last successful build running and says so (`STALE`).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;

use crate::output::{CliError, Out};
use crate::project::Project;
use crate::signals;

const DEBOUNCE: Duration = Duration::from_millis(300);

fn event(out: Out, name: &str, detail: &Value, human: &str) {
    if out.json {
        println!("{}", json!({"event": name, "detail": detail}));
    } else if !out.quiet {
        eprintln!("[steelwake dev] {human}");
    }
}

/// Paths whose changes must not trigger a rebuild.
pub(crate) fn ignored(path: &Path) -> bool {
    let text = path.to_string_lossy();
    path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("target" | ".git" | "node_modules")
        )
    }) || text.contains(".steelwake-tmp-")
        || text.ends_with('~')
        || text.ends_with(".swp")
        || text.ends_with(".swx")
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(".#") || (n.starts_with('#') && n.ends_with('#')))
}

/// Builds the project and returns the path of its binary.
async fn build(project: &Project, extra: &[String]) -> Result<PathBuf, ()> {
    let mut child = Command::new("cargo")
        .args([
            "build",
            "--message-format=json-render-diagnostics",
            "--manifest-path",
        ])
        .arg(project.manifest())
        .args(extra)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| ())?;
    let stdout = child.stdout.take().ok_or(())?;
    let mut lines = BufReader::new(stdout).lines();
    let mut executable = None;
    while let Ok(Some(line)) = lines.next_line().await {
        if let Ok(message) = serde_json::from_str::<Value>(&line) {
            if message["reason"] == "compiler-artifact"
                && message["target"]["name"] == project.name.as_str()
                && message["target"]["kind"]
                    .as_array()
                    .is_some_and(|k| k.iter().any(|k| k == "bin"))
            {
                if let Some(path) = message["executable"].as_str() {
                    executable = Some(PathBuf::from(path));
                }
            }
        }
    }
    let status = child.wait().await.map_err(|_| ())?;
    if status.success() {
        executable.ok_or(())
    } else {
        Err(())
    }
}

fn spawn(exe: &Path, port: u16, project: &Project) -> std::io::Result<Child> {
    Command::new(exe)
        .args(["serve", "--port", &port.to_string()])
        .current_dir(&project.root)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .spawn()
}

async fn stop(child: &mut Option<Child>) {
    if let Some(mut c) = child.take() {
        let _ = c.kill().await; // SIGKILL + reap
    }
}

/// Starts the file watcher for the project and forwards every non-ignored change to `tx`.
fn start_watcher(
    project: &Project,
    tx: mpsc::UnboundedSender<PathBuf>,
) -> Result<notify::RecommendedWatcher, CliError> {
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
        if let Ok(event) = result {
            if matches!(
                event.kind,
                notify::EventKind::Create(_)
                    | notify::EventKind::Modify(_)
                    | notify::EventKind::Remove(_)
            ) {
                for path in event.paths {
                    if !ignored(&path) {
                        let _ = tx.send(path);
                    }
                }
            }
        }
    })
    .map_err(|e| CliError::operation("SWKC-040", format!("cannot start the file watcher: {e}")))?;
    for (rel, mode) in [
        ("src", RecursiveMode::Recursive),
        ("Cargo.toml", RecursiveMode::NonRecursive),
        ("steelwake.toml", RecursiveMode::NonRecursive),
    ] {
        let path = project.root.join(rel);
        if path.exists() {
            watcher.watch(&path, mode).map_err(|e| {
                CliError::operation("SWKC-040", format!("cannot watch `{rel}`: {e}"))
            })?;
        }
    }
    Ok(watcher)
}

/// Builds the project and, on success, replaces the running child with the fresh build.
/// A failed build keeps the previous child running and reports it as stale.
async fn rebuild(
    out: Out,
    project: &Project,
    port: u16,
    cargo_args: &[String],
    child: &mut Option<Child>,
    last_good: &mut Option<PathBuf>,
) {
    event(out, "building", &json!({}), "building...");
    match build(project, cargo_args).await {
        Ok(exe) => {
            stop(child).await;
            match spawn(&exe, port, project) {
                Ok(c) => {
                    let pid = c.id();
                    *child = Some(c);
                    *last_good = Some(exe);
                    event(
                        out,
                        "started",
                        &json!({"pid": pid, "port": port}),
                        &format!("running (pid {}) on port {port}", pid.unwrap_or(0)),
                    );
                }
                Err(e) => event(
                    out,
                    "spawn_failed",
                    &json!({"error": e.to_string()}),
                    &format!("could not start the app: {e}"),
                ),
            }
        }
        Err(()) if last_good.is_some() && child.is_some() => {
            event(
                out,
                "stale",
                &json!({}),
                "build FAILED: STALE, still running the last successful build",
            );
        }
        Err(()) => event(
            out,
            "build_failed",
            &json!({}),
            "build FAILED; waiting for changes",
        ),
    }
}

pub(crate) async fn run(
    project: Project,
    port: u16,
    cargo_args: Vec<String>,
    out: Out,
) -> Result<(), CliError> {
    let (tx, mut rx) = mpsc::unbounded_channel::<PathBuf>();
    let _watcher = start_watcher(&project, tx)?;
    event(
        out,
        "watching",
        &json!({"root": project.root}),
        &format!("watching {}", project.root.display()),
    );

    let mut child: Option<Child> = None;
    let mut last_good: Option<PathBuf> = None;
    let mut shutdown = Box::pin(signals::shutdown());

    let mut pending = true; // build once at start
    loop {
        if pending {
            pending = false;
            // A termination signal during a (possibly long) build must not wait for it: dropping the build stops cargo.
            tokio::select! {
                () = rebuild(out, &project, port, &cargo_args, &mut child, &mut last_good) => {}
                () = &mut shutdown => break,
            }
        }
        tokio::select! {
            () = &mut shutdown => break,
            changed = rx.recv() => {
                let Some(first) = changed else { break };
                event(out, "change", &json!({"path": first}), &format!("change detected: {}", first.display()));
                // Debounce: swallow the burst that follows.
                while let Ok(Some(_)) = tokio::time::timeout(DEBOUNCE, rx.recv()).await {}
                pending = true;
            }
            status = async { match child.as_mut() { Some(c) => c.wait().await, None => std::future::pending().await } } => {
                child = None;
                event(out, "exited", &json!({"status": status.ok().and_then(|s| s.code())}), "the app exited; waiting for changes");
            }
        }
    }
    event(out, "shutdown", &json!({}), "shutting down");
    stop(&mut child).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::ignored;

    #[test]
    fn ignore_rules() {
        for p in [
            "/p/target/debug/x",
            "/p/.git/HEAD",
            "/p/src/.main.rs.steelwake-tmp-1",
            "/p/src/a.rs~",
            "/p/src/.a.rs.swp",
            "/p/src/.#a.rs",
            "/p/src/#a.rs#",
        ] {
            assert!(ignored(Path::new(p)), "{p}");
        }
        for p in [
            "/p/src/main.rs",
            "/p/Cargo.toml",
            "/p/steelwake.toml",
            "/p/src/modules/mod.rs",
        ] {
            assert!(!ignored(Path::new(p)), "{p}");
        }
    }
}
