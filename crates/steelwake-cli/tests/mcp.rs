//! The MCP server over real stdio: handshake (both protocol eras), framing, malformed input,
//! permissions, traversal, output caps, cancellation, deadlines and environment scrubbing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const MODERN: &str = "2026-07-28";
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPS_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
const READ_TOOLS: [&str; 8] = [
    "get_dependencies",
    "get_diagnostics",
    "get_documentation",
    "get_project_context",
    "get_schema",
    "inspect_module",
    "list_modules",
    "list_routes",
];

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

fn steelwake_command() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_steelwake"));
    c.env("CARGO_TARGET_DIR", shared_target())
        .env("CARGO_NET_OFFLINE", "true");
    c
}

fn run_ok(args: &[&str]) {
    let out = steelwake_command().args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A generated project with a manifest, ready to be served.
fn project(dir: &Path, name: &str, template: &str) -> PathBuf {
    let root = workspace();
    run_ok(&[
        "new",
        name,
        "--template",
        template,
        "--steelwake-path",
        root.to_str().unwrap(),
        "--dir",
        dir.to_str().unwrap(),
    ]);
    let path = dir.join(name);
    run_ok(&[
        "--project",
        path.to_str().unwrap(),
        "manifest",
        "generate",
        "--trust",
    ]);
    path
}

struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next_id: u64,
}

