//! JSON-RPC 2.0 framing and the MCP version rules this server implements.
//!
//! Verified against the MCP specification revision `2026-07-28` (current) and `2025-11-25`
//! (legacy, `initialize` handshake): see ADR 0012 for the pages read.

use serde_json::{Map, Value, json};

/// The current protocol revision: no handshake, every request carries `_meta` version and capabilities.
pub(crate) const MODERN: &str = "2026-07-28";
/// The previous revision, served to clients that open with `initialize`.
pub(crate) const LEGACY: &str = "2025-11-25";
pub(crate) const SUPPORTED: [&str; 2] = [MODERN, LEGACY];

pub(crate) const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub(crate) const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub(crate) const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

pub(crate) const PARSE_ERROR: i64 = -32700;
pub(crate) const INVALID_REQUEST: i64 = -32600;
pub(crate) const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_PARAMS: i64 = -32602;
pub(crate) const INTERNAL_ERROR: i64 = -32603;
/// `UnsupportedProtocolVersionError` (reserved MCP range).
pub(crate) const UNSUPPORTED_VERSION: i64 = -32022;

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
    pub(crate) data: Option<Value>,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        let mut error = json!({"code": self.code, "message": self.message});
        if let Some(data) = &self.data {
            error["data"] = data.clone();
        }
        error
    }
}

/// One line of input, classified.
#[derive(Debug, PartialEq)]
pub(crate) enum Incoming {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// A JSON-RPC response written by the client: not allowed on stdio, ignored.
    ClientResponse,
    Invalid {
        id: Value,
        error: RpcError,
    },
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

/// Parses and classifies one message. Batches, null ids and malformed envelopes are rejected.
pub(crate) fn parse(line: &[u8]) -> Incoming {
    let value: Value = match serde_json::from_slice(line) {
        Ok(v) => v,
        Err(_) => {
            return Incoming::Invalid {
                id: Value::Null,
                error: RpcError::new(PARSE_ERROR, "parse error: the message is not valid JSON"),
            };
        }
    };
    let Value::Object(mut object) = value else {
        return Incoming::Invalid {
            id: Value::Null,
            error: RpcError::new(
                INVALID_REQUEST,
                "invalid request: a message must be one JSON object (batches are not supported)",
            ),
        };
    };
    let id = object.remove("id");
    let invalid = |id: Option<Value>, message: &str| Incoming::Invalid {
        id: id.filter(valid_id).unwrap_or(Value::Null),
        error: RpcError::new(INVALID_REQUEST, message),
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return invalid(id, "invalid request: `jsonrpc` must be \"2.0\"");
    }
    if object.contains_key("result") || object.contains_key("error") {
        return Incoming::ClientResponse;
    }
    let Some(method) = object.remove("method").and_then(|m| match m {
        Value::String(s) => Some(s),
        _ => None,
    }) else {
        return invalid(id, "invalid request: `method` must be a string");
    };
    let params = match object.remove("params") {
        None => Value::Object(Map::new()),
        Some(p @ Value::Object(_)) => p,
        Some(_) => {
            return Incoming::Invalid {
                id: id.filter(valid_id).unwrap_or(Value::Null),
                error: RpcError::new(INVALID_PARAMS, "`params` must be an object"),
            };
        }
    };
    match id {
        None => Incoming::Notification { method, params },
        Some(id) if valid_id(&id) => Incoming::Request { id, method, params },
        Some(_) => invalid(None, "invalid request: `id` must be a string or an integer"),
    }
}

/// Which protocol era a request is speaking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Era {
    Modern,
    Legacy,
}

/// Decides the era of a non-`initialize` request from its `_meta`, or says why it is malformed.
///
/// A request with a protocol version must be modern and must also carry `clientCapabilities`;
/// without one it is only acceptable after a legacy `initialize`.
pub(crate) fn era_for(params: &Value, legacy_ready: bool) -> Result<Era, RpcError> {
    let meta = params.get("_meta");
    let version = meta.and_then(|m| m.get(META_VERSION));
    match version {
        Some(Value::String(v)) if v == MODERN => {
            let caps = meta.and_then(|m| m.get(META_CAPABILITIES));
            if caps.is_some_and(Value::is_object) {
                Ok(Era::Modern)
            } else {
                Err(RpcError::new(
                    INVALID_PARAMS,
                    format!("`_meta.{META_CAPABILITIES}` is required and must be an object"),
                ))
            }
        }
        Some(Value::String(v)) => {
            let mut error = RpcError::new(UNSUPPORTED_VERSION, "Unsupported protocol version");
            error.data = Some(json!({
                "supported": SUPPORTED,
                "requested": v.chars().take(32).collect::<String>(),
            }));
            Err(error)
        }
        Some(_) => Err(RpcError::new(
            INVALID_PARAMS,
            format!("`_meta.{META_VERSION}` must be a string"),
        )),
        None if legacy_ready => Ok(Era::Legacy),
        None => Err(RpcError::new(
            INVALID_PARAMS,
            format!(
                "`_meta.{META_VERSION}` is required on every request (or send `initialize` first for the {LEGACY} handshake)"
            ),
        )),
    }
}

pub(crate) fn server_info() -> Value {
    json!({"name": "steelwake", "version": steelwake::manifest::FRAMEWORK_VERSION})
}

