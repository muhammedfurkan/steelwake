//! Route compilation and resolution.
//!
//! Patterns use `/users/{id}` and a terminal `{*rest}` wildcard. Matching runs
//! on the *raw* request path (never normalised or double-decoded); parameter
//! values are decoded once afterwards by [`crate::percent`]. Static segments beat
//! parameters, which beat wildcards. The query string never takes part.

use std::collections::{HashMap, HashSet};

use http::{HeaderValue, Method};

use crate::codes;
use crate::error::AppError;
use std::sync::Arc;

use crate::config::ServerConfig;
use crate::handler::BoxedHandler;
use crate::hooks::StageHooks;
use crate::module::RouteService;
use crate::percent::decode_param_into;
use crate::scope::Scope;

/// Everything the pipeline needs to run one route, shared by all its methods' requests.
pub(crate) struct RouteCore {
    pub(crate) handler: BoxedHandler,
    pub(crate) hooks: Arc<StageHooks>,
    pub(crate) scope: Arc<Scope>,
    pub(crate) config: Arc<ServerConfig>,
}

impl std::fmt::Debug for RouteCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RouteCore").finish_non_exhaustive()
    }
}

/// A compiled route: its core plus the layered service, if any layers apply.
pub(crate) struct Route {
    pub(crate) core: Arc<RouteCore>,
    pub(crate) layered: Option<RouteService>,
}

/// A route as registered, before compilation.
pub(crate) struct RouteDef {
    pub(crate) method: Method,
    pub(crate) pattern: String,
    pub(crate) route: Arc<Route>,
}

/// Parameter names found while validating a pattern.
pub(crate) struct PatternInfo {
    pub(crate) wildcard: Option<String>,
}

fn invalid(pattern: &str, why: &str) -> AppError {
    AppError::from_code(
        &codes::INVALID_ROUTE_PATH,
        format!("Invalid route path `{pattern}`: {why}."),
    )
}

fn valid_param_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Characters allowed literally in a static segment. `%` is excluded because
/// patterns are matched against the raw path and must not smuggle encodings.
fn valid_static_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "-._~!$&'()*+,;=:@".contains(c)
}

/// Validates a pattern and returns its parameter facts.
pub(crate) fn validate_pattern(pattern: &str) -> Result<PatternInfo, AppError> {
    if !pattern.starts_with('/') {
        return Err(invalid(pattern, "must start with `/`"));
    }
    if pattern == "/" {
        return Ok(PatternInfo { wildcard: None });
    }
    let body = &pattern[1..];
    let trailing_slash = body.ends_with('/');
    let body = body.strip_suffix('/').unwrap_or(body);
    let segments: Vec<&str> = body.split('/').collect();
    let mut seen = HashSet::new();
    let mut wildcard = None;
    for (index, segment) in segments.iter().enumerate() {
        if segment.is_empty() {
            return Err(invalid(pattern, "empty path segment (`//`)"));
        }
        if let Some(inner) = segment.strip_prefix('{') {
            let Some(inner) = inner.strip_suffix('}') else {
                return Err(invalid(pattern, "unterminated `{` in parameter"));
            };
            let (name, is_wildcard) = match inner.strip_prefix('*') {
                Some(name) => (name, true),
                None => (inner, false),
            };
            if !valid_param_name(name) {
                return Err(invalid(
                    pattern,
                    "parameter names must match [A-Za-z_][A-Za-z0-9_]*",
                ));
            }
            if !seen.insert(name) {
                return Err(invalid(pattern, "duplicate parameter name"));
            }
            if is_wildcard {
                if index != segments.len() - 1 || trailing_slash {
                    return Err(invalid(
                        pattern,
                        "wildcard `{*name}` must be the final segment",
                    ));
                }
                wildcard = Some(name.to_owned());
            }
        } else if let Some(bad) = segment.chars().find(|&c| !valid_static_char(c)) {
            return Err(invalid(
                pattern,
                &format!(
                    "character {bad:?} is not allowed in a static segment (use ASCII unreserved characters; `{{`, `}}` and `%` are reserved)"
                ),
            ));
        }
    }
    Ok(PatternInfo { wildcard })
}

type Pairs = Vec<(String, String)>;

thread_local! {
    static SPARE_PARAMS: std::cell::Cell<Pairs> = const { std::cell::Cell::new(Vec::new()) };
}

/// Each live request owns its captures. A worker reuses one small list after the request is dropped.
#[derive(Debug)]
pub(crate) struct PathParams(pub(crate) Pairs);

impl PathParams {
    pub(crate) fn buffer(count: usize) -> Pairs {
        let mut params = if count > 0 && count <= 8 {
            SPARE_PARAMS
                .try_with(std::cell::Cell::take)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        params.resize_with(count, Default::default);
        params
    }
}

impl Drop for PathParams {
    fn drop(&mut self) {
        let pairs = &mut self.0;
        if pairs.is_empty()
            || pairs.capacity() > 8
            || pairs
                .iter()
                .any(|(k, v)| k.capacity() > 128 || v.capacity() > 256)
        {
            return;
        }
        for (name, value) in pairs.iter_mut() {
            name.clear();
            value.clear();
        }
        let _ = SPARE_PARAMS.try_with(|slot| slot.set(std::mem::take(pairs)));
    }
}

struct PathEntry {
    pattern: String,
    wildcard: Option<String>,
    methods: Vec<(Method, Arc<Route>)>,
    allow: HeaderValue,
}

/// Immutable compiled route table.
pub(crate) struct Router {
    matcher: matchit::Router<usize>,
    entries: Vec<PathEntry>,
}

/// Outcome of resolving a request.
pub(crate) enum Resolution<'r> {
    Handler {
        route: &'r Arc<Route>,
        params: Vec<(String, String)>,
        pattern: &'r str,
    },
    Options {
        allow: &'r HeaderValue,
    },
    MethodNotAllowed {
        allow: &'r HeaderValue,
    },
    NotFound,
    BadPath(AppError),
}

