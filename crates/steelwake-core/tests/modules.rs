//! Modules, scoped providers, exports, plugins, startup ordering, rollback and describe.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use steelwake_core::prelude::*;
use steelwake_core::{Requirement, ServerConfig};
use steelwake_testing::TestClient;
use tokio::sync::oneshot;

type Log = Arc<Mutex<Vec<String>>>;

fn log() -> Log {
    Arc::default()
}

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

struct Config(&'static str);
struct Secret(&'static str);
struct Shared(&'static str);
struct Repo(Arc<Config>);
struct Svc(Arc<Repo>);

async fn show_config(Service(c): Service<Config>) -> &'static str {
    c.0
}

async fn show_secret(Service(s): Service<Secret>) -> &'static str {
    s.0
}

async fn show_shared(State(s): State<Shared>) -> &'static str {
    s.0
}

async fn run_err(app: App) -> AppError {
    app.build().await.unwrap_err()
}

#[tokio::test]
async fn prefixes_join_across_nesting_and_root_slash_means_the_prefix() {
    let admin = Module::new("admin")
        .prefix("/admin")
        .get("/stats", || async { "stats" });
    let users = Module::new("users")
        .prefix("/users")
        .get("/", || async { "index" })
        .get("/{id}", |Path(id): Path<u64>| async move {
            format!("user {id}")
        })
        .register(admin);
    let mut app = App::new();
    app.get("/health", || async { "ok" }).unwrap();
    app.register(users).unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);

    assert_eq!(client.get("/users").send().await.unwrap().text(), "index");
    assert_eq!(
        client.get("/users/7").send().await.unwrap().text(),
        "user 7"
    );
    assert_eq!(
        client
            .get("/users/admin/stats")
            .send()
            .await
            .unwrap()
            .text(),
        "stats"
    );
    assert_eq!(
        client.get("/users/").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client.get("/admin/stats").send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );

    let ids: Vec<_> = running
        .descriptor()
        .routes
        .iter()
        .map(|r| (r.id.as_str(), r.module_id.as_str()))
        .collect();
    assert!(
        ids.contains(&("GET /users/admin/stats", "users.admin")),
        "{ids:?}"
    );
    assert!(ids.contains(&("GET /health", "root")));
}

#[tokio::test]
async fn full_route_collisions_across_modules_fail_before_listen() {
    let mut app = App::new();
    app.get("/users/me", || async { "root" }).unwrap();
    app.register(
        Module::new("users")
            .prefix("/users")
            .get("/me", || async { "module" }),
    )
    .unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E002");
}

#[tokio::test]
async fn module_declaration_errors_are_reported_at_registration() {
    let mut app = App::new();
    app.register(Module::new("users")).unwrap();
    assert_eq!(
        app.register(Module::new("users")).unwrap_err().code(),
        "SWK-E010"
    );
    for bad in ["1bad", "has space", "", "root", "a/b"] {
        let err = App::new().register(Module::new(bad)).unwrap_err();
        assert_eq!(err.code(), "SWK-E013", "{bad:?}");
    }
    for bad in ["/users/", "/{*rest}", "no-slash"] {
        let err = App::new()
            .register(Module::new("m").prefix(bad))
            .unwrap_err();
        assert!(
            err.code() == "SWK-E013" || err.code() == "SWK-E001",
            "{bad}: {}",
            err.code()
        );
    }
}

#[tokio::test]
async fn children_inherit_parent_providers() {
    let grandchild = Module::new("leaf").prefix("/leaf").get("/", show_config);
    let child = Module::new("mid")
        .prefix("/mid")
        .get("/", show_config)
        .register(grandchild);
    let mut app = App::new();
    app.provide(Config("cfg")).unwrap();
    app.register(child).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(client.get("/mid").send().await.unwrap().text(), "cfg");
    assert_eq!(client.get("/mid/leaf").send().await.unwrap().text(), "cfg");
}

