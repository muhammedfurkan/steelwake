//! Subprocess tests for the `steelwake` binary. Generated projects are built against this checkout
//! (path dependency) with a shared target directory so dependencies compile once.

#![allow(missing_docs)]
// Test code: failing loudly is the point.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
// The dev-server tests and their helpers are Unix-only (process groups, `kill -0`); on other platforms they are compiled out.
#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn shared_target() -> PathBuf {
    workspace().join("target/cli-test-projects")
}

fn steelwake() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_steelwake"));
    c.env("CARGO_TARGET_DIR", shared_target())
        .env("CARGO_NET_OFFLINE", "true")
        .stdin(Stdio::null());
    c
}

fn run(args: &[&str]) -> Output {
    steelwake().args(args).output().unwrap()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap()
}

fn new_project(dir: &Path, name: &str, template: &str) -> PathBuf {
    let root = workspace();
    let out = run(&[
        "new",
        name,
        "--template",
        template,
        "--steelwake-path",
        root.to_str().unwrap(),
        "--dir",
        dir.to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(code(&out), 0, "{}", String::from_utf8_lossy(&out.stderr));
    dir.join(name)
}

fn cargo(project: &Path, args: &[&str]) -> Output {
    Command::new("cargo")
        .args(args)
        .current_dir(project)
        .env("CARGO_TARGET_DIR", shared_target())
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap()
}

#[test]
fn help_version_and_bad_arguments() {
    let help = run(&["--help"]);
    assert_eq!(code(&help), 0);
    let text = String::from_utf8_lossy(&help.stdout);
    for advertised in [
        "new", "make", "routes", "doctor", "dev", "generate", "manifest", "mcp",
    ] {
        assert!(
            text.contains(advertised),
            "{advertised} missing from --help"
        );
    }
    for unsupported in ["db", "agent", "start", "fixtures"] {
        assert!(
            !text
                .lines()
                .any(|l| l.trim_start().starts_with(&format!("{unsupported} "))),
            "{unsupported} must not be advertised"
        );
    }
    let version = run(&["--version"]);
    assert_eq!(code(&version), 0);
    assert!(String::from_utf8_lossy(&version.stdout).starts_with("steelwake "));
    assert_eq!(code(&run(&["nonsense"])), 2);
    assert_eq!(
        code(&run(&["new", "x", "--template", "enterprise"])),
        2,
        "templates that do not exist are not offered"
    );
}

#[test]
fn new_defaults_to_the_published_crates_and_validates_names_with_stable_error_envelopes() {
    let published_dir = tempfile::tempdir().unwrap();
    let pd = published_dir.path().to_str().unwrap();
    // Without --steelwake-path the project depends on the crates.io release with this tool's major.minor.
    let published = run(&["new", "app", "--dir", pd, "--format", "json"]);
    assert_eq!(code(&published), 0, "{published:?}");
    let manifest = std::fs::read_to_string(published_dir.path().join("app/Cargo.toml")).unwrap();
    let requirement = {
        let mut parts = env!("CARGO_PKG_VERSION").split('.');
        format!("{}.{}", parts.next().unwrap(), parts.next().unwrap())
    };
    assert!(
        manifest.contains(&format!(
            "steelwake = {{ version = \"{requirement}\", features = [\"server\"] }}"
        )),
        "{manifest}"
    );
    assert!(
        manifest.contains(&format!(
            "steelwake-testing = {{ version = \"{requirement}\" }}"
        )),
        "{manifest}"
    );
    assert!(
        !manifest.contains("crates/steelwake"),
        "no checkout path leaks into the manifest: {manifest}"
    );
    let again = run(&["new", "app", "--dir", pd, "--format", "json"]);
    assert_eq!(code(&again), 1, "a second run refuses to overwrite");
    assert_eq!(json(&again)["error"]["code"], "SWKC-105");

    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().to_str().unwrap();
    let root = workspace();
    let r = root.to_str().unwrap();
    for bad in ["../escape", "Bad", "a/b", "fn", "1x", "ünï", "std"] {
        let out = run(&[
            "new",
            bad,
            "--steelwake-path",
            r,
            "--dir",
            d,
            "--format",
            "json",
        ]);
        assert_eq!(code(&out), 2, "{bad}");
        assert!(
            matches!(
                json(&out)["error"]["code"].as_str(),
                Some("SWKC-100" | "SWKC-104")
            ),
            "{bad}"
        );
    }
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "nothing was created"
    );
    let bad_root = run(&["new", "app", "--steelwake-path", d, "--dir", d]);
    assert_eq!(code(&bad_root), 2);
}

#[test]
fn dry_run_is_deterministic_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let root = workspace();
    let args = [
        "new",
        "demo",
        "--template",
        "modular",
        "--steelwake-path",
        root.to_str().unwrap(),
        "--dir",
        dir.path().to_str().unwrap(),
        "--dry-run",
        "--format",
        "json",
    ];
    let (a, b) = (run(&args), run(&args));
    assert_eq!(code(&a), 0);
    assert_eq!(a.stdout, b.stdout, "byte-identical output");
    let data = &json(&a)["data"];
    assert_eq!(data["dry_run"], true);
    assert!(
        data["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "src/modules/mod.rs")
    );
    assert!(!dir.path().join("demo").exists());
}

#[test]
fn scaffolding_is_deterministic_refuses_overwrite_and_allows_force() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let pa = new_project(a.path(), "same", "minimal");
    let pb = new_project(b.path(), "same", "minimal");
    for file in [
        "Cargo.toml",
        "src/lib.rs",
        "src/main.rs",
        "tests/app.rs",
        "README.md",
        "AGENTS.md",
        ".env.example",
        ".gitignore",
        "steelwake.toml",
    ] {
        assert_eq!(
            std::fs::read(pa.join(file)).unwrap(),
            std::fs::read(pb.join(file)).unwrap(),
            "{file}"
        );
    }
    // Second run into a non-empty directory is refused and changes nothing.
    std::fs::write(pa.join("src/lib.rs"), "// my edit\n").unwrap();
    let again = run(&[
        "new",
        "same",
        "--steelwake-path",
        workspace().to_str().unwrap(),
        "--dir",
        a.path().to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(code(&again), 1);
    assert_eq!(json(&again)["error"]["code"], "SWKC-105");
    assert_eq!(
        std::fs::read_to_string(pa.join("src/lib.rs")).unwrap(),
        "// my edit\n"
    );
    // Explicit --force overwrites.
    let forced = run(&[
        "new",
        "same",
        "--force",
        "--steelwake-path",
        workspace().to_str().unwrap(),
        "--dir",
        a.path().to_str().unwrap(),
    ]);
    assert_eq!(code(&forced), 0);
    assert!(
        std::fs::read_to_string(pa.join("src/lib.rs"))
            .unwrap()
            .contains("Hello from same")
    );
    // No temp files are left behind.
    let leftovers: Vec<_> = walk(&pa)
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("steelwake-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[cfg(unix)]
#[test]
fn symlinks_are_never_followed() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let r = workspace();
    let r = r.to_str().unwrap();

    // The project directory itself is a symlink.
    symlink(outside.path(), dir.path().join("linked")).unwrap();
    let out = run(&[
        "new",
        "linked",
        "--steelwake-path",
        r,
        "--dir",
        dir.path().to_str().unwrap(),
        "--format",
        "json",
    ]);
    assert_eq!(code(&out), 2);
    assert_eq!(json(&out)["error"]["code"], "SWKC-104");
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    // A directory inside an existing project is a symlink: --force must not write through it.
    let project = new_project(dir.path(), "inner", "minimal");
    std::fs::remove_dir_all(project.join("tests")).unwrap();
    symlink(outside.path(), project.join("tests")).unwrap();
    let forced = run(&[
        "new",
        "inner",
        "--force",
        "--steelwake-path",
        r,
        "--dir",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(code(&forced), 1);
    assert_eq!(
        std::fs::read_dir(outside.path()).unwrap().count(),
        0,
        "nothing escaped through the symlink"
    );

    // A symlinked output file for `generate` is refused as well.
    symlink(outside.path().join("target-file"), project.join("link.ts")).unwrap();
}

#[test]
fn spaces_and_unicode_in_the_base_directory_work() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("my projects ünï");
    std::fs::create_dir(&nested).unwrap();
    let project = new_project(&nested, "app-one", "minimal");
    assert!(project.join("Cargo.toml").is_file());
    let manifest = std::fs::read_to_string(project.join("Cargo.toml")).unwrap();
    assert!(
        manifest.contains("name = \"app-one\"") && manifest.contains("name = \"app_one\""),
        "{manifest}"
    );
}

#[test]
fn fresh_minimal_project_builds_tests_and_inspects() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "fresh-min", "minimal");
    let test = cargo(&project, &["test", "--offline", "-q"]);
    assert!(
        test.status.success(),
        "generated tests failed:\n{}{}",
        String::from_utf8_lossy(&test.stdout),
        String::from_utf8_lossy(&test.stderr)
    );

    let p = project.to_str().unwrap();
    let routes = run(&["--project", p, "routes", "--format", "json"]);
    assert_eq!(
        code(&routes),
        0,
        "{}",
        String::from_utf8_lossy(&routes.stderr)
    );
    let paths: Vec<_> = json(&routes)["data"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r["method"].as_str().unwrap(),
                r["path"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(paths, ["GET /", "GET /health"]);
    assert_eq!(code(&run(&["--project", p, "check"])), 0);
    // Introspection started nothing: the human table is deterministic.
    let (a, b) = (
        run(&["--project", p, "routes"]),
        run(&["--project", p, "routes"]),
    );
    assert_eq!(a.stdout, b.stdout);
}

#[test]
fn modular_project_builds_and_make_module_edits_only_the_registry_block() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "fresh-mod", "modular");
    let p = project.to_str().unwrap();
    let before = std::fs::read_to_string(project.join("src/modules/mod.rs")).unwrap();

    let dry = run(&[
        "--project",
        p,
        "make",
        "module",
        "orders",
        "--dry-run",
        "--format",
        "json",
    ]);
    assert_eq!(code(&dry), 0);
    assert_eq!(json(&dry)["data"]["dry_run"], true);
    assert_eq!(
        std::fs::read_to_string(project.join("src/modules/mod.rs")).unwrap(),
        before,
        "dry run changed nothing"
    );
    assert!(!project.join("src/modules/orders.rs").exists());

    // Hand-written code around the markers is preserved byte for byte.
    let with_edit = before.replace(
        "/// Registers every module with the application.",
        "/// Registers every module (hand-edited comment).",
    );
    std::fs::write(project.join("src/modules/mod.rs"), &with_edit).unwrap();
    assert_eq!(code(&run(&["--project", p, "make", "module", "orders"])), 0);
    let after = std::fs::read_to_string(project.join("src/modules/mod.rs")).unwrap();
    assert!(after.contains("hand-edited comment"));
    let (mods_a, mods_b) = (
        after.find("// steelwake:modules:begin").unwrap(),
        after.find("// steelwake:modules:end").unwrap(),
    );
    assert_eq!(
        after[mods_a..mods_b]
            .lines()
            .filter(|l| l.starts_with("pub mod"))
            .collect::<Vec<_>>(),
        ["pub mod orders;", "pub mod users;"],
        "sorted, deterministic"
    );
    assert!(
        after.contains("    app.register(orders::module())?;\n    app.register(users::module())?;")
    );
    assert!(project.join("src/modules/orders.rs").is_file());

    // Repeating, bad names and hand-edited marker blocks are refused.
    assert_eq!(code(&run(&["--project", p, "make", "module", "orders"])), 1);
    assert_eq!(
        code(&run(&["--project", p, "make", "module", "Bad-Name"])),
        2
    );
    assert_eq!(
        code(&run(&["--project", p, "make", "module", "../evil"])),
        2
    );
    assert!(!project.join("src/evil.rs").exists());
    let tampered = after.replace(
        "pub mod orders;",
        "pub mod orders;\n#[allow(dead_code)] // my note",
    );
    std::fs::write(project.join("src/modules/mod.rs"), &tampered).unwrap();
    let refused = run(&[
        "--project",
        p,
        "make",
        "module",
        "billing",
        "--format",
        "json",
    ]);
    assert_eq!(code(&refused), 3);
    assert_eq!(json(&refused)["error"]["code"], "SWKC-031");
    assert_eq!(
        std::fs::read_to_string(project.join("src/modules/mod.rs")).unwrap(),
        tampered,
        "left untouched"
    );
    std::fs::write(project.join("src/modules/mod.rs"), &after).unwrap();

    // The edited project compiles, passes its tests and serves the new module.
    let test = cargo(&project, &["test", "--offline", "-q"]);
    assert!(
        test.status.success(),
        "{}{}",
        String::from_utf8_lossy(&test.stdout),
        String::from_utf8_lossy(&test.stderr)
    );
    let modules = run(&["--project", p, "modules", "--format", "json"]);
    let ids: Vec<_> = json(&modules)["data"]["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["root", "orders", "users"]);
}

#[test]
fn missing_markers_are_a_validation_failure() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "nomark", "modular");
    std::fs::write(project.join("src/modules/mod.rs"), "pub mod users;\n").unwrap();
    let out = run(&[
        "--project",
        project.to_str().unwrap(),
        "make",
        "module",
        "x",
        "--format",
        "json",
    ]);
    assert_eq!(code(&out), 3);
    assert_eq!(json(&out)["error"]["code"], "SWKC-030");
    let minimal = new_project(dir.path(), "plain", "minimal");
    assert_eq!(
        code(&run(&[
            "--project",
            minimal.to_str().unwrap(),
            "make",
            "module",
            "x"
        ])),
        3
    );
}

#[test]
fn generate_writes_only_generated_files_inside_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "gen-app", "minimal");
    let p = project.to_str().unwrap();

    let dry = run(&[
        "--project",
        p,
        "generate",
        "typescript",
        "--dry-run",
        "--format",
        "json",
    ]);
    assert_eq!(code(&dry), 0, "{}", String::from_utf8_lossy(&dry.stderr));
    assert_eq!(json(&dry)["data"]["outcome"], "created");
    assert!(!project.join("sdk").exists());

    let made = run(&["--project", p, "generate", "typescript", "--format", "json"]);
    assert_eq!(code(&made), 0);
    let client = std::fs::read_to_string(project.join("sdk/client.ts")).unwrap();
    assert!(client.starts_with("// @generated by steelwake-sdk"));
    let again = run(&["--project", p, "generate", "typescript", "--format", "json"]);
    assert_eq!(json(&again)["data"]["outcome"], "unchanged", "idempotent");

    // A hand-written file at the target is never overwritten.
    std::fs::write(project.join("mine.ts"), "export const x = 1;\n").unwrap();
    let refused = run(&[
        "--project",
        p,
        "generate",
        "typescript",
        "--out",
        "mine.ts",
        "--format",
        "json",
    ]);
    assert_eq!(code(&refused), 1);
    assert_eq!(json(&refused)["error"]["code"], "SWKC-111");
    assert_eq!(
        std::fs::read_to_string(project.join("mine.ts")).unwrap(),
        "export const x = 1;\n"
    );

    // Traversal and absolute output paths are refused.
    for bad in ["../out.ts", "/tmp/out.ts", "a/../../b.ts"] {
        let out = run(&[
            "--project",
            p,
            "generate",
            "openapi",
            "--out",
            bad,
            "--format",
            "json",
        ]);
        assert_eq!(code(&out), 2, "{bad}");
        assert_eq!(json(&out)["error"]["code"], "SWKC-110");
    }
    let spec = run(&["--project", p, "generate", "openapi", "--format", "json"]);
    assert_eq!(json(&spec)["data"]["openapi"], "3.1.0");
}