fn method_rank(method: &Method) -> (u8, String) {
    let rank = match *method {
        Method::GET => 0,
        Method::HEAD => 1,
        Method::POST => 2,
        Method::PUT => 3,
        Method::PATCH => 4,
        Method::DELETE => 5,
        Method::OPTIONS => 6,
        Method::TRACE => 7,
        Method::CONNECT => 8,
        _ => 9,
    };
    (rank, method.as_str().to_owned())
}

/// Deterministic `Allow` value: canonical order, HEAD implied by GET, OPTIONS always.
fn allow_header(methods: &[(Method, Arc<Route>)]) -> HeaderValue {
    let mut set: Vec<Method> = methods.iter().map(|(m, _)| m.clone()).collect();
    if set.contains(&Method::GET) && !set.contains(&Method::HEAD) {
        set.push(Method::HEAD);
    }
    if !set.contains(&Method::OPTIONS) {
        set.push(Method::OPTIONS);
    }
    set.sort_by_key(method_rank);
    let joined = set
        .iter()
        .map(Method::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    // Methods are validated tokens, so this cannot fail; fall back to a safe constant anyway.
    HeaderValue::from_str(&joined).unwrap_or_else(|_| HeaderValue::from_static("OPTIONS"))
}

impl Router {
    /// Compiles route definitions, failing on duplicates and ambiguities.
    pub(crate) fn build(defs: Vec<RouteDef>) -> Result<Self, AppError> {
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut entries: Vec<PathEntry> = Vec::new();
        let mut matcher = matchit::Router::new();

        for def in defs {
            let info = validate_pattern(&def.pattern)?;
            let slot = match index.get(&def.pattern) {
                Some(&slot) => slot,
                None => {
                    let slot = entries.len();
                    matcher.insert(def.pattern.clone(), slot).map_err(|err| {
                        AppError::from_code(
                            &codes::AMBIGUOUS_ROUTE,
                            format!(
                                "Route `{}` is ambiguous with an existing route.",
                                def.pattern
                            ),
                        )
                        .with_source(err)
                    })?;
                    index.insert(def.pattern.clone(), slot);
                    entries.push(PathEntry {
                        pattern: def.pattern.clone(),
                        wildcard: info.wildcard,
                        methods: Vec::new(),
                        allow: HeaderValue::from_static("OPTIONS"),
                    });
                    slot
                }
            };
            let entry = &mut entries[slot];
            if entry.methods.iter().any(|(m, _)| *m == def.method) {
                return Err(AppError::from_code(
                    &codes::DUPLICATE_ROUTE,
                    format!(
                        "Route `{} {}` is registered twice.",
                        def.method, def.pattern
                    ),
                ));
            }
            entry.methods.push((def.method, def.route));
        }
        for entry in &mut entries {
            entry.allow = allow_header(&entry.methods);
        }
        Ok(Self { matcher, entries })
    }

    /// Resolves a request. `path` is the raw (still percent-encoded) URI path.
    pub(crate) fn resolve(&self, method: &Method, path: &str) -> Resolution<'_> {
        let Ok(found) = self.matcher.at(path) else {
            return Resolution::NotFound;
        };
        let entry = &self.entries[*found.value];

        let count = found.params.len();
        let mut params = PathParams::buffer(count);
        for ((name, raw), (key, value)) in found.params.iter().zip(&mut params) {
            let is_wildcard = entry.wildcard.as_deref() == Some(name);
            if let Err(err) = decode_param_into(raw, is_wildcard, value) {
                return Resolution::BadPath(
                    AppError::from_code(
                        &codes::MALFORMED_PATH,
                        "The request path contains a malformed or forbidden encoding.",
                    )
                    .with_source(err),
                );
            }
            name.clone_into(key);
        }

        let find = |wanted: &Method| {
            entry
                .methods
                .iter()
                .find(|(m, _)| m == wanted)
                .map(|(_, h)| h)
        };
        if let Some(route) = find(method) {
            return Resolution::Handler {
                route,
                params,
                pattern: &entry.pattern,
            };
        }
        if *method == Method::HEAD {
            if let Some(route) = find(&Method::GET) {
                return Resolution::Handler {
                    route,
                    params,
                    pattern: &entry.pattern,
                };
            }
        }
        if *method == Method::OPTIONS {
            return Resolution::Options {
                allow: &entry.allow,
            };
        }
        Resolution::MethodNotAllowed {
            allow: &entry.allow,
        }
    }

    /// Every registered (method, pattern) pair, in registration-path order.
    pub(crate) fn routes(&self) -> impl Iterator<Item = (&Method, &str)> {
        self.entries
            .iter()
            .flat_map(|e| e.methods.iter().map(move |(m, _)| (m, e.pattern.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_validation_table() {
        let ok = [
            "/",
            "/users",
            "/users/{id}",
            "/users/{id}/posts/{post_id}",
            "/files/{*rest}",
            "/a/",
            "/a-b/c.d",
        ];
        for p in ok {
            assert!(validate_pattern(p).is_ok(), "{p} should be valid");
        }
        let bad = [
            "",
            "users",
            "//",
            "/a//b",
            "/{",
            "/{}",
            "/{1a}",
            "/{a}/{a}",
            "/{*r}/x",
            "/{*r}/",
            "/a b",
            "/a%20b",
            "/caf\u{e9}",
            "/x{id}",
            "/{a-b}",
            "/a?b",
            "/a#b",
        ];
        for p in bad {
            assert!(validate_pattern(p).is_err(), "{p:?} should be invalid");
        }
    }
}