#[tokio::test]
async fn sibling_private_providers_are_invisible() {
    let a = Module::new("a")
        .prefix("/a")
        .provide(Secret("a-secret"))
        .get("/", show_secret);
    let b = Module::new("b").prefix("/b").get("/", show_secret);
    let mut app = App::new();
    app.register(a).unwrap();
    app.register(b).unwrap();
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E006");
    assert!(err.detail().contains("GET /b"), "{}", err.detail());
    assert!(err.detail().contains("`b`"), "{}", err.detail());
    assert!(
        !err.detail().contains("GET /a"),
        "module a legitimately sees its own provider"
    );
}

#[tokio::test]
async fn parent_cannot_see_child_providers_unless_exported() {
    let child = Module::new("child").provide(Secret("hidden"));
    let mut app = App::new();
    app.register(child).unwrap();
    app.get("/s", show_secret).unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E006");
}

#[tokio::test]
async fn exports_flow_to_the_parent_and_its_other_children() {
    let producer = Module::new("producer")
        .provide(Shared("shared"))
        .export::<Shared>();
    let consumer = Module::new("consumer").prefix("/c").get("/", show_shared);
    let mut app = App::new();
    app.register(producer).unwrap();
    app.register(consumer).unwrap();
    app.get("/root", show_shared).unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    assert_eq!(client.get("/root").send().await.unwrap().text(), "shared");
    assert_eq!(client.get("/c").send().await.unwrap().text(), "shared");
    let provider = running
        .descriptor()
        .providers
        .iter()
        .find(|p| p.type_name.ends_with("Shared"))
        .unwrap();
    assert!(provider.exported);
}

#[tokio::test]
async fn reexport_through_an_intermediate_module() {
    let leaf = Module::new("leaf")
        .provide(Shared("deep"))
        .export::<Shared>();
    let mid = Module::new("mid").register(leaf).export::<Shared>();
    let mut app = App::new();
    app.register(mid).unwrap();
    app.get("/s", show_shared).unwrap();
    let client = TestClient::new(&app.build().await.unwrap());
    assert_eq!(client.get("/s").send().await.unwrap().text(), "deep");
}

#[tokio::test]
async fn invalid_and_conflicting_exports_fail() {
    // Exports something it never provides.
    let mut app = App::new();
    app.register(Module::new("m").export::<Shared>()).unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E014");

    // Two children export the same type.
    let mut app = App::new();
    app.register(Module::new("a").provide(Shared("a")).export::<Shared>())
        .unwrap();
    app.register(Module::new("b").provide(Shared("b")).export::<Shared>())
        .unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E011");
}

#[tokio::test]
async fn providers_may_not_shadow_inherited_or_exported_ones() {
    let mut app = App::new();
    app.provide(Config("root")).unwrap();
    app.register(Module::new("child").provide(Config("child")))
        .unwrap();
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E011");
    assert!(err.detail().contains("shadow"), "{}", err.detail());

    // Exported type vs a sibling's local provider of the same type.
    let mut app = App::new();
    app.register(Module::new("a").provide(Shared("a")).export::<Shared>())
        .unwrap();
    app.register(Module::new("b").provide(Shared("b"))).unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E011");

    // Same type twice in one module.
    let m = Module::new("dup").provide(Secret("1")).provide(Secret("2"));
    let mut app = App::new();
    app.register(m).unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E007");
}

