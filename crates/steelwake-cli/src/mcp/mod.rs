//! `steelwake mcp serve`: a Model Context Protocol server over stdio.
//!
//! A minimal, conformant adapter instead of an SDK (ADR 0012): newline-delimited JSON-RPC on
//! stdin/stdout, protocol messages only on stdout, logs on stderr. It speaks the current revision
//! (`2026-07-28`: stateless, version and capabilities in every request's `_meta`, `server/discover`)
//! and, for clients that open with `initialize`, the previous one (`2025-11-25`). Requests run
//! concurrently and can be cancelled with `notifications/cancelled`; stdin EOF is the shutdown signal.

mod docs;
mod proto;
mod sandbox;
mod tools;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::AbortHandle;

use self::proto::{Era, Incoming, RpcError};
use self::sandbox::Redactor;
use self::tools::{Ctx, ToolDef};

/// Longest accepted input line.
const MAX_LINE_BYTES: usize = 1024 * 1024;
/// Requests that may be in flight at once; more are refused (tool calls are rate limited by this and by the exec lock).
const MAX_IN_FLIGHT: usize = 32;

pub(crate) struct Options {
    pub(crate) root: PathBuf,
    pub(crate) project_name: String,
    pub(crate) allow_write: bool,
    pub(crate) allow_exec: bool,
    pub(crate) exec_timeout: Duration,
}

struct State {
    ctx: Arc<Ctx>,
    registry: Vec<(ToolDef, jsonschema::Validator)>,
    legacy_ready: AtomicBool,
    in_flight: Mutex<HashMap<String, AbortHandle>>,
}

enum Line {
    Eof,
    TooLong,
    Bytes(Vec<u8>),
}

/// Reads one `\n`-terminated line without ever buffering more than [`MAX_LINE_BYTES`].
async fn read_line<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Line {
    let mut buf = Vec::new();
    let read = (&mut *reader)
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_until(b'\n', &mut buf)
        .await;
    match read {
        Ok(0) | Err(_) => Line::Eof,
        Ok(_) if buf.last() == Some(&b'\n') => {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            Line::Bytes(buf)
        }
        Ok(_) if buf.len() > MAX_LINE_BYTES => {
            // Discard the rest of the oversized line without storing it.
            let mut sink = Vec::new();
            loop {
                sink.clear();
                match (&mut *reader)
                    .take(64 * 1024)
                    .read_until(b'\n', &mut sink)
                    .await
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) if sink.last() == Some(&b'\n') => break,
                    Ok(_) => {}
                }
            }
            Line::TooLong
        }
        Ok(_) => Line::Bytes(buf), // final line without a newline
    }
}

fn log(message: &str) {
    eprintln!("steelwake-mcp: {message}");
}

pub(crate) async fn serve(options: Options) -> ExitCode {
    let ctx = Arc::new(Ctx {
        redactor: Redactor::from_env(&options.root),
        root: options.root,
        project_name: options.project_name,
        allow_write: options.allow_write,
        allow_exec: options.allow_exec,
        exec_timeout: options.exec_timeout,
        exec_lock: Semaphore::new(1),
    });
    let mut registry = Vec::new();
    for def in tools::registry() {
        match jsonschema::validator_for(&def.schema) {
            Ok(validator) => registry.push((def, validator)),
            Err(_) => {
                log("internal error: a tool schema does not compile");
                return ExitCode::from(1);
            }
        }
    }
    let state = Arc::new(State {
        ctx,
        registry,
        legacy_ready: AtomicBool::new(false),
        in_flight: Mutex::new(HashMap::new()),
    });

    let (tx, mut rx) = mpsc::channel::<String>(64);
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            if stdout.write_all(line.as_bytes()).await.is_err()
                || stdout.write_all(b"\n").await.is_err()
                || stdout.flush().await.is_err()
            {
                break;
            }
        }
    });

    log(&format!(
        "serving {} (write={}, exec={}); protocol {} and {}",
        state.ctx.project_name,
        state.ctx.allow_write,
        state.ctx.allow_exec,
        proto::MODERN,
        proto::LEGACY
    ));
    let mut reader = BufReader::new(tokio::io::stdin());
    loop {
        match read_line(&mut reader).await {
            Line::Eof => break,
            Line::TooLong => {
                let error = RpcError::new(
                    proto::INVALID_REQUEST,
                    format!("message exceeds {MAX_LINE_BYTES} bytes"),
                );
                send(&tx, &proto::error_response(&Value::Null, &error)).await;
            }
            Line::Bytes(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => {}
            Line::Bytes(bytes) => handle(&state, &tx, &bytes).await,
        }
    }

    // stdin closed: stop everything in flight (dropping the tasks kills any child process groups).
    let handles: Vec<AbortHandle> = state
        .in_flight
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drain()
        .map(|(_, h)| h)
        .collect();
    for handle in handles {
        handle.abort();
    }
    drop(tx);
    let _ = tokio::time::timeout(Duration::from_secs(2), writer).await;
    ExitCode::SUCCESS
}

