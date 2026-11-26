//! Adversarial path handling: a seed corpus with expected outcomes plus random strings.
//! Invariant: the router never panics, never answers 5xx, and a handler never sees a decoded
//! `\`, NUL, control character or encoded separator.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use proptest::prelude::*;
use steelwake_core::prelude::*;
use steelwake_testing::TestClient;

async fn echo(ctx: Context) -> Result<String> {
    ctx.param::<String>("rest")
}

async fn by_id(Path(id): Path<u64>) -> String {
    id.to_string()
}

fn app() -> App {
    let mut app = App::new();
    app.get("/", || async { "root" }).unwrap();
    app.get("/files/{*rest}", echo).unwrap();
    app.get("/users/{id}", by_id).unwrap();
    app.get("/trailing/", || async { "t" }).unwrap();
    app
}

/// Returns None when the string is not even a valid request target (rejected before routing).
async fn status_and_body(client: &TestClient, path: &str) -> Option<(u16, String)> {
    match client.get(path).send().await {
        Ok(res) => Some((res.status().as_u16(), res.text())),
        Err(_) => None,
    }
}

#[tokio::test]
async fn seed_corpus_matches_expectations() {
    let client = TestClient::new(&app().build().await.unwrap());
    let corpus = include_str!("corpus/paths.tsv");
    let mut checked = 0;
    for line in corpus
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let (path, expected) = line.split_once('\t').expect("path<TAB>expected");
        let Some((status, body)) = status_and_body(&client, path).await else {
            // Not a valid HTTP request target; the transport rejects it before the router.
            continue;
        };
        checked += 1;
        assert!(status < 500, "{path:?} -> {status}: {body}");
        if expected != "*" {
            assert_eq!(status.to_string(), expected, "{path:?}: {body}");
        }
        if status == 200 && path.starts_with("/files/") {
            assert!(
                !body.contains('\\') && !body.bytes().any(|b| b < 0x20 || b == 0x7f),
                "{path:?} leaked {body:?}"
            );
        }
    }
    assert!(
        checked >= 35,
        "corpus was mostly skipped: only {checked} entries reached the router"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_paths_never_panic_or_5xx(tail in "[A-Za-z0-9%._~/;:@!$&'()*+,=\\\\-]{0,48}") {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let outcome = runtime.block_on(async {
            let client = TestClient::new(&app().build().await.unwrap());
            let mut results = Vec::new();
            for prefix in ["/files/", "/users/", "/"] {
                results.push(status_and_body(&client, &format!("{prefix}{tail}")).await);
            }
            results
        });
        for (status, body) in outcome.into_iter().flatten() {
            prop_assert!(status < 500, "5xx for tail {tail:?}: {body}");
            if status == 200 {
                prop_assert!(!body.contains('\\') && !body.bytes().any(|b| b < 0x20 || b == 0x7f));
            }
        }
    }
}