#[tokio::test]
async fn factories_resolve_dependencies_in_order() {
    let order = log();
    let o1 = Arc::clone(&order);
    let o2 = Arc::clone(&order);
    let o3 = Arc::clone(&order);
    let mut app = App::new();
    // Registered "backwards": Svc first, then Repo, then Config.
    app.provide_with(move |repo: Arc<Repo>| {
        o1.lock().unwrap().push("Svc".into());
        async move { Ok(Svc(repo)) }
    })
    .unwrap();
    app.provide_with(move |cfg: Arc<Config>| {
        o2.lock().unwrap().push("Repo".into());
        async move { Ok(Repo(cfg)) }
    })
    .unwrap();
    app.provide_with(move || {
        o3.lock().unwrap().push("Config".into());
        async move { Ok(Config("from-factory")) }
    })
    .unwrap();
    app.get("/v", |Service(s): Service<Svc>| async move { s.0.0.0 })
        .unwrap();
    let running = app.build().await.unwrap();

    assert_eq!(entries(&order), ["Config", "Repo", "Svc"]);
    assert_eq!(
        TestClient::new(&running)
            .get("/v")
            .send()
            .await
            .unwrap()
            .text(),
        "from-factory"
    );
    // Deterministic: the descriptor reports the same order.
    let init: Vec<_> = running
        .descriptor()
        .init_order
        .iter()
        .map(|s| s.rsplit("::").next().unwrap().to_owned())
        .collect();
    assert_eq!(init, ["Config", "Repo", "Svc"]);
}

#[tokio::test]
async fn independent_providers_initialise_in_registration_order() {
    let order = log();
    let mut app = App::new();
    for (i, name) in ["first", "second", "third"].into_iter().enumerate() {
        let order = Arc::clone(&order);
        match i {
            0 => app
                .provide_with(move || {
                    order.lock().unwrap().push(name.into());
                    async move { Ok(Config("1")) }
                })
                .unwrap(),
            1 => app
                .provide_with(move || {
                    order.lock().unwrap().push(name.into());
                    async move { Ok(Secret("2")) }
                })
                .unwrap(),
            _ => app
                .provide_with(move || {
                    order.lock().unwrap().push(name.into());
                    async move { Ok(Shared("3")) }
                })
                .unwrap(),
        };
    }
    app.build().await.unwrap();
    assert_eq!(entries(&order), ["first", "second", "third"]);
}

#[tokio::test]
async fn missing_factory_dependency_is_reported_with_its_module() {
    let mut app = App::new();
    app.register(
        Module::new("m").provide_with(|_c: Arc<Config>| async { Ok(Repo(Arc::new(Config("x")))) }),
    )
    .unwrap();
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E006");
    assert!(
        err.detail().contains("Repo")
            && err.detail().contains("Config")
            && err.detail().contains("`m`"),
        "{}",
        err.detail()
    );
}

struct A;
struct B;
struct C;

#[tokio::test]
async fn dependency_cycles_are_reported_with_the_chain() {
    let mut app = App::new();
    app.provide_with(|_: Arc<B>| async { Ok(A) }).unwrap();
    app.provide_with(|_: Arc<C>| async { Ok(B) }).unwrap();
    app.provide_with(|_: Arc<A>| async { Ok(C) }).unwrap();
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E012");
    let detail = err.detail().to_owned();
    assert!(
        detail.contains("::A -> ") && detail.contains("::B") && detail.contains("::C"),
        "{detail}"
    );
    // The chain starts and ends at the same type.
    let chain = detail.split(": ").nth(1).unwrap().trim_end_matches('.');
    let parts: Vec<_> = chain.split(" -> ").collect();
    assert_eq!(parts.first(), parts.last(), "{detail}");
    assert_eq!(parts.len(), 4, "{detail}");

    // A self-dependency.
    let mut app = App::new();
    app.provide_with(|_: Arc<A>| async { Ok(A) }).unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E012");
}

fn hook_log(
    log: &Log,
    name: &'static str,
) -> impl FnOnce(Arc<Secret>) -> std::future::Ready<()> + Send + 'static {
    let log = Arc::clone(log);
    move |_| {
        log.lock().unwrap().push(format!("shutdown {name}"));
        std::future::ready(())
    }
}