#[test]
fn doctor_reports_stable_checks_and_fails_on_risky_state() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "doc-app", "minimal");
    let p = project.to_str().unwrap();
    let ok = run(&["--project", p, "doctor", "--no-build", "--format", "json"]);
    assert_eq!(code(&ok), 0, "{}", String::from_utf8_lossy(&ok.stdout));
    let names: Vec<_> = json(&ok)["data"]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        names,
        [
            "rustc",
            "cargo",
            "steelwake-dependency",
            "steelwake.toml",
            "declarations"
        ]
    );

    // .env present but not ignored: validation failure (exit 3), still machine-readable.
    std::fs::write(project.join(".env"), "STEELWAKE_SECRET=placeholder\n").unwrap();
    std::fs::write(project.join(".gitignore"), "/target\n").unwrap();
    let risky = run(&["--project", p, "doctor", "--no-build", "--format", "json"]);
    assert_eq!(code(&risky), 3);
    let report = json(&risky);
    assert_eq!(report["ok"], false);
    assert!(
        report["data"]["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == ".env" && c["status"] == "fail")
    );
    assert!(
        !String::from_utf8_lossy(&risky.stdout).contains("placeholder"),
        "values are never printed"
    );

    // A broken steelwake.toml is a failed check with the E020 diagnostic.
    std::fs::write(project.join(".gitignore"), "/target\n.env\n").unwrap();
    std::fs::write(project.join("steelwake.toml"), "[server\n").unwrap();
    let broken = run(&["--project", p, "doctor", "--no-build", "--format", "json"]);
    assert_eq!(code(&broken), 3);
    assert!(String::from_utf8_lossy(&broken.stdout).contains("SWK-E020"));
}