impl Mcp {
    fn start(project: &Path, flags: &[&str], env: &[(&str, &str)]) -> Self {
        let mut command = steelwake_command();
        command
            .args(["--project", project.to_str().unwrap(), "mcp", "serve"])
            .args(flags);
        for (k, v) in env {
            command.env(k, v);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        Self {
            child,
            stdin,
            lines,
            next_id: 1,
        }
    }

    fn send_raw(&mut self, text: &str) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    fn send(&mut self, message: &Value) {
        self.send_raw(&message.to_string());
    }

    /// Every line on stdout must be a JSON-RPC message: that is the protocol-only-stdout guarantee.
    fn recv(&self, timeout: Duration) -> Option<Value> {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => {
                let value: Value = serde_json::from_str(&line)
                    .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line:?}"));
                assert_eq!(value["jsonrpc"], "2.0", "{line}");
                assert!(!line.contains('\n'));
                Some(value)
            }
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("the server closed stdout"),
        }
    }

    fn recv_for(&self, id: &Value, timeout: Duration) -> Value {
        let start = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            let message = self
                .recv(remaining)
                .unwrap_or_else(|| panic!("timed out waiting for the response to {id}"));
            if message["id"] == *id {
                return message;
            }
        }
    }

    fn request_raw(&mut self, method: &str, params: Value) -> Value {
        let id = json!(self.next_id);
        self.next_id += 1;
        let mut message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": null});
        message["params"] = params;
        self.send(&message);
        self.recv_for(&id, Duration::from_secs(60))
    }

    /// A modern request: `_meta` carries the version and capabilities.
    fn request(&mut self, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({ VERSION_KEY: MODERN, CAPS_KEY: {}, "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"} });
        self.request_raw(method, params)
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let mut call = json!({"name": name, "arguments": null});
        call["arguments"] = arguments;
        let response = self.request("tools/call", call);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    fn no_message_within(&self, wait: Duration) {
        if let Some(message) = self.recv(wait) {
            panic!("unexpected message: {message}");
        }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        self.stdin.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn data(result: &Value) -> &Value {
    &result["structuredContent"]
}

fn is_error(result: &Value) -> bool {
    result["isError"] == true
}

fn error_code(result: &Value) -> String {
    let text = result["content"][0]["text"].as_str().unwrap();
    text.split(['[', ']']).nth(1).unwrap().to_owned()
}

#[cfg(unix)]
fn write_slow_tests(project: &Path) {
    std::fs::write(
        project.join("tests/slow.rs"),
        "#[test]\nfn slow_sleeper() {\n    std::fs::write(\"slow.pid\", std::process::id().to_string()).unwrap();\n    std::thread::sleep(std::time::Duration::from_secs(120));\n}\n",
    )
    .unwrap();
}

/// Compiles the project's tests once so a later deadline measures the command, not the compiler.
#[cfg(unix)]
fn warm_build(project: &Path) {
    let warm = Command::new("cargo")
        .args(["test", "--offline", "--no-run", "-q"])
        .current_dir(project)
        .env("CARGO_TARGET_DIR", shared_target())
        .output()
        .unwrap();
    assert!(
        warm.status.success(),
        "{}",
        String::from_utf8_lossy(&warm.stderr)
    );
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn modern_discover_and_tools_list_follow_the_current_revision() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-a", "modular");
    let mut mcp = Mcp::start(&p, &[], &[]);

    let discover = mcp.request("server/discover", json!({}));
    let result = &discover["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!([MODERN, "2025-11-25"]));
    assert!(result["capabilities"]["tools"].is_object());
    assert_eq!(result["_meta"][INFO_KEY]["name"], "steelwake");
    assert!(result["ttlMs"].as_i64().unwrap() >= 0);
    assert!(matches!(
        result["cacheScope"].as_str(),
        Some("public" | "private")
    ));

    let list = mcp.request("tools/list", json!({}));
    let result = &list["result"];
    assert_eq!(result["resultType"], "complete");
    assert!(result["ttlMs"].as_i64().unwrap() >= 0);
    let names: Vec<&str> = result["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names, READ_TOOLS,
        "sorted, read-only by default, no write or exec tools"
    );
    for tool in result["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert!(!tool["description"].as_str().unwrap().is_empty());
        assert!(tool["name"].as_str().unwrap().len() <= 128);
    }
    let again = mcp.request("tools/list", json!({}));
    assert_eq!(
        again["result"]["tools"], result["tools"],
        "deterministic order"
    );
    assert!(mcp.request("tools/list", json!({"cursor": "abc"}))["error"]["code"] == -32602);
}

#[test]
fn legacy_clients_get_the_initialize_handshake_and_untouched_results() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-b", "minimal");
    let mut mcp = Mcp::start(&p, &[], &[]);

    // Before `initialize`, a request without `_meta` is malformed.
    let early = mcp.request_raw("tools/list", json!({}));
    assert_eq!(early["error"]["code"], -32602);
    assert_eq!(
        mcp.request_raw("ping", json!({}))["error"]["code"],
        -32601,
        "ping does not exist in the current revision"
    );

    let init = mcp.request_raw("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "old", "version": "1"}}));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert_eq!(init["result"]["serverInfo"]["name"], "steelwake");
    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    mcp.no_message_within(Duration::from_millis(300));

    assert_eq!(mcp.request_raw("ping", json!({}))["result"], json!({}));
    let list = mcp.request_raw("tools/list", json!({}));
    assert!(
        list["result"].get("resultType").is_none(),
        "legacy results keep the old shape"
    );
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 8);
    let called = mcp.request_raw(
        "tools/call",
        json!({"name": "get_project_context", "arguments": {}}),
    );
    assert_eq!(called["result"]["isError"], false);
    assert_eq!(called["result"]["structuredContent"]["project"], "mcp-b");
    assert!(called["result"].get("resultType").is_none());
    assert_eq!(
        mcp.request_raw("initialize", json!({}))["error"]["code"],
        -32602,
        "protocolVersion is required"
    );
}

#[test]
fn version_and_metadata_errors_are_reported_per_request() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-c", "minimal");
    let mut mcp = Mcp::start(&p, &[], &[]);

    let wrong = mcp.request_raw(
        "tools/list",
        json!({"_meta": {VERSION_KEY: "1900-01-01", CAPS_KEY: {}}}),
    );
    assert_eq!(wrong["error"]["code"], -32022);
    assert_eq!(
        wrong["error"]["data"]["supported"],
        json!([MODERN, "2025-11-25"])
    );
    assert_eq!(wrong["error"]["data"]["requested"], "1900-01-01");
    let no_caps = mcp.request_raw("tools/list", json!({"_meta": {VERSION_KEY: MODERN}}));
    assert_eq!(no_caps["error"]["code"], -32602);
    let bad_type = mcp.request_raw(
        "tools/list",
        json!({"_meta": {VERSION_KEY: 20260728, CAPS_KEY: {}}}),
    );
    assert_eq!(bad_type["error"]["code"], -32602);
    assert_eq!(
        mcp.request_raw("server/discover", json!({}))["error"]["code"],
        -32602
    );
    assert_eq!(
        mcp.request("subscriptions/listen", json!({}))["error"]["code"],
        -32601
    );
    assert_eq!(
        mcp.request("resources/list", json!({}))["error"]["code"],
        -32601
    );
    // The server still answers after all of that.
    assert!(mcp.request("tools/list", json!({}))["result"]["tools"].is_array());
}

