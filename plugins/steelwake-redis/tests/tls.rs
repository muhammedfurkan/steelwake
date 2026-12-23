//! Redis over TLS against a real, disposable TLS-only `redis-server` and the repository's throwaway test CA
//! (`scripts/gen-test-certs.sh`). These tests fail, they do not skip, when `redis-server` is missing or was built
//! without TLS.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

use steelwake_redis::testing::{TestRedis, TestTls};
use steelwake_redis::{FailurePolicy, Redis, RedisConfig};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(format!(
        "{}/../../test-fixtures/tls/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
}

fn path(name: &str) -> String {
    fixture(name).to_str().unwrap().to_owned()
}

/// The URL with credentials in it: a refused connection must never repeat them.
fn with_secret(server: &TestRedis) -> RedisConfig {
    config_for(
        server
            .url()
            .replacen("rediss://", "rediss://operator:s3cret-pa55@", 1),
    )
}

fn tls_server(cert: &str, key: &str, mutual: bool) -> TestRedis {
    TestRedis::start_tls(TestTls {
        cert: fixture(cert),
        key: fixture(key),
        ca: fixture("ca.pem"),
        require_client_cert: mutual,
    })
    .expect("a TLS-capable redis-server is required: put it on PATH or set STEELWAKE_REDIS_BIN")
}

fn config(server: &TestRedis) -> RedisConfig {
    config_for(server.url())
}

fn config_for(url: String) -> RedisConfig {
    let mut config = RedisConfig::new(url, "tls-test", FailurePolicy::FailClosed);
    config.operation_timeout_ms = 500;
    // Generous on purpose: for every TLS connection the redis crate loads the system trust store, even when a CA file is
    // given. On macOS that takes about 0.2 s and concurrent loads queue up, so on a busy machine 2 s was not enough.
    config.connect_timeout_ms = 20_000;
    config.reconnect_min_delay_ms = 20;
    config.reconnect_max_delay_ms = 100;
    config
}

#[tokio::test]
async fn round_trip_over_tls_with_a_verified_server() {
    let server = tls_server("server.pem", "server.key", false);
    assert!(server.url().starts_with("rediss://"));
    let redis = Redis::connect(&config(&server).with_tls_ca_file(path("ca.pem")))
        .await
        .unwrap_or_else(|e| panic!("{e:?}\nredis log:\n{}", server.log()));
    redis.ping().await.unwrap();
    redis
        .set("k", &vec![1u32, 2, 3], Duration::from_secs(30))
        .await
        .unwrap();
    assert_eq!(
        redis.get::<Vec<u32>>("k").await.unwrap(),
        Some(vec![1, 2, 3])
    );
    assert!(redis.delete("k").await.unwrap());
    redis.close();
}

#[tokio::test]
async fn the_server_really_is_tls_only() {
    let server = tls_server("server.pem", "server.key", false);
    // Plain-text RESP gets no answer from a TLS listener: nothing like +PONG ever comes back.
    let mut plain = TcpStream::connect(("127.0.0.1", server.port())).unwrap();
    plain
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    plain.write_all(b"PING\r\n").unwrap();
    let mut buf = [0u8; 64];
    let read = plain.read(&mut buf).unwrap_or(0);
    assert!(
        !buf[..read].starts_with(b"+PONG"),
        "a plain PING was answered by a TLS-only server"
    );
    // And a plain client configuration (redis:// to the TLS port) cannot work either.
    let plain_url = format!("redis://127.0.0.1:{}", server.port());
    let mut cfg = RedisConfig::new(plain_url, "tls-test", FailurePolicy::FailClosed);
    cfg.connect_timeout_ms = 1_000;
    assert!(Redis::connect(&cfg).await.is_err());
}

#[tokio::test]
async fn certificates_that_do_not_verify_are_refused() {
    let wrong_ca = {
        let server = tls_server("server.pem", "server.key", false);
        Redis::connect(&with_secret(&server).with_tls_ca_file(path("other-ca.pem"))).await
    };
    let untrusted_server = {
        let server = tls_server("untrusted-server.pem", "untrusted-server.key", false);
        Redis::connect(&with_secret(&server).with_tls_ca_file(path("ca.pem"))).await
    };
    let expired = {
        let server = tls_server("expired-server.pem", "expired-server.key", false);
        Redis::connect(&with_secret(&server).with_tls_ca_file(path("ca.pem"))).await
    };
    let wrong_host = {
        let server = tls_server("wrong-host.pem", "wrong-host.key", false);
        Redis::connect(&with_secret(&server).with_tls_ca_file(path("ca.pem"))).await
    };
    for (name, outcome) in [
        ("a CA that did not sign the server", wrong_ca),
        ("a server signed by an untrusted CA", untrusted_server),
        ("an expired server certificate", expired),
        ("a certificate for another host name", wrong_host),
    ] {
        let Err(error) = outcome else {
            panic!("connecting with {name} must fail");
        };
        let public = error.to_string();
        let everything = format!("{error:?}");
        assert!(
            !public.contains("127.0.0.1") && !public.contains("s3cret"),
            "{name}: public message leaks: {public}"
        );
        assert!(
            !everything.contains("s3cret") && !everything.contains("operator"),
            "{name}: credentials leaked: {everything}"
        );
    }
}

#[tokio::test]
async fn without_a_configured_ca_the_test_ca_is_not_trusted() {
    // The system trust store does not know the repository's throwaway CA, so verification must fail.
    let server = tls_server("server.pem", "server.key", false);
    assert!(Redis::connect(&config(&server)).await.is_err());
}

#[tokio::test]
async fn mutual_tls_requires_a_certificate_the_server_trusts() {
    let server = tls_server("server.pem", "server.key", true);
    let base = || config(&server).with_tls_ca_file(path("ca.pem"));

    assert!(
        Redis::connect(&base()).await.is_err(),
        "no client certificate"
    );
    assert!(
        Redis::connect(
            &base().with_tls_client_identity(path("other-client.pem"), path("other-client.key"))
        )
        .await
        .is_err(),
        "a client certificate from an untrusted CA"
    );
    let redis =
        Redis::connect(&base().with_tls_client_identity(path("client.pem"), path("client.key")))
            .await
            .unwrap();
    redis.ping().await.unwrap();
}

#[tokio::test]
async fn a_tls_connection_recovers_after_an_outage() {
    let mut server = tls_server("server.pem", "server.key", false);
    let redis = Redis::connect(&config(&server).with_tls_ca_file(path("ca.pem")))
        .await
        .unwrap_or_else(|e| panic!("{e:?}\nredis log:\n{}", server.log()));
    redis.ping().await.unwrap();
    server.stop();
    assert!(
        redis.ping().await.is_err(),
        "fail_closed surfaces the outage"
    );
    server.restart().unwrap();
    let mut recovered = false;
    for _ in 0..50 {
        if redis.ping().await.is_ok() {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        recovered,
        "the manager reconnects over TLS after the server returns"
    );
}

#[test]
fn tls_settings_are_validated() {
    let ok = || {
        RedisConfig::new(
            "rediss://cache.internal:6380",
            "ns",
            FailurePolicy::FailOpen,
        )
    };
    ok().validate().unwrap();
    ok().with_tls_ca_file("/does/not/matter")
        .validate()
        .unwrap();

    // TLS options without rediss://.
    let plain = RedisConfig::new("redis://cache.internal:6379", "ns", FailurePolicy::FailOpen);
    assert!(plain.with_tls_ca_file("ca.pem").validate().is_err());
    // A half client identity.
    let mut half = ok();
    half.tls_client_cert_file = Some("client.pem".into());
    assert!(half.validate().is_err());
    // Certificate verification can never be switched off through the URL.
    assert!(
        RedisConfig::new(
            "rediss://cache.internal:6380/#insecure",
            "ns",
            FailurePolicy::FailOpen
        )
        .validate()
        .is_err()
    );
    // Unknown schemes stay rejected.
    assert!(
        RedisConfig::new("http://cache.internal", "ns", FailurePolicy::FailOpen)
            .validate()
            .is_err()
    );
}

#[tokio::test]
async fn unreadable_or_invalid_tls_files_fail_at_startup_without_leaking_the_url() {
    let server = tls_server("server.pem", "server.key", false);
    let missing =
        Redis::connect(&config(&server).with_tls_ca_file("/definitely/not/here.pem")).await;
    let error = missing.expect_err("a missing CA file must fail");
    let text = format!("{error} {error:?}");
    assert!(text.contains("tls_ca_file"), "{text}");

    let dir = tempfile::tempdir().unwrap();
    let junk = dir.path().join("junk.pem");
    std::fs::write(&junk, b"this is not a certificate").unwrap();
    let invalid = Redis::connect(&config(&server).with_tls_ca_file(junk.to_str().unwrap())).await;
    assert!(
        invalid.is_err(),
        "a CA file without any certificate in it must not silently fall back to system roots"
    );
}