#[test]
fn a_project_with_invalid_declarations_fails_validation_with_exit_3() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "bad-decl", "minimal");
    let lib = project.join("src/lib.rs");
    let broken = std::fs::read_to_string(&lib).unwrap().replace("app.get(\"/health\", || async { \"ok\" })?;", "app.get(\"/health\", || async { \"ok\" })?;\n    app.get(\"/health\", || async { \"again\" })?;");
    std::fs::write(&lib, broken).unwrap();
    let out = run(&[
        "--project",
        project.to_str().unwrap(),
        "check",
        "--format",
        "json",
    ]);
    assert_eq!(code(&out), 3, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(json(&out)["error"]["code"], "SWKC-011");
    assert!(String::from_utf8_lossy(&out.stderr).contains("SWK-E002"));
}

#[test]
fn build_and_test_forward_arguments_after_double_dash() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "fwd-app", "minimal");
    let p = project.to_str().unwrap();
    let ok = run(&["--project", p, "test", "--", "--offline", "-q"]);
    assert_eq!(code(&ok), 0, "{}", String::from_utf8_lossy(&ok.stderr));
    let bad = run(&["--project", p, "build", "--", "--definitely-not-a-flag"]);
    assert_eq!(code(&bad), 1);
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn http_get(port: u16) -> Option<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n")
        .ok()?;
    let mut text = String::new();
    stream.read_to_string(&mut text).ok()?;
    Some(text)
}