#[test]
fn malformed_input_gets_json_rpc_errors_and_never_breaks_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-d", "minimal");
    let mut mcp = Mcp::start(&p, &[], &[]);

    let expect = |mcp: &Mcp, code: i64| {
        let response = mcp.recv(Duration::from_secs(10)).unwrap();
        assert_eq!(response["error"]["code"], code, "{response}");
        assert!(response["id"].is_null(), "{response}");
    };
    mcp.send_raw("{this is not json");
    expect(&mcp, -32700);
    mcp.send_raw("[]");
    expect(&mcp, -32600);
    mcp.send_raw(r#"[{"jsonrpc":"2.0","id":1,"method":"tools/list"}]"#);
    expect(&mcp, -32600);
    mcp.send_raw(r#"{"id":1,"method":"tools/list"}"#);
    let no_version = mcp.recv(Duration::from_secs(10)).unwrap();
    assert_eq!(no_version["error"]["code"], -32600);
    assert_eq!(
        no_version["id"], 1,
        "a readable id is echoed so the client can match the error"
    );
    mcp.send_raw(r#"{"jsonrpc":"2.0","id":null,"method":"tools/list"}"#);
    expect(&mcp, -32600);
    mcp.send_raw("42");
    expect(&mcp, -32600);
    mcp.send_raw("   ");
    mcp.send_raw(r#"{"jsonrpc":"2.0","id":9,"method":"tools/list","params":[1]}"#);
    let response = mcp.recv(Duration::from_secs(10)).unwrap();
    assert_eq!(
        (response["id"].clone(), response["error"]["code"].clone()),
        (json!(9), json!(-32602))
    );
    // A JSON-RPC response written by the client is ignored, not answered.
    mcp.send_raw(r#"{"jsonrpc":"2.0","id":5,"result":{}}"#);
    mcp.no_message_within(Duration::from_millis(300));
    // A line over the 1 MiB limit is refused, and the stream recovers on the next line.
    mcp.send_raw(&format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"x","params":{{"pad":"{}"}}}}"#,
        "a".repeat(1_200_000)
    ));
    expect(&mcp, -32600);
    assert!(mcp.request("tools/list", json!({}))["result"]["tools"].is_array());

    assert_eq!(
        mcp.request("nope/nothing", json!({}))["error"]["code"],
        -32601
    );
    assert_eq!(
        mcp.request("tools/call", json!({}))["error"]["code"],
        -32602,
        "name is required"
    );
    assert_eq!(
        mcp.request("tools/call", json!({"name": 5}))["error"]["code"],
        -32602
    );
    let unknown = mcp.request("tools/call", json!({"name": "rm_rf"}));
    assert_eq!(unknown["error"]["code"], -32602);
    assert!(
        unknown["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Unknown tool")
    );
    assert_eq!(
        mcp.request(
            "tools/call",
            json!({"name": "list_routes", "arguments": [1]})
        )["error"]["code"],
        -32602
    );
    let long_name = "n".repeat(5000);
    let echoed = mcp.request("tools/call", json!({"name": long_name}));
    assert!(
        echoed["error"]["message"].as_str().unwrap().len() < 200,
        "a huge name is not echoed back"
    );
}

#[test]
fn tool_arguments_are_validated_against_the_input_schema() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-e", "minimal");
    let mut mcp = Mcp::start(&p, &[], &[]);
    let bad = [
        ("list_routes", json!({"limit": 0})),
        ("list_routes", json!({"limit": 201})),
        ("list_routes", json!({"limit": "ten"})),
        ("list_routes", json!({"cursor": "garbage"})),
        ("list_routes", json!({"method": "TRACE"})),
        ("list_routes", json!({"surprise": true})),
        ("inspect_module", json!({})),
        ("inspect_module", json!({"id": ""})),
        ("get_documentation", json!({"topic": "../../etc/passwd"})),
        ("get_documentation", json!({"code": "a b"})),
    ];
    for (tool, args) in bad {
        let result = mcp.tool(tool, args.clone());
        assert!(is_error(&result), "{tool} {args}");
        assert_eq!(error_code(&result), "SWKM-010", "{tool} {args}");
    }
    let both = mcp.tool("get_schema", json!({"name": "a", "route": "GET /"}));
    assert_eq!(error_code(&both), "SWKM-030");
}

fn check_project_context(mcp: &mut Mcp) {
    let context = mcp.tool("get_project_context", json!({}));
    assert!(!is_error(&context));
    let c = data(&context);
    assert_eq!(c["project"], "mcp-f");
    assert_eq!(c["freshness"], "fresh");
    assert_eq!(c["counts"]["routes"], 2);
    assert_eq!(c["permissions"], json!({"write": false, "exec": false}));
    assert_eq!(c["enabled_tools"].as_array().unwrap().len(), 8);
    assert_eq!(context["content"][0]["type"], "text");
    assert_eq!(
        serde_json::from_str::<Value>(context["content"][0]["text"].as_str().unwrap()).unwrap(),
        *c,
        "text and structured content agree"
    );
}

