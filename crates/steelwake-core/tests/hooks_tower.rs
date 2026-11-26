//! Lifecycle hooks (ordering, short-circuit, scoping), response observation and Tower layers.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty};
use steelwake_core::prelude::*;
use steelwake_core::{HttpBody, Outcome, ResponseObservation};
use steelwake_testing::TestClient;
use tower::limit::ConcurrencyLimitLayer;
use tower::load_shed::LoadShedLayer;
use tower::timeout::TimeoutLayer;
use tower::util::MapResponseLayer;
use tower::{Service, ServiceBuilder, ServiceExt};

type Log = Arc<Mutex<Vec<String>>>;

fn log() -> Log {
    Arc::default()
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn fwd(
    log: &Log,
    name: &'static str,
) -> impl Fn(HookRequest) -> std::future::Ready<Result<Flow>> + Send + Sync + 'static {
    let log = Arc::clone(log);
    move |req| {
        log.lock().unwrap().push(name.into());
        std::future::ready(req.proceed())
    }
}

fn snd(
    log: &Log,
    name: &'static str,
) -> impl Fn(Response) -> std::future::Ready<Result<Response>> + Send + Sync + 'static {
    let log = Arc::clone(log);
    move |res| {
        log.lock().unwrap().push(name.into());
        std::future::ready(Ok(res))
    }
}