async fn send(tx: &mpsc::Sender<String>, message: &Value) {
    let _ = tx.send(message.to_string()).await;
}

async fn handle(state: &Arc<State>, tx: &mpsc::Sender<String>, bytes: &[u8]) {
    match proto::parse(bytes) {
        Incoming::Invalid { id, error } => send(tx, &proto::error_response(&id, &error)).await,
        Incoming::ClientResponse => {
            log("ignored a JSON-RPC response from the client (not allowed on stdio)");
        }
        Incoming::Notification { method, params } => {
            if method == "notifications/cancelled" {
                cancel(state, &params);
            }
        }
        Incoming::Request { id, method, params } => {
            let key = id.to_string();
            let refusal = {
                let in_flight = state
                    .in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if in_flight.contains_key(&key) {
                    Some(RpcError::new(
                        proto::INVALID_REQUEST,
                        "a request with this id is already in flight",
                    ))
                } else if in_flight.len() >= MAX_IN_FLIGHT {
                    Some(RpcError::new(
                        proto::INTERNAL_ERROR,
                        "too many requests in flight; retry later",
                    ))
                } else {
                    None
                }
            };
            if let Some(error) = refusal {
                send(tx, &proto::error_response(&id, &error)).await;
                return;
            }
            let task_state = Arc::clone(state);
            let task_tx = tx.clone();
            let task_key = key.clone();
            let join = tokio::spawn(async move {
                let result = dispatch(&task_state, &method, params).await;
                task_state
                    .in_flight
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&task_key);
                let message = match result {
                    Ok(value) => proto::response(&id, value),
                    Err(error) => proto::error_response(&id, &error),
                };
                send(&task_tx, &message).await;
            });
            state
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, join.abort_handle());
        }
    }
}

/// `notifications/cancelled`: stop the named request and send nothing for it. Unknown ids are ignored.
fn cancel(state: &State, params: &Value) {
    let Some(request_id) = params.get("requestId") else {
        return;
    };
    let handle = state
        .in_flight
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&request_id.to_string());
    if let Some(handle) = handle {
        log(&format!("cancelled request {request_id}"));
        handle.abort();
    }
}

async fn dispatch(state: &Arc<State>, method: &str, params: Value) -> Result<Value, RpcError> {
    let legacy_ready = state.legacy_ready.load(Ordering::SeqCst);
    match method {
        "initialize" => initialize(state, &params),
        "ping" if legacy_ready => Ok(json!({})),
        "server/discover" => {
            let era = proto::era_for(&params, false)?;
            let mut result = Map::new();
            result.insert("supportedVersions".into(), json!(proto::SUPPORTED));
            result.insert("capabilities".into(), json!({"tools": {}}));
            result.insert("instructions".into(), json!(INSTRUCTIONS));
            Ok(proto::complete(era, result, true))
        }
        "tools/list" => {
            let era = proto::era_for(&params, legacy_ready)?;
            if params.get("cursor").is_some_and(|c| !c.is_null()) {
                return Err(RpcError::new(
                    proto::INVALID_PARAMS,
                    "invalid cursor: this server returns every tool in one page",
                ));
            }
            let tools: Vec<Value> = state
                .registry
                .iter()
                .filter(|(def, _)| def.enabled(&state.ctx))
                .map(|(def, _)| def.listing())
                .collect();
            let mut result = Map::new();
            result.insert("tools".into(), Value::Array(tools));
            Ok(proto::complete(era, result, true))
        }
        "tools/call" => {
            let era = proto::era_for(&params, legacy_ready)?;
            call_tool(state, era, &params).await
        }
        _ => Err(RpcError::new(
            proto::METHOD_NOT_FOUND,
            format!(
                "method not found: {}",
                method.chars().take(64).collect::<String>()
            ),
        )),
    }
}