fn check_modules_and_routes(mcp: &mut Mcp) {
    let modules = mcp.tool("list_modules", json!({}));
    let ids: Vec<_> = data(&modules)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, ["root", "users"]);

    let page1 = mcp.tool("list_routes", json!({"limit": 1}));
    assert_eq!(data(&page1)["returned"], 1);
    let cursor = data(&page1)["next_cursor"].as_str().unwrap().to_owned();
    let page2 = mcp.tool("list_routes", json!({"limit": 1, "cursor": cursor}));
    assert_eq!(data(&page2)["items"][0]["id"], "GET /users");
    assert!(data(&page2)["next_cursor"].is_null());
    let filtered = mcp.tool("list_routes", json!({"module": "users", "method": "GET"}));
    assert_eq!(data(&filtered)["total"], 1);
    assert_eq!(
        data(&mcp.tool("list_routes", json!({"method": "DELETE"})))["total"],
        0
    );
    let bad_cursor = mcp.tool("list_routes", json!({"cursor": "o9999"}));
    assert_eq!(error_code(&bad_cursor), "SWKM-002");
}

fn check_inspect_module(mcp: &mut Mcp) {
    let inspected = mcp.tool("inspect_module", json!({"id": "users"}));
    let m = data(&inspected);
    assert_eq!(m["module"]["id"], "users");
    assert_eq!(m["routes"].as_array().unwrap().len(), 1);
    assert!(
        m["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "src/modules/users.rs" && f["exists"] == true),
        "{m}"
    );
    assert_eq!(
        error_code(&mcp.tool("inspect_module", json!({"id": "../etc"}))),
        "SWKM-020"
    );
}

fn check_schemas(mcp: &mut Mcp) {
    let schemas = mcp.tool("get_schema", json!({}));
    assert_eq!(data(&schemas)["total"], 0);
    assert_eq!(
        error_code(&mcp.tool("get_schema", json!({"name": "Nope"}))),
        "SWKM-031"
    );
    let route = mcp.tool("get_schema", json!({"route": "GET /users"}));
    assert_eq!(data(&route)["documented"], false);
    assert!(
        data(&route)["input_schema"].is_null(),
        "undocumented routes have unknown schemas, not empty ones"
    );
    assert_eq!(
        error_code(&mcp.tool("get_schema", json!({"route": "GET /nope"}))),
        "SWKM-032"
    );
}

fn check_dependencies(mcp: &mut Mcp) {
    let deps = mcp.tool("get_dependencies", json!({}));
    assert!(data(&deps)["items"].is_array());
    assert!(data(&deps)["plugins"].is_array());
    assert_eq!(
        error_code(&mcp.tool("get_dependencies", json!({"module": "ghost"}))),
        "SWKM-020"
    );
}

fn check_diagnostics(mcp: &mut Mcp) {
    let diagnostics = mcp.tool("get_diagnostics", json!({}));
    let items = data(&diagnostics)["items"].as_array().unwrap();
    assert!(
        items.iter().any(|i| i["code"] == "MAN-W003"
            && i["severity"] == "warning"
            && i["location"] == "GET /health"
            && i["suggested_fix"].is_string()),
        "{items:?}"
    );
    for item in items {
        for key in [
            "code",
            "severity",
            "message",
            "location",
            "evidence",
            "suggested_fix",
        ] {
            assert!(item.get(key).is_some(), "{key} in {item}");
        }
    }
    let warnings_only = mcp.tool("get_diagnostics", json!({"severity": "warning"}));
    assert!(
        data(&warnings_only)["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["severity"] == "warning")
    );
}

fn check_documentation(mcp: &mut Mcp) {
    let doc = mcp.tool("get_documentation", json!({"code": "SWK-E150"}));
    assert_eq!(data(&doc)["title"], "Unprocessable content");
    assert_eq!(data(&doc)["status"], 422);
    assert_eq!(
        error_code(&mcp.tool("get_documentation", json!({"code": "SWK-E999"}))),
        "SWKM-050"
    );
    assert!(
        data(&mcp.tool("get_documentation", json!({"topic": "manifest"})))["text"]
            .as_str()
            .unwrap()
            .contains("manifest")
    );
    assert!(data(&mcp.tool("get_documentation", json!({})))["topics"].is_array());
}

#[test]
fn read_tools_answer_from_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-f", "modular");
    let mut mcp = Mcp::start(&p, &[], &[]);

    check_project_context(&mut mcp);
    check_modules_and_routes(&mut mcp);
    check_inspect_module(&mut mcp);
    check_schemas(&mut mcp);
    check_dependencies(&mut mcp);
    check_diagnostics(&mut mcp);
    check_documentation(&mut mcp);

    // A source change makes the manifest stale, and the server says so without running anything.
    std::fs::write(
        p.join("src/lib.rs"),
        format!(
            "{}\n// edited\n",
            std::fs::read_to_string(p.join("src/lib.rs")).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(
        data(&mcp.tool("get_project_context", json!({})))["freshness"],
        "stale"
    );
    let stale = mcp.tool("get_diagnostics", json!({"severity": "warning"}));
    assert!(
        data(&stale)["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "MAN-S001")
    );
}

#[test]
fn a_missing_manifest_is_explained_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let root = workspace();
    run_ok(&[
        "new",
        "mcp-g",
        "--steelwake-path",
        root.to_str().unwrap(),
        "--dir",
        dir.path().to_str().unwrap(),
    ]);
    let p = dir.path().join("mcp-g");
    let mut mcp = Mcp::start(&p, &[], &[]);
    let context = mcp.tool("get_project_context", json!({}));
    assert!(!is_error(&context));
    assert_eq!(data(&context)["manifest"], "missing");
    assert!(
        data(&context)["hint"]
            .as_str()
            .unwrap()
            .contains("manifest generate")
    );
    assert_eq!(error_code(&mcp.tool("list_routes", json!({}))), "SWKC-211");
    let diagnostics = mcp.tool("get_diagnostics", json!({}));
    assert_eq!(data(&diagnostics)["items"][0]["code"], "MAN-E001");
    assert!(
        !p.join(".steelwake").exists(),
        "read-only tools wrote nothing and ran nothing"
    );
}

#[test]
fn mutation_and_execution_tools_are_denied_unless_enabled_separately() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-h", "modular");
    let denied = |mcp: &mut Mcp, tool: &str, args: Value, flag: &str| {
        let result = mcp.tool(tool, args);
        assert!(is_error(&result), "{tool}");
        assert_eq!(error_code(&result), "SWKM-040");
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(flag)
        );
    };
    let mut read_only = Mcp::start(&p, &[], &[]);
    denied(
        &mut read_only,
        "generate_module",
        json!({"name": "orders", "dry_run": false}),
        "--allow-write",
    );
    denied(&mut read_only, "run_tests", json!({}), "--allow-exec");
    denied(
        &mut read_only,
        "validate_project",
        json!({}),
        "--allow-exec",
    );
    assert!(
        !p.join("src/modules/orders.rs").exists(),
        "the denied write did not happen"
    );
    drop(read_only);

    let mut writer = Mcp::start(&p, &["--allow-write"], &[]);
    let names: Vec<String> = writer.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(names.contains(&"generate_module".to_owned()));
    assert!(
        !names.contains(&"run_tests".to_owned()) && !names.contains(&"validate_project".to_owned())
    );
    denied(&mut writer, "run_tests", json!({}), "--allow-exec");
    let tool = writer.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "generate_module")
        .unwrap()
        .clone();
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    drop(writer);

    let mut exec = Mcp::start(&p, &["--allow-exec"], &[]);
    let names: Vec<String> = exec.request("tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        names.contains(&"run_tests".to_owned()) && !names.contains(&"generate_module".to_owned())
    );
    denied(
        &mut exec,
        "generate_module",
        json!({"name": "orders"}),
        "--allow-write",
    );
}