fn obs(log: &Log, name: &'static str) -> impl Fn(&ResponseObservation) + Send + Sync + 'static {
    let log = Arc::clone(log);
    move |o| {
        log.lock()
            .unwrap()
            .push(format!("{name} {}", o.status.map_or(0, |s| s.as_u16())));
    }
}

macro_rules! logged_handler {
    ($log:expr) => {{
        let log = Arc::clone($log);
        move || {
            let log = Arc::clone(&log);
            async move {
                log.lock().unwrap().push("handler".into());
                "ok"
            }
        }
    }};
}

#[tokio::test]
async fn forward_hooks_run_root_to_leaf_and_unwind_in_reverse() {
    let t = log();
    let mut app = App::new();
    app.on_request(fwd(&t, "request root"));
    app.pre_handler(fwd(&t, "pre_handler root"));
    app.on_send(snd(&t, "send root"));
    app.on_response(obs(&t, "response root"));
    let module = Module::new("users")
        .prefix("/users")
        .on_request(fwd(&t, "request users"))
        .pre_handler(fwd(&t, "pre_handler users"))
        .on_send(snd(&t, "send users"))
        .on_response(obs(&t, "response users"))
        .get("/", logged_handler!(&t));
    app.register(module).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(client.get("/users").send().await.unwrap().text(), "ok");
    assert_eq!(
        entries(&t),
        [
            "request root",
            "request users",
            "pre_handler root",
            "pre_handler users",
            "handler",
            "send users",
            "send root",
            "response users 200",
            "response root 200",
        ]
    );
}

#[tokio::test]
async fn hooks_within_one_scope_run_in_insertion_order() {
    let t = log();
    let mut app = App::new();
    app.on_request(fwd(&t, "a"));
    app.on_request(fwd(&t, "b"));
    app.on_request(fwd(&t, "c"));
    app.on_send(snd(&t, "x"));
    app.on_send(snd(&t, "y"));
    app.get("/", logged_handler!(&t)).unwrap();
    TestClient::new(&app.build().await.unwrap())
        .get("/")
        .send()
        .await
        .unwrap();
    assert_eq!(entries(&t), ["a", "b", "c", "handler", "y", "x"]);
}

#[tokio::test]
async fn pre_parsing_runs_before_the_body_is_read_and_pre_handler_after() {
    let t = log();
    let mut app = App::new();
    app.on_request(fwd(&t, "request"));
    app.pre_parsing(fwd(&t, "pre_parsing"));
    app.pre_handler(fwd(&t, "pre_handler"));
    let l = Arc::clone(&t);
    app.post("/echo", move |Body(v): Body<serde_json::Value>| {
        let l = Arc::clone(&l);
        async move {
            l.lock().unwrap().push("handler".into());
            Json(v)
        }
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let ok = client
        .post("/echo")
        .json(&serde_json::json!({"a": 1}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        entries(&t),
        ["request", "pre_parsing", "pre_handler", "handler"]
    );

    // A malformed body fails in extraction: pre_parsing ran, pre_handler and the handler did not.
    t.lock().unwrap().clear();
    let bad = client
        .post("/echo")
        .header("content-type", "application/json")
        .body("{not json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    assert_eq!(entries(&t), ["request", "pre_parsing"]);
}

#[tokio::test]
async fn early_auth_denial_skips_everything_after_it_but_unwinds() {
    let t = log();
    let mut app = App::new();
    app.on_request(|req: HookRequest| {
        std::future::ready(if req.headers().contains_key("authorization") {
            req.proceed()
        } else {
            Err(AppError::unauthorized("Bearer"))
        })
    });
    app.on_request(fwd(&t, "second request hook"));
    app.pre_handler(fwd(&t, "pre_handler"));
    app.on_send(snd(&t, "send"));
    app.on_response(obs(&t, "response"));
    app.get("/private", logged_handler!(&t)).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());

    let denied = client.get("/private").send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(denied.header("www-authenticate"), Some("Bearer"));
    assert_eq!(
        denied.header("content-type"),
        Some("application/problem+json")
    );
    assert_eq!(
        entries(&t),
        ["send", "response 401"],
        "later hooks and the handler are skipped"
    );

    t.lock().unwrap().clear();
    let allowed = client
        .get("/private")
        .header("authorization", "Bearer t")
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::OK);
    assert_eq!(
        entries(&t),
        [
            "second request hook",
            "pre_handler",
            "handler",
            "send",
            "response 200"
        ]
    );
}

#[tokio::test]
async fn a_hook_can_short_circuit_with_its_own_response() {
    let t = log();
    let mut app = App::new();
    app.on_request(|req: HookRequest| {
        std::future::ready(if req.uri().path() == "/cached" {
            req.respond("from cache")
        } else {
            req.proceed()
        })
    });
    app.on_send(snd(&t, "send"));
    app.get("/cached", logged_handler!(&t)).unwrap();
    app.get("/live", logged_handler!(&t)).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(
        client.get("/cached").send().await.unwrap().text(),
        "from cache"
    );
    assert_eq!(entries(&t), ["send"]);
    assert_eq!(client.get("/live").send().await.unwrap().text(), "ok");
}

#[tokio::test]
async fn handler_errors_reach_on_send_and_on_response_as_rendered_errors() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut app = App::new();
    let s = Arc::clone(&seen);
    app.on_send(move |res: Response| {
        s.lock().unwrap().push(res.status().as_u16());
        std::future::ready(Ok(res))
    });
    let t = log();
    app.on_response(obs(&t, "response"));
    app.get("/boom", || async {
        Err::<&str, _>(AppError::conflict("already there"))
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.get("/boom").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(res.header("content-type"), Some("application/problem+json"));
    assert_eq!(*seen.lock().unwrap(), [409]);
    assert_eq!(entries(&t), ["response 409"]);
}

#[tokio::test]
async fn on_send_can_modify_the_response_and_a_failing_hook_becomes_an_error() {
    let mut app = App::new();
    app.on_send(|mut res: Response| {
        res = res.with_header(
            http::HeaderName::from_static("x-stamp"),
            http::HeaderValue::from_static("1"),
        );
        std::future::ready(Ok(res))
    });
    app.get("/a", || async { "a" }).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(
        client.get("/a").send().await.unwrap().header("x-stamp"),
        Some("1")
    );

    let mut app = App::new();
    app.on_send(|_res: Response| {
        std::future::ready(Err(AppError::internal("hook exploded: secret-detail")))
    });
    app.get("/a", || async { "a" }).unwrap();
    let res = TestClient::new(&app.build().await.unwrap())
        .get("/a")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!res.text().contains("secret-detail"));
}

#[tokio::test]
async fn sibling_scope_hooks_never_run() {
    let t = log();
    let a = Module::new("a")
        .prefix("/a")
        .on_request(fwd(&t, "a hook"))
        .on_response(obs(&t, "a response"))
        .get("/", || async { "a" });
    let b = Module::new("b")
        .prefix("/b")
        .on_request(fwd(&t, "b hook"))
        .get("/", || async { "b" });
    let mut app = App::new();
    app.register(a).unwrap();
    app.register(b).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    client.get("/b").send().await.unwrap();
    assert_eq!(entries(&t), ["b hook"]);
}

#[tokio::test]
async fn unmatched_requests_run_only_root_unwind_hooks() {
    let t = log();
    let mut app = App::new();
    app.on_request(fwd(&t, "request root"));
    app.on_send(snd(&t, "send root"));
    app.on_response(obs(&t, "response root"));
    app.register(
        Module::new("m")
            .on_request(fwd(&t, "request m"))
            .on_response(obs(&t, "response m"))
            .get("/m", || async { "m" }),
    )
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.get("/nothing").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert_eq!(entries(&t), ["send root", "response root 404"]);
}

#[tokio::test]
async fn observation_reports_route_status_bytes_and_completion() {
    let seen: Arc<Mutex<Vec<ResponseObservation>>> = Arc::default();
    let s = Arc::clone(&seen);
    let mut app = App::new();
    app.on_response(move |o| s.lock().unwrap().push(o.clone()));
    app.get("/items/{id}", |Path(id): Path<u32>| async move {
        format!("item-{id}")
    })
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    client.get("/items/7").send().await.unwrap();
    let all = seen.lock().unwrap();
    assert_eq!(all.len(), 1, "exactly once");
    let o = &all[0];
    assert_eq!(
        o.route.as_deref(),
        Some("/items/{id}"),
        "the template, not the concrete path"
    );
    assert_eq!(o.status, Some(StatusCode::OK));
    assert_eq!(o.bytes, "item-7".len() as u64);
    assert_eq!(o.outcome, Outcome::Completed);
    assert!(!o.request_id.is_empty());
}

fn service_request(path: &str) -> http::Request<Empty<Bytes>> {
    http::Request::builder()
        .uri(path)
        .body(Empty::new())
        .unwrap()
}

#[tokio::test]
async fn a_dropped_response_body_is_observed_once_as_aborted() {
    let seen: Arc<Mutex<Vec<ResponseObservation>>> = Arc::default();
    let s = Arc::clone(&seen);
    let mut app = App::new();
    app.on_response(move |o| s.lock().unwrap().push(o.clone()));
    app.get("/body", || async { "some body bytes" }).unwrap();
    let running = app.build().await.unwrap();

    let response = running
        .service()
        .oneshot(service_request("/body"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        seen.lock().unwrap().is_empty(),
        "not observed until the body ends or is dropped"
    );
    drop(response);
    let all = seen.lock().unwrap();
    assert_eq!(all.len(), 1, "exactly once");
    assert_eq!(all[0].outcome, Outcome::Aborted);
    assert_eq!(all[0].status, Some(StatusCode::OK));
}

#[tokio::test]
async fn a_fully_read_body_is_observed_once_as_completed() {
    let count = Arc::new(AtomicUsize::new(0));
    let outcome = Arc::new(Mutex::new(None));
    let (c, o) = (Arc::clone(&count), Arc::clone(&outcome));
    let mut app = App::new();
    app.on_response(move |obs| {
        c.fetch_add(1, Ordering::SeqCst);
        *o.lock().unwrap() = Some((obs.outcome, obs.bytes));
    });
    app.get("/body", || async { "12345" }).unwrap();
    let running = app.build().await.unwrap();
    let response = running
        .service()
        .oneshot(service_request("/body"))
        .await
        .unwrap();
    let collected = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&collected[..], b"12345");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(*outcome.lock().unwrap(), Some((Outcome::Completed, 5)));
}

#[tokio::test]
async fn a_cancelled_request_is_observed_once_without_a_status() {
    let seen: Arc<Mutex<Vec<ResponseObservation>>> = Arc::default();
    let s = Arc::clone(&seen);
    let mut app = App::new();
    app.on_response(move |o| s.lock().unwrap().push(o.clone()));
    app.get("/slow", || async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        "never"
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let mut service = running.service();
    let call = service.call(service_request("/slow"));
    let _ = tokio::time::timeout(Duration::from_millis(50), call).await; // dropping the future = client went away
    let all = seen.lock().unwrap();
    assert_eq!(all.len(), 1, "exactly once");
    assert_eq!((all[0].status, all[0].outcome), (None, Outcome::Aborted));
}

#[tokio::test]
async fn tower_timeout_layer_maps_to_504_problem() {
    let mut app = App::new();
    app.register(
        Module::new("slow")
            .prefix("/slow")
            .layer(TimeoutLayer::new(Duration::from_millis(50)))
            .get("/", || async {
                tokio::time::sleep(Duration::from_millis(500)).await;
                "late"
            })
            .get("/fast", || async { "fast" }),
    )
    .unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    let res = client.get("/slow").send().await.unwrap();
    assert_eq!(res.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(res.header("content-type"), Some("application/problem+json"));
    assert!(res.header("x-request-id").is_some());
    assert_eq!(
        client.get("/slow/fast").send().await.unwrap().text(),
        "fast"
    );
}

#[tokio::test]
async fn tower_load_shed_layer_maps_to_503() {
    let mut app = App::new();
    app.layer(
        ServiceBuilder::new()
            .layer(LoadShedLayer::new())
            .layer(ConcurrencyLimitLayer::new(1)),
    );
    app.get("/work", || async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        "done"
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    let (a, b) = tokio::join!(client.get("/work").send(), client.get("/work").send());
    let mut statuses = [a.unwrap().status(), b.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::SERVICE_UNAVAILABLE]);
}

fn stamp(
    label: &'static str,
) -> MapResponseLayer<impl Fn(http::Response<HttpBody>) -> http::Response<HttpBody> + Clone> {
    MapResponseLayer::new(move |mut res: http::Response<HttpBody>| {
        res.headers_mut()
            .append("x-order", http::HeaderValue::from_static(label));
        res
    })
}

#[tokio::test]
async fn custom_layers_nest_outer_scope_outermost() {
    let mut app = App::new();
    app.layer(stamp("root"));
    app.register(
        Module::new("m")
            .prefix("/m")
            .layer(stamp("module-a"))
            .layer(stamp("module-b"))
            .get("/", || async { "m" }),
    )
    .unwrap();
    app.get("/plain", || async { "p" }).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());

    let res = client.get("/m").send().await.unwrap();
    let order: Vec<_> = res
        .headers()
        .get_all("x-order")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    // The innermost layer touches the response first, the outermost last.
    assert_eq!(order, ["module-b", "module-a", "root"]);

    let plain: Vec<_> = client
        .get("/plain")
        .send()
        .await
        .unwrap()
        .headers()
        .get_all("x-order")
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        plain,
        ["root"],
        "a module's layers do not leak to other routes"
    );
}

#[tokio::test]
async fn layers_wrap_hooks_and_see_short_circuit_responses() {
    let mut app = App::new();
    app.layer(stamp("layer"));
    app.on_request(|req: HookRequest| std::future::ready(req.respond("blocked")));
    app.get("/x", || async { "x" }).unwrap();
    let res = TestClient::new(&app.build().await.unwrap())
        .get("/x")
        .send()
        .await
        .unwrap();
    assert_eq!(res.text(), "blocked");
    assert_eq!(res.header("x-order"), Some("layer"));
}

#[tokio::test]
async fn app_service_composes_with_external_tower_middleware() {
    let mut app = App::new();
    app.get("/fast", || async { "fast" }).unwrap();
    app.get("/slow", || async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        "slow"
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let service = ServiceBuilder::new()
        .timeout(Duration::from_millis(100))
        .service(running.service());

    let ok = service
        .clone()
        .oneshot(service_request("/fast"))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let elapsed = service.clone().oneshot(service_request("/slow")).await;
    assert!(
        elapsed.is_err(),
        "the outer Tower timeout fires; AppService itself stays infallible"
    );
}