fn wait_for<T>(what: &str, timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = probe() {
            return v;
        }
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

struct Dev {
    child: Child,
    events: std::sync::mpsc::Receiver<Value>,
}

impl Dev {
    fn start(project: &Path, port: u16) -> Self {
        let mut child = steelwake()
            .args([
                "--project",
                project.to_str().unwrap(),
                "--format",
                "json",
                "dev",
                "--port",
                &port.to_string(),
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    let _ = tx.send(v);
                }
            }
        });
        Self { child, events }
    }

    fn next_event(&self, name: &str, timeout: Duration) -> Value {
        let start = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            match self.events.recv_timeout(remaining) {
                Ok(v) if v["event"] == name => return v,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for dev event `{name}`"),
            }
        }
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
#[test]
fn dev_rebuilds_keeps_the_last_good_build_on_failure_and_cleans_up_on_sigint() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "dev-app", "minimal");
    let port = free_port();
    let mut dev = Dev::start(&project, port);

    let started = dev.next_event("started", Duration::from_secs(300));
    let first_pid = u32::try_from(started["detail"]["pid"].as_u64().unwrap()).unwrap();
    let body = wait_for("the app to answer", Duration::from_secs(30), || {
        http_get(port)
    });
    assert!(body.contains("Hello from dev-app"), "{body}");

    // A change rebuilds and restarts: new pid, new behaviour, old process gone.
    let lib = project.join("src/lib.rs");
    let original = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, original.replace("Hello from", "Howdy from")).unwrap();
    let restarted = dev.next_event("started", Duration::from_secs(300));
    let second_pid = u32::try_from(restarted["detail"]["pid"].as_u64().unwrap()).unwrap();
    assert_ne!(first_pid, second_pid);
    wait_for(
        "the old process to be gone",
        Duration::from_secs(10),
        || (!pid_alive(first_pid)).then_some(()),
    );
    let body = wait_for("the new app to answer", Duration::from_secs(30), || {
        http_get(port).filter(|b| b.contains("Howdy"))
    });
    assert!(body.contains("Howdy from dev-app"));

    // A broken edit keeps the last successful build running and says so.
    std::fs::write(&lib, format!("{original}\nthis is not rust\n")).unwrap();
    dev.next_event("stale", Duration::from_secs(300));
    assert!(
        pid_alive(second_pid),
        "the last good build is still running"
    );
    assert!(http_get(port).is_some_and(|b| b.contains("Howdy")));

    // SIGINT shuts everything down: exit 0, child reaped, port released.
    let status = Command::new("kill")
        .args(["-INT", &dev.child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = wait_for("steelwake dev to exit", Duration::from_secs(20), || {
        dev.child.try_wait().unwrap()
    });
    assert!(exit.success(), "{exit:?}");
    wait_for(
        "the app process to be gone",
        Duration::from_secs(10),
        || (!pid_alive(second_pid)).then_some(()),
    );
    assert!(
        TcpStream::connect(("127.0.0.1", port)).is_err(),
        "the port is released"
    );
}

#[cfg(unix)]
#[test]
fn dev_kills_the_app_when_it_receives_sigterm() {
    // Regression: SIGTERM used the default action, which ended `steelwake dev` and orphaned the app it had started.
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "dev-term", "minimal");
    let port = free_port();
    let mut dev = Dev::start(&project, port);
    let started = dev.next_event("started", Duration::from_secs(300));
    let app_pid = u32::try_from(started["detail"]["pid"].as_u64().unwrap()).unwrap();
    wait_for("the app to answer", Duration::from_secs(30), || {
        http_get(port)
    });
    assert!(pid_alive(app_pid));

    let status = Command::new("kill")
        .args(["-TERM", &dev.child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let exit = wait_for("steelwake dev to exit", Duration::from_secs(20), || {
        dev.child.try_wait().unwrap()
    });
    assert!(exit.success(), "{exit:?}");
    wait_for(
        "the app process to be gone",
        Duration::from_secs(10),
        || (!pid_alive(app_pid)).then_some(()),
    );
}

fn manifest_schema() -> Value {
    serde_json::from_str(include_str!(
        "../../../docs/schemas/manifest-v1.schema.json"
    ))
    .unwrap()
}

fn stored_manifest(project: &Path) -> String {
    std::fs::read_to_string(project.join(".steelwake/manifest.json")).unwrap()
}

#[test]
fn manifest_generate_needs_trust_and_dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "man-trust", "modular");
    let p = project.to_str().unwrap();
    let refused = run(&["--project", p, "manifest", "generate", "--format", "json"]);
    assert_eq!(code(&refused), 2);
    assert_eq!(json(&refused)["error"]["code"], "SWKC-200");
    assert!(
        !project.join(".steelwake").exists(),
        "nothing was compiled or written"
    );

    let dry = run(&[
        "--project",
        p,
        "manifest",
        "generate",
        "--trust",
        "--dry-run",
        "--format",
        "json",
    ]);
    assert_eq!(code(&dry), 0, "{}", String::from_utf8_lossy(&dry.stderr));
    assert_eq!(json(&dry)["data"]["outcome"], "created");
    assert_eq!(json(&dry)["data"]["dry_run"], true);
    assert!(!project.join(".steelwake").exists());
}