#[test]
fn generate_module_is_a_dry_run_by_default_and_never_escapes_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-i", "modular");
    let mut mcp = Mcp::start(&p, &["--allow-write"], &[]);
    let registry = std::fs::read_to_string(p.join("src/modules/mod.rs")).unwrap();

    let dry = mcp.tool("generate_module", json!({"name": "orders"}));
    assert_eq!(data(&dry)["dry_run"], true);
    assert!(
        data(&dry)["module_source"]
            .as_str()
            .unwrap()
            .contains("Module::new(\"orders\")")
    );
    assert!(!p.join("src/modules/orders.rs").exists());
    assert_eq!(
        std::fs::read_to_string(p.join("src/modules/mod.rs")).unwrap(),
        registry
    );

    for bad in [
        "../evil",
        "..",
        "a/b",
        "Orders",
        "orders.rs",
        "",
        "con\0",
        &"a".repeat(80),
        "ünï",
    ] {
        let result = mcp.tool("generate_module", json!({"name": bad, "dry_run": false}));
        assert!(is_error(&result), "{bad:?}");
        assert_eq!(error_code(&result), "SWKM-010", "{bad:?}");
    }
    assert!(!dir.path().join("evil.rs").exists() && !p.join("src/evil.rs").exists());

    let real = mcp.tool(
        "generate_module",
        json!({"name": "orders", "dry_run": false}),
    );
    assert!(!is_error(&real), "{real}");
    assert!(p.join("src/modules/orders.rs").is_file());
    assert!(
        std::fs::read_to_string(p.join("src/modules/mod.rs"))
            .unwrap()
            .contains("pub mod orders;")
    );
    let again = mcp.tool(
        "generate_module",
        json!({"name": "orders", "dry_run": false}),
    );
    assert!(is_error(&again), "an existing module is never overwritten");
}