const INSTRUCTIONS: &str = "Steelwake project tools. Start with get_project_context, then list_modules / list_routes / inspect_module. Read-only tools read .steelwake/manifest.json and never run project code; results are capped at 64 KiB, so page with limit and cursor.";

fn initialize(state: &State, params: &Value) -> Result<Value, RpcError> {
    if !params.get("protocolVersion").is_some_and(Value::is_string) {
        return Err(RpcError::new(
            proto::INVALID_PARAMS,
            "`protocolVersion` is required and must be a string",
        ));
    }
    state.legacy_ready.store(true, Ordering::SeqCst);
    Ok(json!({
        "protocolVersion": proto::LEGACY,
        "capabilities": {"tools": {}},
        "serverInfo": proto::server_info(),
        "instructions": INSTRUCTIONS,
    }))
}

async fn call_tool(state: &Arc<State>, era: Era, params: &Value) -> Result<Value, RpcError> {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcError::new(
            proto::INVALID_PARAMS,
            "`name` is required and must be a string",
        ));
    };
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(v @ Value::Object(_)) => v.clone(),
        Some(_) => {
            return Err(RpcError::new(
                proto::INVALID_PARAMS,
                "`arguments` must be an object",
            ));
        }
    };
    let Some((def, validator)) = state.registry.iter().find(|(d, _)| d.name == name) else {
        return Err(RpcError::new(
            proto::INVALID_PARAMS,
            format!(
                "Unknown tool: {}",
                name.chars().take(64).collect::<String>()
            ),
        ));
    };
    let outcome = if !def.enabled(&state.ctx) {
        let flag = if def.gate == tools::Gate::Write {
            "--allow-write"
        } else {
            "--allow-exec"
        };
        tools::Outcome::err(
            "SWKM-040",
            format!(
                "permission denied: `{}` is disabled; the server was not started with {flag}",
                def.name
            ),
        )
    } else {
        let problems: Vec<String> = validator
            .iter_errors(&arguments)
            .take(5)
            .map(|e| {
                let text = e.to_string();
                let path = e.instance_path().to_string();
                format!(
                    "{}: {}",
                    if path.is_empty() { "arguments" } else { &path },
                    text.chars().take(160).collect::<String>()
                )
            })
            .collect();
        if problems.is_empty() {
            tools::call(&state.ctx, def.name, arguments).await
        } else {
            tools::Outcome::err(
                "SWKM-010",
                format!("invalid arguments: {}", problems.join("; ")),
            )
        }
    };
    Ok(tool_result(state, era, outcome))
}

fn tool_result(state: &State, era: Era, outcome: tools::Outcome) -> Value {
    let redactor = &state.ctx.redactor;
    let mut outcome = outcome;
    let mut text = redactor.apply(&outcome.text());
    if text.len() > tools::MAX_OUTPUT_BYTES {
        outcome = tools::Outcome::err(
            "SWKM-006",
            format!(
                "the result is {} bytes, over the {} byte limit; narrow the request or page with `limit` and `cursor`",
                text.len(),
                tools::MAX_OUTPUT_BYTES
            ),
        );
        text = outcome.text();
    }
    let mut result = Map::new();
    result.insert("content".into(), json!([{"type": "text", "text": text}]));
    if !outcome.is_error {
        // Redaction applies to the structured copy too: re-parse the redacted text.
        let structured = serde_json::from_str::<Value>(&text).unwrap_or(outcome.value);
        result.insert("structuredContent".into(), structured);
    }
    result.insert("isError".into(), json!(outcome.is_error));
    proto::complete(era, result, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_line_frames_and_bounds_input() {
        let mut ok: &[u8] = b"one\r\ntwo\n\nlast";
        let mut reader = BufReader::new(&mut ok);
        let mut lines = Vec::new();
        while let Line::Bytes(b) = read_line(&mut reader).await {
            lines.push(String::from_utf8(b).unwrap());
        }
        assert_eq!(lines, ["one", "two", "", "last"]);

        let mut big = vec![b'x'; MAX_LINE_BYTES + 10];
        big.extend_from_slice(b"\nnext\n");
        let mut slice: &[u8] = &big;
        let mut reader = BufReader::new(&mut slice);
        assert!(matches!(read_line(&mut reader).await, Line::TooLong));
        assert!(matches!(read_line(&mut reader).await, Line::Bytes(b) if b == b"next"));
        assert!(matches!(read_line(&mut reader).await, Line::Eof));
    }
}