#[tokio::test]
async fn startup_failure_rolls_back_in_reverse_order() {
    let events = log();
    let mut app = App::new();
    app.provide(Secret("one")).unwrap();
    app.on_shutdown::<Secret, _, _>(hook_log(&events, "Secret"));
    {
        let events = Arc::clone(&events);
        let e2 = Arc::clone(&events);
        app.provide_with(move |_s: Arc<Secret>| {
            events.lock().unwrap().push("init Config".into());
            async { Ok(Config("two")) }
        })
        .unwrap();
        app.on_shutdown::<Config, _, _>(move |_c| {
            e2.lock().unwrap().push("shutdown Config".into());
            std::future::ready(())
        });
    }
    {
        let events = Arc::clone(&events);
        let e3 = Arc::clone(&events);
        app.provide_with(move |_c: Arc<Config>| {
            events.lock().unwrap().push("init Shared (fails)".into());
            async { Err::<Shared, _>(AppError::internal("password=hunter2 refused")) }
        })
        .unwrap();
        app.on_shutdown::<Shared, _, _>(move |_s| {
            e3.lock().unwrap().push("shutdown Shared".into());
            std::future::ready(())
        });
    }
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E009");
    assert!(err.detail().contains("Shared"));
    assert!(
        !err.detail().contains("hunter2"),
        "factory error text must stay internal"
    );
    assert_eq!(
        entries(&events),
        [
            "init Config",
            "init Shared (fails)",
            "shutdown Config",
            "shutdown Secret"
        ],
        "only started providers are shut down, newest first; the failed one never started"
    );
}

#[tokio::test]
async fn cancelling_startup_rolls_back_started_providers() {
    let events = log();
    let (tx, rx) = oneshot::channel::<()>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let mut app = App::new();
    app.provide(Secret("one")).unwrap();
    app.on_shutdown::<Secret, _, _>(hook_log(&events, "Secret"));
    {
        let tx = Arc::clone(&tx);
        app.provide_with(move |_s: Arc<Secret>| {
            // Signal that we are mid-initialisation, then never finish.
            if let Some(tx) = tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            std::future::pending::<Result<Config>>()
        })
        .unwrap();
    }
    let build = tokio::spawn(app.build());
    rx.await.unwrap();
    build.abort(); // drops the build future mid-initialisation
    let _ = build.await;
    for _ in 0..50 {
        if !entries(&events).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(entries(&events), ["shutdown Secret"]);
}

#[tokio::test]
async fn describe_runs_no_factory_and_build_runs_each_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let make = |calls: Arc<AtomicUsize>| {
        let mut app = App::new();
        app.provide_with(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok(Config("x")) }
        })
        .unwrap();
        app.get("/c", show_config).unwrap();
        app
    };
    let descriptor = make(Arc::clone(&calls)).describe().unwrap();
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "describe must not initialise providers"
    );
    assert_eq!(descriptor.providers.len(), 1);
    assert_eq!(descriptor.providers[0].kind, "factory");

    make(Arc::clone(&calls)).build().await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn describe_validates_the_same_errors_as_build() {
    let mut app = App::new();
    app.get("/x", show_secret).unwrap();
    assert_eq!(app.describe().unwrap_err().code(), "SWK-E006");

    let mut app = App::new();
    app.get("/a/{x}", || async { "" }).unwrap();
    app.get("/a/{y}", || async { "" }).unwrap();
    assert_eq!(app.describe().unwrap_err().code(), "SWK-E003");
}

#[tokio::test]
async fn descriptor_is_deterministic_and_contains_no_values() {
    let make = || {
        let mut app = App::new();
        app.provide(Secret("super-secret-value")).unwrap();
        app.register(Module::new("users").prefix("/users").get("/", show_secret))
            .unwrap();
        app
    };
    let a = serde_json::to_string(&make().describe().unwrap()).unwrap();
    let b = serde_json::to_string(&make().describe().unwrap()).unwrap();
    assert_eq!(a, b);
    assert!(!a.contains("super-secret-value"));
    assert!(a.contains("Secret"));
}