#[cfg(unix)]
#[test]
fn symlinks_are_not_followed_when_writing_or_reporting_files() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.rs"), "// secret").unwrap();
    let p = project(dir.path(), "mcp-j", "modular");

    // inspect_module: a manifest path that resolves outside the project through a symlink is reported, not opened.
    symlink(outside.path(), p.join("src/linked")).unwrap();
    let manifest_path = p.join(".steelwake/manifest.json");
    let text = std::fs::read_to_string(&manifest_path).unwrap();
    let edited = text
        .replacen(
            "\"source\": \"src/modules/users.rs:",
            "\"source\": \"src/linked/secret.rs:",
            1,
        )
        .replacen(
            "\"source\": \"src/lib.rs:",
            "\"source\": \"../../etc/hosts:",
            1,
        );
    assert_ne!(text, edited);
    std::fs::write(&manifest_path, edited).unwrap();
    let mut mcp = Mcp::start(&p, &["--allow-write"], &[]);
    let inspected = mcp.tool("inspect_module", json!({"id": "users"}));
    let files = data(&inspected)["files"].as_array().unwrap().clone();
    let linked = files
        .iter()
        .find(|f| f["path"] == "src/linked/secret.rs")
        .unwrap_or_else(|| panic!("{files:?}"));
    assert_eq!(linked["exists"], false);
    assert!(linked["problem"].as_str().unwrap().contains("outside"));
    let root_inspected = mcp.tool("inspect_module", json!({"id": "root"}));
    let root_files = data(&root_inspected)["files"].as_array().unwrap().clone();
    assert!(
        root_files
            .iter()
            .all(|f| f["exists"] == false || !f["path"].as_str().unwrap().contains("..")),
        "{root_files:?}"
    );
    assert!(!String::from_utf8_lossy(&std::fs::read(&manifest_path).unwrap()).is_empty());

    // generate_module: a symlinked modules directory is refused and nothing lands outside.
    std::fs::remove_dir_all(p.join("src/modules")).unwrap();
    std::fs::write(outside.path().join("mod.rs"), "// steelwake:modules:begin\n// steelwake:modules:end\n    // steelwake:register:begin\n    // steelwake:register:end\n").unwrap();
    symlink(outside.path(), p.join("src/modules")).unwrap();
    let before: Vec<_> = std::fs::read_dir(outside.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let result = mcp.tool(
        "generate_module",
        json!({"name": "orders", "dry_run": false}),
    );
    assert!(is_error(&result), "{result}");
    let after: Vec<_> = std::fs::read_dir(outside.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        before.len(),
        after.len(),
        "nothing was written through the symlink"
    );
    assert_eq!(
        std::fs::read_to_string(outside.path().join("secret.rs")).unwrap(),
        "// secret"
    );
}

#[test]
fn results_are_capped_and_oversized_ones_are_refused_with_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-k", "minimal");
    // A manifest with thousands of routes and one enormous schema.
    let path = p.join(".steelwake/manifest.json");
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let template = manifest["routes"][0].clone();
    let routes: Vec<Value> = (0..3000)
        .map(|i| {
            let mut r = template.clone();
            r["id"] = json!(format!("GET /bulk/{i}"));
            r["path"] = json!(format!("/bulk/{i}"));
            r["handler"] = json!("h".repeat(300));
            r
        })
        .collect();
    manifest["routes"] = Value::Array(routes);
    manifest["schemas"] =
        json!({"Big": {"description": "x".repeat(200_000)}, "Small": {"type": "string"}});
    std::fs::write(&path, serde_json::to_string(&manifest).unwrap()).unwrap();

    let mut mcp = Mcp::start(&p, &[], &[]);
    let page = mcp.tool("list_routes", json!({"limit": 200}));
    assert!(!is_error(&page), "{page}");
    let text = page["content"][0]["text"].as_str().unwrap();
    assert!(text.len() <= 64 * 1024, "{} bytes", text.len());
    let d = data(&page);
    assert_eq!(
        d["truncated"], true,
        "the page stopped early on bytes, not on the limit"
    );
    assert!(d["returned"].as_u64().unwrap() < 200);
    assert!(d["next_cursor"].is_string());
    // Walking by cursor eventually reaches every route.
    let mut seen = d["returned"].as_u64().unwrap();
    let mut cursor = d["next_cursor"].as_str().map(str::to_owned);
    while let Some(c) = cursor {
        let next = mcp.tool("list_routes", json!({"limit": 200, "cursor": c}));
        seen += data(&next)["returned"].as_u64().unwrap();
        cursor = data(&next)["next_cursor"].as_str().map(str::to_owned);
    }
    assert_eq!(seen, 3000);

    let big = mcp.tool("get_schema", json!({"name": "Big"}));
    assert!(is_error(&big));
    assert_eq!(error_code(&big), "SWKM-006");
    assert!(
        big["content"][0]["text"].as_str().unwrap().len() < 1000,
        "the refusal itself is small"
    );
    assert!(!is_error(&mcp.tool("get_schema", json!({"name": "Small"}))));
}