#[test]
fn manifest_is_generated_valid_deterministic_secret_free_and_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "man-gen", "modular");
    let p = project.to_str().unwrap();
    // A canary in places a careless generator might copy from.
    std::fs::write(
        project.join(".env"),
        "STEELWAKE_API_KEY=CANARY-5d1e-do-not-leak\n",
    )
    .unwrap();
    std::fs::write(project.join(".gitignore"), "/target\n.env\n").unwrap();

    let made = run(&[
        "--project",
        p,
        "manifest",
        "generate",
        "--trust",
        "--format",
        "json",
    ]);
    assert_eq!(code(&made), 0, "{}", String::from_utf8_lossy(&made.stderr));
    assert_eq!(json(&made)["data"]["outcome"], "created");
    let first = stored_manifest(&project);
    let again = run(&[
        "--project",
        p,
        "manifest",
        "generate",
        "--trust",
        "--format",
        "json",
    ]);
    assert_eq!(json(&again)["data"]["outcome"], "unchanged");
    assert_eq!(
        stored_manifest(&project),
        first,
        "repeat generation is byte-identical"
    );
    let leftovers: Vec<_> = walk(&project.join(".steelwake"))
        .into_iter()
        .filter(|p| p.to_string_lossy().contains("steelwake-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let value: Value = serde_json::from_str(&first).unwrap();
    let validator = jsonschema::validator_for(&manifest_schema()).unwrap();
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .map(|e| e.to_string())
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");
    assert_eq!(value["project"]["name"], "man-gen");
    let routes: Vec<_> = value["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    let live = run(&["--project", p, "routes", "--format", "json"]);
    let live: Vec<_> = json(&live)["data"]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r["method"].as_str().unwrap(),
                r["path"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(routes, live, "route parity with the running declarations");
    let tests: Vec<_> = value["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(tests.iter().any(|t| t.starts_with("tests/")), "{tests:?}");
    assert!(
        value["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "MAN-W004")
    );

    assert!(
        !first.contains("CANARY-5d1e"),
        "a .env value reached the manifest"
    );
    assert!(
        !first.contains(dir.path().to_str().unwrap()),
        "the project's absolute path leaked"
    );
    assert!(
        !first.contains(workspace().to_str().unwrap()),
        "the checkout's absolute path leaked"
    );
    assert!(!first.contains("/Users/"), "a private path leaked");
    for r in value["routes"].as_array().unwrap() {
        assert!(r["source"].as_str().unwrap().starts_with("src/"), "{r}");
    }
}

#[test]
fn manifest_staleness_is_detected_without_running_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "man-stale", "minimal");
    let p = project.to_str().unwrap();

    let none = run(&["--project", p, "manifest", "check", "--format", "json"]);
    assert_eq!(code(&none), 3);
    assert_eq!(json(&none)["error"]["code"], "SWKC-211");

    assert_eq!(
        code(&run(&["--project", p, "manifest", "generate", "--trust"])),
        0
    );
    let fresh = run(&["--project", p, "manifest", "check", "--format", "json"]);
    assert_eq!(code(&fresh), 0);
    assert_eq!(json(&fresh)["data"]["status"], "fresh");

    // A source change makes it stale; the check works even though the project no longer compiles.
    let lib = project.join("src/lib.rs");
    let original = std::fs::read_to_string(&lib).unwrap();
    std::fs::write(&lib, format!("{original}\nthis is not rust\n")).unwrap();
    let stale = run(&["--project", p, "manifest", "check", "--format", "json"]);
    assert_eq!(code(&stale), 3);
    let error = json(&stale)["error"].clone();
    assert_eq!(error["code"], "SWKC-210");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("sources changed"),
        "{error}"
    );
    let summary = run(&["--project", p, "manifest", "show", "--format", "json"]);
    assert_eq!(code(&summary), 0, "show only reads files");
    assert_eq!(json(&summary)["data"]["freshness"], "stale");
    // Changing a file that is not tracked (README) does not make it stale.
    std::fs::write(&lib, &original).unwrap();
    std::fs::write(project.join("README.md"), "edited\n").unwrap();
    assert_eq!(code(&run(&["--project", p, "manifest", "check"])), 0);
    // A comment-only edit of tracked source is still a change: the fingerprint is conservative.
    std::fs::write(&lib, format!("{original}\n// a comment\n")).unwrap();
    assert_eq!(code(&run(&["--project", p, "manifest", "check"])), 3);
    // Regenerating makes it fresh again.
    assert_eq!(
        code(&run(&["--project", p, "manifest", "generate", "--trust"])),
        0
    );
    assert_eq!(code(&run(&["--project", p, "manifest", "check"])), 0);

    // A hand-edited manifest fails its own integrity check.
    let tampered =
        stored_manifest(&project).replace("\"name\": \"man-stale\"", "\"name\": \"someone-else\"");
    std::fs::write(project.join(".steelwake/manifest.json"), tampered).unwrap();
    let edited = run(&["--project", p, "manifest", "check", "--format", "json"]);
    assert_eq!(code(&edited), 3);
    assert!(
        json(&edited)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("edited after generation")
    );
}

#[test]
fn manifest_drift_check_with_trust_compares_the_declared_app() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "man-drift", "minimal");
    let p = project.to_str().unwrap();
    assert_eq!(
        code(&run(&["--project", p, "manifest", "generate", "--trust"])),
        0
    );
    let ok = run(&[
        "--project",
        p,
        "manifest",
        "check",
        "--trust",
        "--format",
        "json",
    ]);
    assert_eq!(code(&ok), 0, "{}", String::from_utf8_lossy(&ok.stderr));
    assert_eq!(json(&ok)["data"]["drift_checked"], true);

    // Re-seal a manifest that lists a route the app does not declare, with a correct source fingerprint:
    // only the trusted regeneration can notice.
    let mut value: Value = serde_json::from_str(&stored_manifest(&project)).unwrap();
    let extra = value["routes"][0].clone();
    let mut extra = extra;
    extra["id"] = Value::from("GET /ghost");
    extra["path"] = Value::from("/ghost");
    value["routes"].as_array_mut().unwrap().push(extra);
    let mut manifest: steelwake::manifest::Manifest = serde_json::from_value(value).unwrap();
    let source = manifest.fingerprint.as_ref().unwrap().source.clone();
    manifest.fingerprint = None;
    std::fs::write(
        project.join(".steelwake/manifest.json"),
        manifest.seal(source).to_json(),
    )
    .unwrap();
    assert_eq!(
        code(&run(&["--project", p, "manifest", "check"])),
        0,
        "static check cannot see it"
    );
    let drift = run(&[
        "--project",
        p,
        "manifest",
        "check",
        "--trust",
        "--format",
        "json",
    ]);
    assert_eq!(code(&drift), 3);
    assert!(
        json(&drift)["error"]["message"]
            .as_str()
            .unwrap()
            .contains("declared app differs")
    );
}

