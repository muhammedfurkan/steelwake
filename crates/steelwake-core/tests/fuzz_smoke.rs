//! Property-based fuzz smoke for the request boundary (bodies, query strings, header values) through the real
//! service path. This is **not** coverage-guided fuzzing (the coverage-guided libFuzzer targets live in `fuzz/`); it
//! checks three invariants over many random and mutated inputs: no panic, no 5xx, and an error answer never echoes the input.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use proptest::prelude::*;
use serde::Deserialize;
use steelwake_core::prelude::*;
use steelwake_testing::TestClient;

#[derive(Debug, Deserialize)]
struct Item {
    #[allow(dead_code)]
    name: String,
    #[allow(dead_code)]
    count: Option<u32>,
    #[allow(dead_code)]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct Filter {
    #[allow(dead_code)]
    q: Option<String>,
    #[allow(dead_code)]
    limit: Option<u32>,
}

fn app() -> App {
    let mut app = App::new();
    app.post("/items", |Body(_): Body<Item>| async { "ok" })
        .unwrap();
    app.get("/search", |Query(_): Query<Filter>| async { "ok" })
        .unwrap();
    app.get("/items/{id}", |Path(id): Path<u32>| async move {
        id.to_string()
    })
    .unwrap();
    app.get("/echo-header", |ctx: Context| async move {
        ctx.headers()
            .get("x-fuzz")
            .and_then(|v| v.to_str().ok())
            .map(str::len)
            .unwrap_or(0)
            .to_string()
    })
    .unwrap();
    app
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Flips, drops, duplicates and inserts bytes in `seed`.
fn mutate(seed: &[u8], edits: &[(u8, usize, u8)]) -> Vec<u8> {
    let mut bytes = seed.to_vec();
    for &(kind, at, value) in edits {
        if bytes.is_empty() {
            bytes.push(value);
            continue;
        }
        let at = at % bytes.len();
        match kind % 4 {
            0 => bytes[at] ^= value | 1,
            1 => {
                bytes.remove(at);
            }
            2 => bytes.insert(at, value),
            _ => bytes.truncate(at),
        }
    }
    bytes
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Mutated JSON: never 5xx; any error answer must not contain the (unique) marker the valid seed carried.
    #[test]
    fn mutated_json_bodies_never_5xx_or_echo(
        marker in "[A-Z]{12}",
        edits in proptest::collection::vec((any::<u8>(), any::<usize>(), any::<u8>()), 0..6),
        content_type in prop_oneof![Just("application/json"), Just("application/json; charset=utf-8"), Just("text/plain"), Just("application/x-www-form-urlencoded"), Just("")],
    ) {
        let seed = format!("{{\"name\":\"{marker}\",\"count\":7,\"tags\":[\"a\",\"b\"]}}");
        let body = mutate(seed.as_bytes(), &edits);
        let (status, text) = runtime().block_on(async {
            let client = TestClient::new(&app().build().await.unwrap());
            let mut request = client.post("/items").body(body.clone());
            if !content_type.is_empty() {
                request = request.header("content-type", content_type);
            }
            let res = request.send().await.unwrap();
            (res.status().as_u16(), res.text())
        });
        prop_assert!(status < 500, "status {status}: {text}");
        if status >= 400 {
            prop_assert!(!text.contains(&marker), "an error answer echoed the input: {text}");
        }
    }

    /// Arbitrary bytes as a body.
    #[test]
    fn arbitrary_body_bytes_never_5xx(body in proptest::collection::vec(any::<u8>(), 0..2048)) {
        let status = runtime().block_on(async {
            let client = TestClient::new(&app().build().await.unwrap());
            client.post("/items").header("content-type", "application/json").body(body.clone()).send().await.unwrap().status().as_u16()
        });
        prop_assert!(status < 500);
    }

    /// Arbitrary (valid-as-URI) query strings against a typed extractor.
    #[test]
    fn arbitrary_query_strings_never_5xx_or_echo(query in "[A-Za-z0-9%=&+._~!$'()*,;:@/?-]{0,120}") {
        let (status, text) = runtime().block_on(async {
            let client = TestClient::new(&app().build().await.unwrap());
            match client.get(&format!("/search?{query}")).send().await {
                Ok(res) => (res.status().as_u16(), res.text()),
                Err(_) => (400, String::new()), // not even a valid request target: rejected before routing
            }
        });
        prop_assert!(status < 500, "{query:?} -> {status}: {text}");
        if status >= 400 && query.len() > 8 {
            prop_assert!(!text.contains(&query), "an error answer echoed the query: {text}");
        }
    }

    /// Typed path segments: anything but a decimal u32 is a 4xx, and the offending text is never echoed.
    #[test]
    fn typed_path_segments_never_5xx_or_echo(segment in "[A-Za-z0-9%._~-]{1,40}") {
        let (status, text) = runtime().block_on(async {
            let client = TestClient::new(&app().build().await.unwrap());
            match client.get(&format!("/items/{segment}")).send().await {
                Ok(res) => (res.status().as_u16(), res.text()),
                Err(_) => (400, String::new()),
            }
        });
        prop_assert!(status < 500, "{segment:?} -> {status}");
        if status >= 400 && segment.len() > 6 {
            prop_assert!(!text.contains(&segment), "echoed the path segment: {text}");
        }
    }

    /// Header values the transport accepts must not break the handler.
    #[test]
    fn arbitrary_header_values_never_5xx(value in proptest::collection::vec(32u8..=126, 0..300)) {
        let value = String::from_utf8(value).unwrap();
        let status = runtime().block_on(async {
            let client = TestClient::new(&app().build().await.unwrap());
            match client.get("/echo-header").header("x-fuzz", &value).send().await {
                Ok(res) => res.status().as_u16(),
                Err(_) => 400,
            }
        });
        prop_assert!(status < 500);
    }
}
