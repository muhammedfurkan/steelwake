//! Against a real, disposable Redis (see `steelwake_redis::testing`). These tests fail, they do not
//! skip, when `redis-server` is missing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use steelwake_core::{App, AppError, Service};
use steelwake_redis::testing::TestRedis;
use steelwake_redis::{FailurePolicy, Redis, RedisConfig, install};
use steelwake_testing::TestClient;

fn server() -> TestRedis {
    TestRedis::start()
        .expect("a local Redis is required: put redis-server on PATH or set STEELWAKE_REDIS_BIN")
}

fn config(server: &TestRedis, namespace: &str, policy: FailurePolicy) -> RedisConfig {
    let mut config = RedisConfig::new(server.url(), namespace, policy);
    config.operation_timeout_ms = 300;
    config.reconnect_min_delay_ms = 20;
    config.reconnect_max_delay_ms = 100;
    config
}

async fn connect(server: &TestRedis, namespace: &str, policy: FailurePolicy) -> Redis {
    Redis::connect(&config(server, namespace, policy))
        .await
        .unwrap()
}

/// A plain client the tests use to look at the server behind the plugin's back.
async fn admin(server: &TestRedis) -> redis::aio::MultiplexedConnection {
    redis::Client::open(server.url())
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap()
}

async fn connected_clients(admin: &mut redis::aio::MultiplexedConnection) -> u64 {
    let info: String = redis::cmd("INFO")
        .arg("clients")
        .query_async(admin)
        .await
        .unwrap();
    info.lines()
        .find_map(|l| l.strip_prefix("connected_clients:"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

async fn eventually<F, Fut>(what: &str, deadline: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    while !check().await {
        assert!(
            started.elapsed() < deadline,
            "timed out waiting for: {what}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = format!("{error} | {error:?}");
    let mut source = error.source();
    while let Some(s) = source {
        text.push_str(&format!(" | {s} | {s:?}"));
        source = s.source();
    }
    text
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Profile {
    id: u32,
    name: String,
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of invalid configurations checked in a single loop; splitting it would scatter the table"
)]
fn configuration_is_validated_field_by_field_without_echoing_values() {
    type Tweak = Box<dyn Fn(&mut RedisConfig)>;

    const CANARY: &str = "CANARY-pw-55ef";
    let mut good = RedisConfig::new(
        format!("redis://:{CANARY}@cache.internal:6379/0"),
        "app",
        FailurePolicy::FailOpen,
    );
    good.allow_plaintext = true; // a password over plain redis:// to another host needs the explicit opt-in
    assert!(good.validate().is_ok());
    assert!(
        !format!("{good:?}").contains(CANARY),
        "Debug must redact the URL"
    );
    assert!(!serde_json::to_string(&good.url).unwrap().contains(CANARY));

    let cases: Vec<(&str, Tweak)> = vec![
        (
            "redis.url",
            Box::new(|c| c.url = steelwake_core::Secret::new("http://x".into())),
        ),
        (
            "redis.url",
            Box::new(|c| {
                c.url = steelwake_core::Secret::new(format!("redis://:{CANARY}@host:notaport/0"));
            }),
        ),
        (
            "redis.url",
            Box::new(|c| c.url = steelwake_core::Secret::new("http://h:6379".into())),
        ),
        ("redis.namespace", Box::new(|c| c.namespace = String::new())),
        ("redis.namespace", Box::new(|c| c.namespace = "a:b".into())),
        ("redis.namespace", Box::new(|c| c.namespace = "a*".into())),
        ("redis.namespace", Box::new(|c| c.namespace = "a[b]".into())),
        ("redis.namespace", Box::new(|c| c.namespace = "a b".into())),
        (
            "redis.namespace",
            Box::new(|c| c.namespace = "x".repeat(65)),
        ),
        ("redis.default_ttl_ms", Box::new(|c| c.default_ttl_ms = 0)),
        (
            "redis.default_ttl_ms",
            Box::new(|c| c.default_ttl_ms = 31 * 24 * 3_600_000),
        ),
        (
            "redis.operation_timeout_ms",
            Box::new(|c| c.operation_timeout_ms = 0),
        ),
        (
            "redis.connect_timeout_ms",
            Box::new(|c| c.connect_timeout_ms = 99_999_999),
        ),
        (
            "redis.reconnect_min_delay_ms",
            Box::new(|c| {
                c.reconnect_min_delay_ms = 500;
                c.reconnect_max_delay_ms = 100;
            }),
        ),
        (
            "redis.reconnect_retries",
            Box::new(|c| c.reconnect_retries = 21),
        ),
        ("redis.max_value_bytes", Box::new(|c| c.max_value_bytes = 0)),
    ];
    for (path, tweak) in cases {
        let mut config = RedisConfig::new(
            format!("redis://:{CANARY}@h:6379/0"),
            "app",
            FailurePolicy::FailClosed,
        );
        config.allow_plaintext = true;
        tweak(&mut config);
        let error = config.validate().unwrap_err();
        assert_eq!(error.code(), "SWK-E004", "{path}");
        assert!(
            error.issues().iter().any(|i| i.path == path),
            "{path}: {:?}",
            error.issues()
        );
        assert!(
            !chain(&error).contains(CANARY),
            "{path}: the URL leaked into the error"
        );
    }

    // The failure policy has no default: leaving it out is an error, not a silent choice.
    let missing: Result<RedisConfig, _> =
        serde_json::from_str(r#"{"url":"redis://h/0","namespace":"app"}"#);
    assert!(missing.unwrap_err().to_string().contains("failure_policy"));
    let unknown: Result<RedisConfig, _> = serde_json::from_str(
        r#"{"url":"redis://h/0","namespace":"app","failure_policy":"fail_open","ttl":3}"#,
    );
    assert!(unknown.is_err());
    let ok: RedisConfig = serde_json::from_str(
        r#"{"url":"redis://h/0","namespace":"app","failure_policy":"fail_closed"}"#,
    )
    .unwrap();
    assert_eq!(
        (
            ok.failure_policy,
            ok.default_ttl_ms,
            ok.operation_timeout_ms
        ),
        (FailurePolicy::FailClosed, 300_000, 500)
    );
    let bad_policy: Result<RedisConfig, _> =
        serde_json::from_str(r#"{"url":"redis://h/0","namespace":"app","failure_policy":"maybe"}"#);
    assert!(bad_policy.is_err());
}

#[tokio::test]
async fn an_unreachable_redis_fails_fast_with_a_safe_message() {
    const CANARY: &str = "CANARY-pw-12ab";
    let started = Instant::now();
    let mut config = RedisConfig::new(
        format!("redis://:{CANARY}@127.0.0.1:1/0"),
        "app",
        FailurePolicy::FailClosed,
    );
    config.connect_timeout_ms = 1500;
    let error = Redis::connect(&config).await.unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(error.code(), "SWK-E009");
    assert!(
        !chain(&error).contains(CANARY),
        "the password leaked: {}",
        chain(&error)
    );
}

#[tokio::test]
async fn values_expire_by_ttl_and_every_write_has_one() {
    let server = server();
    let mut admin = admin(&server).await;
    let cache = connect(&server, "ttl", FailurePolicy::FailClosed).await;

    cache
        .set_bytes("short", b"v", Duration::from_millis(300))
        .await
        .unwrap();
    assert_eq!(cache.get_bytes("short").await.unwrap(), Some(b"v".to_vec()));
    let left = cache.ttl("short").await.unwrap().unwrap();
    assert!(
        left > Duration::ZERO && left <= Duration::from_millis(300),
        "{left:?}"
    );
    // The server stores it under the namespace prefix, with a server-side expiry.
    let server_ttl: i64 = redis::cmd("PTTL")
        .arg("ttl:short")
        .query_async(&mut admin)
        .await
        .unwrap();
    assert!((1..=300).contains(&server_ttl), "{server_ttl}");
    eventually("the key to expire", Duration::from_secs(5), || async {
        cache.get_bytes("short").await.unwrap().is_none()
    })
    .await;
    assert_eq!(cache.ttl("short").await.unwrap(), None);

    // The default TTL applies to `set_default`; nothing is ever stored without an expiry.
    cache.set_default("defaulted", &1u32).await.unwrap();
    let left = cache.ttl("defaulted").await.unwrap().unwrap();
    assert!(
        left > Duration::from_secs(290) && left <= Duration::from_secs(300),
        "{left:?}"
    );
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("*")
        .query_async(&mut admin)
        .await
        .unwrap();
    for key in keys {
        let ttl: i64 = redis::cmd("PTTL")
            .arg(&key)
            .query_async(&mut admin)
            .await
            .unwrap();
        assert!(ttl > 0, "{key} has no expiry");
    }

    // Bounds: zero, absurd TTL, oversize value and bad keys are caller errors (400), never sent to Redis.
    for ttl in [
        Duration::ZERO,
        Duration::from_micros(10),
        Duration::from_secs(31 * 86_400),
    ] {
        let error = cache.set_bytes("k", b"v", ttl).await.unwrap_err();
        assert_eq!(error.status().as_u16(), 400, "{ttl:?}");
    }
    let big = vec![0u8; 1024 * 1024 + 1];
    assert_eq!(
        cache
            .set_bytes("big", &big, Duration::from_secs(5))
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        400
    );
    for key in ["", "a\nb", "a\0b", &"k".repeat(513)] {
        assert_eq!(
            cache.get_bytes(key).await.unwrap_err().status().as_u16(),
            400,
            "{key:?}"
        );
    }
    let exact = vec![1u8; 1024 * 1024];
    cache
        .set_bytes("exact", &exact, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        cache.get_bytes("exact").await.unwrap().unwrap().len(),
        exact.len()
    );
    // Binary values and unusual (but valid) keys round-trip untouched.
    cache
        .set_bytes("klé:ü*?[x]", &[0, 255, 10, 13], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        cache.get_bytes("klé:ü*?[x]").await.unwrap(),
        Some(vec![0, 255, 10, 13])
    );
}

#[tokio::test]
async fn namespaces_are_isolated_including_clear() {
    let server = server();
    let mut admin = admin(&server).await;
    let alpha = connect(&server, "alpha", FailurePolicy::FailClosed).await;
    let beta = connect(&server, "beta", FailurePolicy::FailClosed).await;
    let ttl = Duration::from_secs(60);

    alpha.set_bytes("k", b"from-alpha", ttl).await.unwrap();
    beta.set_bytes("k", b"from-beta", ttl).await.unwrap();
    assert_eq!(
        alpha.get_bytes("k").await.unwrap(),
        Some(b"from-alpha".to_vec())
    );
    assert_eq!(
        beta.get_bytes("k").await.unwrap(),
        Some(b"from-beta".to_vec())
    );
    assert!(alpha.delete("k").await.unwrap());
    assert_eq!(alpha.get_bytes("k").await.unwrap(), None);
    assert_eq!(
        beta.get_bytes("k").await.unwrap(),
        Some(b"from-beta".to_vec()),
        "deleting in one namespace must not touch the other"
    );
    assert!(!alpha.delete("k").await.unwrap(), "already gone");

    // Look-alike neighbours that a naive `alpha*` pattern would delete.
    for (key, value) in [
        ("alphabet:k", "neighbour"),
        ("alpha-2:k", "dash"),
        ("alpha", "bare"),
        ("Alpha:k", "case"),
    ] {
        let _: () = redis::cmd("SET")
            .arg(key)
            .arg(value)
            .arg("EX")
            .arg(60)
            .query_async(&mut admin)
            .await
            .unwrap();
    }
    // Enough keys for several SCAN rounds, including ones with glob characters in the key part.
    for i in 0..1200 {
        alpha
            .set_bytes(&format!("bulk:{i}"), b"x", ttl)
            .await
            .unwrap();
    }
    alpha.set_bytes("glob*?[a]\\", b"x", ttl).await.unwrap();
    beta.set_bytes("bulk:1", b"keep", ttl).await.unwrap();

    let removed = alpha.clear_namespace().await.unwrap();
    assert_eq!(removed, 1201, "exactly alpha's keys");
    assert_eq!(alpha.get_bytes("bulk:7").await.unwrap(), None);
    assert_eq!(alpha.get_bytes("glob*?[a]\\").await.unwrap(), None);
    assert_eq!(
        beta.get_bytes("k").await.unwrap(),
        Some(b"from-beta".to_vec())
    );
    assert_eq!(
        beta.get_bytes("bulk:1").await.unwrap(),
        Some(b"keep".to_vec())
    );
    for key in ["alphabet:k", "alpha-2:k", "alpha", "Alpha:k"] {
        let exists: bool = redis::cmd("EXISTS")
            .arg(key)
            .query_async(&mut admin)
            .await
            .unwrap();
        assert!(exists, "{key} belongs to nobody here and must survive");
    }
    assert_eq!(alpha.clear_namespace().await.unwrap(), 0);
}

#[tokio::test]
async fn typed_values_misses_and_get_or_set() {
    let server = server();
    let mut admin = admin(&server).await;
    let cache = connect(&server, "typed", FailurePolicy::FailClosed).await;
    let ttl = Duration::from_secs(30);
    let ann = Profile {
        id: 7,
        name: "Ann".into(),
    };

    assert_eq!(
        cache.get::<Profile>("p:7").await.unwrap(),
        None,
        "a miss is Ok(None)"
    );
    cache.set("p:7", &ann, ttl).await.unwrap();
    assert_eq!(cache.get::<Profile>("p:7").await.unwrap(), Some(ann));

    // A value written by an older/newer build that no longer deserialises is a miss and is removed.
    let _: () = redis::cmd("SET")
        .arg("typed:p:8")
        .arg("{\"id\":\"not a number\"}")
        .arg("EX")
        .arg(30)
        .query_async(&mut admin)
        .await
        .unwrap();
    assert_eq!(cache.get::<Profile>("p:8").await.unwrap(), None);
    let exists: bool = redis::cmd("EXISTS")
        .arg("typed:p:8")
        .query_async(&mut admin)
        .await
        .unwrap();
    assert!(!exists, "the unreadable entry was dropped");

    // get_or_set: the loader runs once, then the cache answers.
    let calls = std::sync::atomic::AtomicU32::new(0);
    let load = || async {
        calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Profile {
            id: 9,
            name: "Bo".into(),
        })
    };
    let first = cache.get_or_set("p:9", ttl, load).await.unwrap();
    let second = cache.get_or_set("p:9", ttl, load).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // A loader error is returned as is and nothing is cached.
    let error = cache
        .get_or_set::<Profile, _, _>("p:10", ttl, || async {
            Err(AppError::not_found("no such profile"))
        })
        .await
        .unwrap_err();
    assert_eq!(error.status().as_u16(), 404);
    assert_eq!(cache.get::<Profile>("p:10").await.unwrap(), None);
}

#[tokio::test]
async fn fail_closed_fails_fast_during_an_outage_and_reconnects_by_itself() {
    let mut server = server();
    let cache = connect(&server, "closed", FailurePolicy::FailClosed).await;
    cache
        .set_bytes("k", b"v", Duration::from_secs(60))
        .await
        .unwrap();
    cache.ping().await.unwrap();

    server.stop();
    // Every call is bounded by the operation timeout (300 ms) even while it is reconnecting.
    for _ in 0..3 {
        let started = Instant::now();
        let error = cache.get_bytes("k").await.unwrap_err();
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "took {:?}",
            started.elapsed()
        );
        assert!(
            matches!(error.status().as_u16(), 503 | 504),
            "an outage is 503/504, got {}",
            error.status()
        );
        assert!(
            !chain(&error).contains("127.0.0.1:"),
            "the address stays internal"
        );
    }
    assert!(
        cache
            .set_bytes("k", b"v", Duration::from_secs(60))
            .await
            .is_err()
    );
    assert!(cache.delete("k").await.is_err());
    assert!(cache.ping().await.is_err());
    assert!(cache.clear_namespace().await.is_err());

    server.restart().unwrap();
    // No manual intervention: the same handle works again (the dataset is empty after the restart).
    eventually(
        "the handle to reconnect",
        Duration::from_secs(10),
        || async { cache.ping().await.is_ok() },
    )
    .await;
    assert_eq!(cache.get_bytes("k").await.unwrap(), None);
    cache
        .set_bytes("k", b"again", Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(cache.get_bytes("k").await.unwrap(), Some(b"again".to_vec()));
}

#[tokio::test]
async fn strict_writes_report_a_failed_redis_even_under_fail_open() {
    let mut server = server();
    let cache = connect(&server, "strict", FailurePolicy::FailOpen).await;
    let ttl = Duration::from_secs(60);

    // While Redis is up the strict calls behave like the plain ones.
    cache
        .set_strict(
            "k",
            &Profile {
                id: 1,
                name: "A".into(),
            },
            ttl,
        )
        .await
        .unwrap();
    cache.set_bytes_strict("raw", b"v", ttl).await.unwrap();
    assert!(cache.delete_strict("k").await.unwrap());
    assert!(!cache.delete_strict("k").await.unwrap());
    // Argument errors are errors on every path.
    assert!(cache.delete_strict("").await.is_err());

    server.stop();
    // The plain calls hide the outage (fail-open)...
    assert!(!cache.delete("raw").await.unwrap());
    cache.set_bytes("raw", b"v", ttl).await.unwrap();
    // ...the strict ones do not: a cached authorisation entry must not outlive a revocation unnoticed.
    let error = cache.delete_strict("raw").await.unwrap_err();
    assert!(error.status().as_u16() >= 500, "{error:?}");
    assert!(cache.set_bytes_strict("raw", b"v", ttl).await.is_err());
    assert!(
        cache
            .set_strict(
                "k",
                &Profile {
                    id: 2,
                    name: "B".into()
                },
                ttl
            )
            .await
            .is_err()
    );
    server.restart().unwrap();
}

#[test]
fn a_password_over_plain_redis_to_another_host_is_refused_unless_opted_in() {
    const CANARY: &str = "CANARY-pw-91cd";
    let make = |url: String| RedisConfig::new(url, "ns", FailurePolicy::FailClosed);
    for refused in [
        format!("redis://:{CANARY}@cache.internal:6379"),
        format!("redis://user:{CANARY}@10.0.0.5:6379/1"),
        format!("redis://:{CANARY}@localhost.example.com:6379"),
    ] {
        let error = make(refused.clone()).validate().unwrap_err();
        assert!(
            error.issues().iter().any(|i| i.path == "redis.url"),
            "{refused}: {:?}",
            error.issues()
        );
        assert!(!chain(&error).contains(CANARY), "{refused}");
        let mut opted_in = make(refused.clone());
        opted_in.allow_plaintext = true;
        opted_in.validate().unwrap();
    }
    for allowed in [
        format!("redis://:{CANARY}@127.0.0.1:6379"),
        format!("redis://:{CANARY}@localhost:6379"),
        format!("redis://:{CANARY}@[::1]:6379"),
        format!("redis://:{CANARY}@127.0.0.2:6379"),
        "redis://cache.internal:6379".to_owned(), // no credentials to protect
        format!("rediss://:{CANARY}@cache.internal:6380"),
        format!("unix:///run/redis.sock?pass={CANARY}"),
    ] {
        make(allowed.clone())
            .validate()
            .unwrap_or_else(|e| panic!("{allowed}: {:?}", e.issues()));
    }
}

#[tokio::test]
async fn fail_open_treats_the_cache_as_absent_during_an_outage() {
    let mut server = server();
    let cache = connect(&server, "open", FailurePolicy::FailOpen).await;
    let ttl = Duration::from_secs(60);
    cache
        .set(
            "p",
            &Profile {
                id: 1,
                name: "A".into(),
            },
            ttl,
        )
        .await
        .unwrap();

    server.stop();
    let started = Instant::now();
    assert_eq!(
        cache.get::<Profile>("p").await.unwrap(),
        None,
        "a read is a miss"
    );
    cache
        .set(
            "p",
            &Profile {
                id: 2,
                name: "B".into(),
            },
            ttl,
        )
        .await
        .unwrap();
    assert!(!cache.delete("p").await.unwrap());
    assert_eq!(cache.ttl("p").await.unwrap(), None);
    // The loader still produces the answer; the broken cache does not hide it.
    let value = cache
        .get_or_set("p", ttl, || async {
            Ok(Profile {
                id: 3,
                name: "C".into(),
            })
        })
        .await
        .unwrap();
    assert_eq!(value.id, 3);
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "fail-open must not become fail-slow: {:?}",
        started.elapsed()
    );
    // A health check and maintenance never lie: they report the failure.
    assert!(cache.ping().await.is_err());
    assert!(cache.clear_namespace().await.is_err());
    // Caller mistakes are still errors: fail-open only forgives Redis failing.
    assert_eq!(
        cache
            .set_bytes("k", b"v", Duration::ZERO)
            .await
            .unwrap_err()
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        cache.get_bytes("").await.unwrap_err().status().as_u16(),
        400
    );

    server.restart().unwrap();
    eventually(
        "the handle to reconnect",
        Duration::from_secs(10),
        || async { cache.ping().await.is_ok() },
    )
    .await;
    cache
        .set(
            "p",
            &Profile {
                id: 4,
                name: "D".into(),
            },
            ttl,
        )
        .await
        .unwrap();
    assert_eq!(cache.get::<Profile>("p").await.unwrap().unwrap().id, 4);
}

#[tokio::test]
async fn a_stalled_server_hits_the_operation_timeout_and_the_handle_recovers() {
    let server = server();
    let mut admin = admin(&server).await;
    let closed = connect(&server, "stall-closed", FailurePolicy::FailClosed).await;
    let open = connect(&server, "stall-open", FailurePolicy::FailOpen).await;
    closed
        .set_bytes("k", b"v", Duration::from_secs(60))
        .await
        .unwrap();

    // The server stops answering clients for 1.5 s (CLIENT PAUSE), but the TCP connection stays up.
    let _: () = redis::cmd("CLIENT")
        .arg("PAUSE")
        .arg(1500)
        .arg("ALL")
        .query_async(&mut admin)
        .await
        .unwrap();
    let started = Instant::now();
    let error = closed.get_bytes("k").await.unwrap_err();
    let elapsed = started.elapsed();
    assert_eq!(
        error.status().as_u16(),
        504,
        "a stalled Redis is a timeout, not a hang"
    );
    assert!(
        elapsed >= Duration::from_millis(250) && elapsed < Duration::from_millis(1200),
        "bounded by the 300 ms operation timeout, took {elapsed:?}"
    );
    let started = Instant::now();
    assert_eq!(
        open.get_bytes("k").await.unwrap(),
        None,
        "fail-open: a timeout is a miss"
    );
    assert!(started.elapsed() < Duration::from_millis(1200));

    // The pause ends by itself (ALL also freezes the admin connection, so there is no UNPAUSE to send).
    eventually(
        "the handle to answer again",
        Duration::from_secs(10),
        || async { closed.get_bytes("k").await.is_ok() },
    )
    .await;
    assert_eq!(closed.get_bytes("k").await.unwrap(), Some(b"v".to_vec()));
}

#[tokio::test]
async fn blocking_commands_run_on_a_separate_connection() {
    let server = server();
    let mut admin = admin(&server).await;
    let cache = connect(&server, "block", FailurePolicy::FailClosed).await;

    let mut dedicated = cache.dedicated().await.unwrap();
    let queue = format!("{}jobs", cache.prefix());
    let waiter = tokio::spawn({
        let queue = queue.clone();
        async move {
            redis::cmd("BLPOP")
                .arg(queue)
                .arg(5)
                .query_async::<Option<(String, String)>>(&mut dedicated)
                .await
        }
    });
    // Wait until the server really has a client blocked.
    eventually("a blocked client", Duration::from_secs(5), || {
        let mut admin = admin.clone();
        async move {
            let info: String = redis::cmd("INFO")
                .arg("clients")
                .query_async(&mut admin)
                .await
                .unwrap();
            info.lines().any(|l| l.trim() == "blocked_clients:1")
        }
    })
    .await;

    // Meanwhile the shared connection is not stuck behind it.
    let started = Instant::now();
    for i in 0..20 {
        cache
            .set_bytes(&format!("k{i}"), b"v", Duration::from_secs(30))
            .await
            .unwrap();
        assert!(cache.get_bytes(&format!("k{i}")).await.unwrap().is_some());
    }
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cache calls were delayed by a blocking command: {:?}",
        started.elapsed()
    );

    let _: i64 = redis::cmd("RPUSH")
        .arg(&queue)
        .arg("job-1")
        .query_async(&mut admin)
        .await
        .unwrap();
    let popped = waiter.await.unwrap().unwrap();
    assert_eq!(popped, Some((queue, "job-1".to_owned())));
}

#[tokio::test]
async fn close_and_dropping_release_every_server_side_connection() {
    let server = server();
    let mut admin = admin(&server).await;
    let baseline = connected_clients(&mut admin).await; // just the admin connection

    let cache = connect(&server, "closing", FailurePolicy::FailClosed).await;
    let dedicated = cache.dedicated().await.unwrap();
    assert!(connected_clients(&mut admin).await >= baseline + 2);

    drop(dedicated);
    cache.close();
    cache.close(); // idempotent
    let started = Instant::now();
    loop {
        if connected_clients(&mut admin).await == baseline {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "connections stayed open after close"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A closed handle answers immediately instead of hanging, and the policy still decides what that means.
    let started = Instant::now();
    assert_eq!(
        cache.get_bytes("k").await.unwrap_err().status().as_u16(),
        503
    );
    assert!(started.elapsed() < Duration::from_millis(200));
    drop(cache);
    assert_eq!(connected_clients(&mut admin).await, baseline);
}

#[tokio::test]
async fn install_connects_at_build_serves_requests_and_releases_at_close() {
    let server = server();
    let mut admin = admin(&server).await;
    let baseline = connected_clients(&mut admin).await;

    let mut app = App::new();
    install(&mut app, config(&server, "http", FailurePolicy::FailClosed)).unwrap();
    app.get("/hit", |cache: Service<Redis>| async move {
        let n: u32 = cache
            .get_or_set("n", Duration::from_secs(30), || async { Ok(41u32) })
            .await?;
        Ok::<_, AppError>(format!("n={n}"))
    })
    .unwrap();
    let running = app.build().await.unwrap();
    assert!(
        connected_clients(&mut admin).await > baseline,
        "connected during build"
    );
    let client = TestClient::new(&running);
    for _ in 0..2 {
        let response = client.get("/hit").send().await.unwrap();
        assert_eq!(response.status().as_u16(), 200);
        assert_eq!(response.text(), "n=41");
    }

    // Redis going away is a 503 for the request, not a hang or a panic.
    let mut server = server;
    server.stop();
    let response = client.get("/hit").send().await.unwrap();
    assert!(
        matches!(response.status().as_u16(), 503 | 504),
        "{}",
        response.status()
    );
    server.restart().unwrap();

    running.close().await;
    let mut admin = self::admin(&server).await;
    let baseline = connected_clients(&mut admin).await;
    drop(running);
    drop(client);
    eventually("connections to be released", Duration::from_secs(5), || {
        let mut admin = admin.clone();
        async move { connected_clients(&mut admin).await <= baseline }
    })
    .await;

    // A second registration of the same provider, and an invalid config, are refused before anything connects.
    let mut app = App::new();
    install(&mut app, config(&server, "x", FailurePolicy::FailOpen)).unwrap();
    assert!(install(&mut app, config(&server, "y", FailurePolicy::FailOpen)).is_err());
    let mut app = App::new();
    let mut bad = config(&server, "x", FailurePolicy::FailOpen);
    bad.namespace = "a:b".into();
    assert_eq!(
        install(&mut app, bad).map(|_| ()).unwrap_err().code(),
        "SWK-E004"
    );
}