#[test]
fn run_tests_and_validate_project_run_offline_with_a_scrubbed_environment() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-l", "minimal");
    std::fs::write(
        p.join("tests/env.rs"),
        "#[test]\nfn env_is_scrubbed() {\n    assert!(std::env::var(\"MCP_CANARY_TOKEN\").is_err(), \"a secret reached the child\");\n    assert!(std::env::var(\"CANARY_API_KEY\").is_err());\n    assert_eq!(std::env::var(\"CARGO_NET_OFFLINE\").as_deref(), Ok(\"true\"));\n}\n\n#[test]\nfn leaks_path() {\n    panic!(\"failing at {}\", env!(\"CARGO_MANIFEST_DIR\"));\n}\n",
    )
    .unwrap();
    let mut mcp = Mcp::start(
        &p,
        &["--allow-exec"],
        &[
            ("MCP_CANARY_TOKEN", "CANARY-9c2e41-secret"),
            ("CANARY_API_KEY", "CANARY-key-77aa11"),
        ],
    );

    let valid = mcp.tool("validate_project", json!({}));
    assert!(!is_error(&valid), "{valid}");
    assert_eq!(data(&valid)["valid"], true, "{valid}");
    assert_eq!(data(&valid)["exit_code"], 0);

    let scrubbed = mcp.tool("run_tests", json!({"filter": "env_is_scrubbed"}));
    assert_eq!(data(&scrubbed)["passed"], true, "{scrubbed}");

    let failing = mcp.tool("run_tests", json!({"filter": "leaks_path"}));
    assert!(
        !is_error(&failing),
        "a failing test is a result, not a protocol error"
    );
    assert_eq!(data(&failing)["passed"], false);
    let text = failing["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("<project>"), "{text}");
    assert!(
        !text.contains(p.to_str().unwrap()) && !text.contains(dir.path().to_str().unwrap()),
        "the project path leaked: {text}"
    );
    assert!(!text.contains("CANARY"), "{text}");

    // Filters are never interpreted as flags or shell syntax.
    for bad in ["--nocapture", "-x", "a;b", "a b", "$(id)", "a|b"] {
        let result = mcp.tool("run_tests", json!({"filter": bad}));
        assert!(is_error(&result), "{bad}");
        assert_eq!(error_code(&result), "SWKM-010", "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn cancellation_stops_the_child_process_and_sends_no_response() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-m", "minimal");
    write_slow_tests(&p);
    let mut mcp = Mcp::start(&p, &["--allow-exec"], &[]);

    let id = json!("slow-1");
    mcp.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {"name": "run_tests", "arguments": {"filter": "slow_sleeper"}, "_meta": {VERSION_KEY: MODERN, CAPS_KEY: {}}}}));
    let pid_file = p.join("slow.pid");
    wait_until("the slow test to start", Duration::from_secs(300), || {
        pid_file.is_file() && !std::fs::read_to_string(&pid_file).unwrap().is_empty()
    });
    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid_alive(pid));

    // While it runs: the same id is refused, and a second exec command is rate limited.
    mcp.send(&json!({"jsonrpc": "2.0", "id": id, "method": "tools/list", "params": {"_meta": {VERSION_KEY: MODERN, CAPS_KEY: {}}}}));
    let duplicate = mcp.recv(Duration::from_secs(10)).unwrap();
    assert_eq!(duplicate["error"]["code"], -32600);
    assert_eq!(duplicate["id"], id);
    let busy = mcp.tool("validate_project", json!({}));
    assert_eq!(error_code(&busy), "SWKM-060");
    // Read-only tools keep answering meanwhile.
    assert!(!is_error(&mcp.tool("get_project_context", json!({}))));

    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": id, "reason": "test"}}));
    wait_until(
        "the test process to be killed",
        Duration::from_secs(20),
        || !pid_alive(pid),
    );
    mcp.no_message_within(Duration::from_millis(500)); // no response for a cancelled request
    // Unknown and already-finished ids are ignored.
    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": "ghost"}}));
    mcp.send(&json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {}}));
    // The exec lock was released: the next command runs.
    let next = mcp.tool("run_tests", json!({"filter": "no_such_test_name"}));
    assert_eq!(data(&next)["passed"], true, "{next}");
}