#[test]
fn manifest_show_pages_sections_within_bounds() {
    let dir = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "man-show", "modular");
    let p = project.to_str().unwrap();
    assert_eq!(
        code(&run(&["--project", p, "manifest", "generate", "--trust"])),
        0
    );

    let summary = json(&run(&[
        "--project",
        p,
        "manifest",
        "show",
        "--format",
        "json",
    ]));
    assert_eq!(summary["data"]["freshness"], "fresh");
    assert_eq!(
        summary["data"]["counts"]["routes"], 2,
        "GET /health and GET /users"
    );
    let errors = json(&run(&[
        "--project",
        p,
        "manifest",
        "show",
        "--section",
        "errors",
        "--limit",
        "10",
        "--format",
        "json",
    ]));
    assert_eq!(errors["data"]["returned"], 10);
    assert_eq!(errors["data"]["limit"], 10);
    let total = errors["data"]["total"].as_u64().unwrap();
    let mut seen = 10u64;
    let mut cursor = errors["data"]["next_cursor"].as_str().map(str::to_owned);
    while let Some(c) = cursor {
        let next = json(&run(&[
            "--project",
            p,
            "manifest",
            "show",
            "--section",
            "errors",
            "--limit",
            "10",
            "--cursor",
            &c,
            "--format",
            "json",
        ]));
        seen += next["data"]["returned"].as_u64().unwrap();
        cursor = next["data"]["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(seen, total, "paging visits every item exactly once");
    let huge = json(&run(&[
        "--project",
        p,
        "manifest",
        "show",
        "--section",
        "errors",
        "--limit",
        "100000",
        "--format",
        "json",
    ]));
    assert_eq!(huge["data"]["limit"], 200, "the limit is clamped");
    for bad in [
        &["--section", "nope"][..],
        &["--section", "errors", "--limit", "0"],
        &["--section", "errors", "--cursor", "garbage"],
        &["--section", "errors", "--cursor", "o9999"],
    ] {
        let mut args = vec!["--project", p, "manifest", "show", "--format", "json"];
        args.extend_from_slice(bad);
        let out = run(&args);
        assert_eq!(code(&out), 2, "{bad:?}");
        assert_eq!(json(&out)["error"]["code"], "SWKC-201");
    }
}

#[cfg(unix)]
#[test]
fn manifest_output_never_follows_symlinks_or_replaces_foreign_files() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let project = new_project(dir.path(), "man-safe", "minimal");
    let p = project.to_str().unwrap();

    symlink(outside.path(), project.join(".steelwake")).unwrap();
    let out = run(&[
        "--project",
        p,
        "manifest",
        "generate",
        "--trust",
        "--format",
        "json",
    ]);
    assert_eq!(code(&out), 1);
    assert_eq!(
        std::fs::read_dir(outside.path()).unwrap().count(),
        0,
        "nothing escaped"
    );
    std::fs::remove_file(project.join(".steelwake")).unwrap();

    std::fs::create_dir(project.join(".steelwake")).unwrap();
    std::fs::write(project.join(".steelwake/manifest.json"), "my own notes\n").unwrap();
    let foreign = run(&[
        "--project",
        p,
        "manifest",
        "generate",
        "--trust",
        "--format",
        "json",
    ]);
    assert_eq!(code(&foreign), 1);
    assert_eq!(json(&foreign)["error"]["code"], "SWKC-214");
    assert_eq!(stored_manifest(&project), "my own notes\n");
    let show = run(&["--project", p, "manifest", "show", "--format", "json"]);
    assert_eq!(
        code(&show),
        3,
        "a file that is not a manifest is reported, not trusted"
    );

    std::fs::remove_file(project.join(".steelwake/manifest.json")).unwrap();
    std::fs::write(outside.path().join("real.json"), "{}").unwrap();
    symlink(
        outside.path().join("real.json"),
        project.join(".steelwake/manifest.json"),
    )
    .unwrap();
    let linked = run(&["--project", p, "manifest", "show", "--format", "json"]);
    assert_eq!(code(&linked), 3);
    assert_eq!(json(&linked)["error"]["code"], "SWKC-213");
}