/// Wraps a successful result for the era: modern results carry `resultType`, server identity and,
/// for cacheable operations, `ttlMs`/`cacheScope`; legacy results are left exactly as the old schema had them.
pub(crate) fn complete(era: Era, mut result: Map<String, Value>, cacheable: bool) -> Value {
    if era == Era::Modern {
        result.insert("resultType".into(), json!("complete"));
        result.insert("_meta".into(), json!({ META_SERVER_INFO: server_info() }));
        if cacheable {
            // The list cannot change while the process runs; private is the conservative scope.
            result.insert("ttlMs".into(), json!(3_600_000));
            result.insert("cacheScope".into(), json!("private"));
        }
    }
    Value::Object(result)
}

pub(crate) fn response(id: &Value, result: Value) -> Value {
    let mut message = json!({"jsonrpc": "2.0", "id": id, "result": null});
    message["result"] = result;
    message
}

pub(crate) fn error_response(id: &Value, error: &RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": error.to_value()})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(text: &str) -> Incoming {
        parse(text.as_bytes())
    }

    #[test]
    fn classifies_well_formed_messages() {
        assert!(matches!(
            request(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
            Incoming::Request { .. }
        ));
        assert!(matches!(
            request(r#"{"jsonrpc":"2.0","id":"a","method":"x","params":{}}"#),
            Incoming::Request { .. }
        ));
        assert!(matches!(
            request(
                r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":1}}"#
            ),
            Incoming::Notification { .. }
        ));
        assert_eq!(
            request(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
            Incoming::ClientResponse
        );
    }

    #[test]
    fn rejects_malformed_messages_with_the_right_codes() {
        let code = |text: &str| match request(text) {
            Incoming::Invalid { error, .. } => error.code,
            other => panic!("expected invalid, got {other:?}"),
        };
        assert_eq!(code("{not json"), PARSE_ERROR);
        assert_eq!(code(""), PARSE_ERROR);
        assert_eq!(code("[]"), INVALID_REQUEST, "batches");
        assert_eq!(
            code(r#"[{"jsonrpc":"2.0","id":1,"method":"a"}]"#),
            INVALID_REQUEST
        );
        assert_eq!(code("1"), INVALID_REQUEST);
        assert_eq!(
            code(r#"{"id":1,"method":"a"}"#),
            INVALID_REQUEST,
            "no jsonrpc"
        );
        assert_eq!(
            code(r#"{"jsonrpc":"1.0","id":1,"method":"a"}"#),
            INVALID_REQUEST
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":null,"method":"a"}"#),
            INVALID_REQUEST,
            "null id"
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":1.5,"method":"a"}"#),
            INVALID_REQUEST,
            "float id"
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":{},"method":"a"}"#),
            INVALID_REQUEST
        );
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":1,"method":7}"#),
            INVALID_REQUEST
        );
        assert_eq!(code(r#"{"jsonrpc":"2.0","id":1}"#), INVALID_REQUEST);
        assert_eq!(
            code(r#"{"jsonrpc":"2.0","id":1,"method":"a","params":[1]}"#),
            INVALID_PARAMS
        );
    }

    #[test]
    fn invalid_messages_keep_a_usable_id_for_the_error_response() {
        match request(r#"{"jsonrpc":"2.0","id":7,"method":3}"#) {
            Incoming::Invalid { id, .. } => assert_eq!(id, json!(7)),
            other => panic!("{other:?}"),
        }
    }

    fn meta(version: Value, caps: Option<Value>) -> Value {
        let mut m = json!({});
        m[META_VERSION] = version;
        if let Some(c) = caps {
            m[META_CAPABILITIES] = c;
        }
        json!({"_meta": m})
    }

    #[test]
    fn era_rules() {
        assert_eq!(
            era_for(&meta(json!(MODERN), Some(json!({}))), false),
            Ok(Era::Modern)
        );
        let missing_caps = era_for(&meta(json!(MODERN), None), false).unwrap_err();
        assert_eq!(missing_caps.code, INVALID_PARAMS);
        let wrong_type = era_for(&meta(json!(MODERN), Some(json!([]))), false).unwrap_err();
        assert_eq!(wrong_type.code, INVALID_PARAMS);
        let unsupported = era_for(&meta(json!("1900-01-01"), Some(json!({}))), false).unwrap_err();
        assert_eq!(unsupported.code, UNSUPPORTED_VERSION);
        assert_eq!(
            unsupported.data.unwrap()["supported"],
            json!([MODERN, LEGACY])
        );
        assert_eq!(
            era_for(&meta(json!(5), None), false).unwrap_err().code,
            INVALID_PARAMS
        );
        assert_eq!(era_for(&json!({}), false).unwrap_err().code, INVALID_PARAMS);
        assert_eq!(era_for(&json!({}), true), Ok(Era::Legacy));
        assert_eq!(
            era_for(&json!({"_meta": 3}), false).unwrap_err().code,
            INVALID_PARAMS
        );
    }

    #[test]
    fn results_are_shaped_per_era() {
        let mut body = Map::new();
        body.insert("tools".into(), json!([]));
        let modern = complete(Era::Modern, body.clone(), true);
        assert_eq!(modern["resultType"], "complete");
        assert_eq!(modern["cacheScope"], "private");
        assert!(modern["ttlMs"].as_i64().unwrap() >= 0);
        assert_eq!(modern["_meta"][META_SERVER_INFO]["name"], "steelwake");
        let uncached = complete(Era::Modern, body.clone(), false);
        assert!(uncached.get("ttlMs").is_none());
        let legacy = complete(Era::Legacy, body, true);
        assert_eq!(legacy, json!({"tools": []}), "legacy results are untouched");
    }
}