#[cfg(unix)]
#[test]
fn a_command_past_its_deadline_is_killed_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-n", "minimal");
    write_slow_tests(&p);
    // Warm the build so the deadline measures the sleeping test, not compilation.
    let warm = Command::new("cargo")
        .args(["test", "--offline", "--no-run", "-q"])
        .current_dir(&p)
        .env("CARGO_TARGET_DIR", shared_target())
        .output()
        .unwrap();
    assert!(
        warm.status.success(),
        "{}",
        String::from_utf8_lossy(&warm.stderr)
    );
    let mut mcp = Mcp::start(&p, &["--allow-exec", "--exec-timeout-secs", "20"], &[]);
    let started = Instant::now();
    let result = mcp.tool("run_tests", json!({"filter": "slow_sleeper"}));
    assert!(
        started.elapsed() < Duration::from_secs(90),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(data(&result)["timed_out"], true, "{result}");
    assert_eq!(data(&result)["passed"], false);
    let pid: u32 = std::fs::read_to_string(p.join("slow.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until(
        "the timed-out test process to be gone",
        Duration::from_secs(20),
        || !pid_alive(pid),
    );
}

#[test]
fn closing_stdin_shuts_the_server_down_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-o", "minimal");
    let mut mcp = Mcp::start(&p, &[], &[]);
    assert!(mcp.request("tools/list", json!({}))["result"]["tools"].is_array());
    mcp.stdin.take(); // EOF is the shutdown signal
    let start = Instant::now();
    let status = loop {
        if let Some(status) = mcp.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the server did not exit on EOF"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
}

#[test]
fn a_bad_project_path_fails_on_stderr_and_keeps_stdout_empty() {
    let dir = tempfile::tempdir().unwrap();
    let out = steelwake_command()
        .args([
            "--project",
            dir.path().join("missing").to_str().unwrap(),
            "--format",
            "json",
            "mcp",
            "serve",
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(
        out.stdout.is_empty(),
        "stdout is reserved for protocol messages: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("SWKC-001"));
}

#[cfg(unix)]
#[test]
fn a_descendant_holding_the_pipes_cannot_outlive_the_command_or_keep_the_lock() {
    // Regression: after cargo exited, draining its pipes was unbounded, so a background process that inherited
    // them hung run_tests forever and the exec permit (SWKM-060) was never released.
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-p", "minimal");
    std::fs::write(
        p.join("tests/leak.rs"),
        "#[test]\nfn leaker() {\n    let child = std::process::Command::new(\"sleep\").arg(\"120\").spawn().unwrap();\n    std::fs::write(\"leak.pid\", child.id().to_string()).unwrap();\n}\n",
    )
    .unwrap();
    warm_build(&p);
    let mut mcp = Mcp::start(&p, &["--allow-exec", "--exec-timeout-secs", "60"], &[]);
    let started = Instant::now();
    let result = mcp.tool("run_tests", json!({"filter": "leaker"}));
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    assert!(!is_error(&result), "{result}");
    let pid: u32 = std::fs::read_to_string(p.join("leak.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    wait_until(
        "the leaked background process to be killed",
        Duration::from_secs(10),
        || !pid_alive(pid),
    );
    let next = mcp.tool("run_tests", json!({"filter": "no_such_test_name"}));
    assert!(!is_error(&next), "the exec permit was released: {next}");
    assert_eq!(data(&next)["passed"], true, "{next}");
}

#[cfg(unix)]
#[test]
fn termination_signals_stop_in_flight_commands_like_stdin_eof() {
    let dir = tempfile::tempdir().unwrap();
    let p = project(dir.path(), "mcp-q", "minimal");
    write_slow_tests(&p);
    warm_build(&p);
    for signal in ["TERM", "HUP"] {
        let _ = std::fs::remove_file(p.join("slow.pid"));
        let mut mcp = Mcp::start(&p, &["--allow-exec"], &[]);
        mcp.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "run_tests", "arguments": {"filter": "slow_sleeper"}, "_meta": {VERSION_KEY: MODERN, CAPS_KEY: {}}}}));
        let pid_file = p.join("slow.pid");
        wait_until("the slow test to start", Duration::from_secs(120), || {
            std::fs::read_to_string(&pid_file).is_ok_and(|t| !t.is_empty())
        });
        let pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(pid_alive(pid));
        let sent = Command::new("kill")
            .args([&format!("-{signal}"), &mcp.child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        wait_until("the server to exit", Duration::from_secs(20), || {
            matches!(mcp.child.try_wait(), Ok(Some(_)))
        });
        wait_until(
            "the test process to be killed",
            Duration::from_secs(20),
            || !pid_alive(pid),
        );
    }
}

#[test]
fn allow_exec_warns_on_stderr_that_it_is_not_a_sandbox() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"warn-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let serve = |flags: &[&str]| {
        let out = steelwake_command()
            .args(["--project", dir.path().to_str().unwrap(), "mcp", "serve"])
            .args(flags)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.stdout.is_empty(),
            "stdout is for protocol messages only"
        );
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let exec = serve(&["--allow-exec"]);
    assert!(exec.contains("WARNING"), "{exec}");
    assert!(exec.contains("full privileges"), "{exec}");
    assert!(exec.contains("not a sandbox"), "{exec}");
    assert!(!serve(&[]).contains("WARNING"));
    assert!(!serve(&["--allow-write"]).contains("WARNING"));
}