#[tokio::test]
async fn shutdown_hooks_run_once_in_reverse_order_and_a_stuck_hook_cannot_block() {
    let events = log();
    let mut config = ServerConfig::default();
    config.shutdown_deadline = Duration::from_millis(50);
    let mut app = App::with_config(config);
    app.provide(Secret("s")).unwrap();
    app.provide_with(|_s: Arc<Secret>| async { Ok(Config("c")) })
        .unwrap();
    app.provide_with(|_c: Arc<Config>| async { Ok(Shared("sh")) })
        .unwrap();
    let e = Arc::clone(&events);
    app.on_shutdown::<Secret, _, _>(move |_| {
        e.lock().unwrap().push("Secret".into());
        std::future::ready(())
    });
    app.on_shutdown::<Config, _, _>(|_| std::future::pending::<()>()); // never completes
    let e = Arc::clone(&events);
    app.on_shutdown::<Shared, _, _>(move |_| {
        e.lock().unwrap().push("Shared".into());
        std::future::ready(())
    });
    let running = app.build().await.unwrap();
    assert!(entries(&events).is_empty(), "no hook runs before close");

    running.close().await;
    assert_eq!(
        entries(&events),
        ["Shared", "Secret"],
        "reverse order; the stuck Config hook is abandoned"
    );
    running.close().await;
    assert_eq!(
        entries(&events).len(),
        2,
        "close is idempotent: hooks run once"
    );
}

#[tokio::test]
async fn on_shutdown_requires_a_local_provider() {
    let mut app = App::new();
    app.register(Module::new("m").on_shutdown::<Secret, _, _>(|_| async {}))
        .unwrap();
    assert_eq!(run_err(app).await.code(), "SWK-E015");
}

#[tokio::test]
async fn plugin_is_scoped_to_its_container_by_default() {
    let plugin = Plugin::new("telemetry", "0.1.0").provide(Secret("from-plugin"));
    let a = Module::new("a")
        .prefix("/a")
        .register(plugin)
        .get("/", show_secret);
    let b = Module::new("b").prefix("/b").get("/", show_secret);
    let mut app = App::new();
    app.register(a).unwrap();
    app.register(b).unwrap();
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E006");
    assert!(
        err.detail().contains("GET /b") && !err.detail().contains("GET /a"),
        "{}",
        err.detail()
    );
}

#[tokio::test]
async fn global_plugin_is_visible_everywhere_and_describes_itself() {
    let plugin = Plugin::new("telemetry", "0.1.0")
        .requires::<Config>()
        .provide(Secret("from-plugin"))
        .prefix("/_plugin")
        .get("/ping", show_secret)
        .global();
    let nested = Module::new("a")
        .prefix("/a")
        .register(plugin)
        .get("/", show_secret);
    let mut app = App::new();
    app.provide(Config("c")).unwrap();
    app.register(nested).unwrap();
    app.register(Module::new("b").prefix("/b").get("/", show_secret))
        .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    for path in ["/a", "/b", "/_plugin/ping"] {
        assert_eq!(
            client.get(path).send().await.unwrap().text(),
            "from-plugin",
            "{path}"
        );
    }
    let info = &running.descriptor().plugins[0];
    assert_eq!(
        (
            info.id.as_str(),
            info.version.as_str(),
            info.global,
            info.module_id.as_str()
        ),
        ("telemetry", "0.1.0", true, "root")
    );
    assert!(info.requires[0].ends_with("Config") && info.provides[0].ends_with("Secret"));
    let provider = running
        .descriptor()
        .providers
        .iter()
        .find(|p| p.type_name.ends_with("Secret"))
        .unwrap();
    assert_eq!(provider.plugin.as_deref(), Some("telemetry"));
}

#[tokio::test]
async fn plugin_missing_a_required_capability_fails_before_listen() {
    let mut app = App::new();
    app.register(Plugin::new("needs-config", "1.0.0").requires::<Config>())
        .unwrap();
    let err = run_err(app).await;
    assert_eq!(err.code(), "SWK-E006");
    assert!(
        err.detail().contains("needs-config") && err.detail().contains("Config"),
        "{}",
        err.detail()
    );
}

#[tokio::test]
async fn requirement_keys_use_stable_labels() {
    assert!(Requirement::of::<Config>().label().ends_with("Config"));
}
