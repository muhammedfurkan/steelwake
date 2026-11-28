//! PostgreSQL over TLS against a real, disposable TLS-only server and the repository's throwaway test CA
//! (`scripts/gen-test-certs.sh`). These tests fail, they do not skip, when the server binaries are missing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)] // test code: failing loudly is the point

use std::path::PathBuf;

use sqlx::Row;
use steelwake_postgres::testing::{TestPgTls, TestPostgres};
use steelwake_postgres::{Postgres, PostgresConfig, SslMode};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(format!(
        "{}/../../test-fixtures/tls/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
}

fn path(name: &str) -> String {
    fixture(name).to_str().unwrap().to_owned()
}

fn tls_server(cert: &str, key: &str, mutual: bool) -> TestPostgres {
    TestPostgres::start_tls(&TestPgTls {
        cert: fixture(cert),
        key: fixture(key),
        ca: fixture("ca.pem"),
        require_client_cert: mutual,
    })
    .expect("a local PostgreSQL is required: put initdb/pg_ctl on PATH or set STEELWAKE_PG_BIN_DIR")
}

fn config(server: &TestPostgres) -> PostgresConfig {
    let mut config = PostgresConfig::new(server.url("postgres"));
    config.connect_timeout_ms = 5_000;
    config
}

fn verifying(server: &TestPostgres) -> PostgresConfig {
    config(server)
        .with_ssl_mode(SslMode::VerifyFull)
        .with_ssl_root_cert(path("ca.pem"))
}

#[tokio::test]
async fn verify_full_connects_and_the_session_is_really_encrypted() {
    let server = tls_server("server.pem", "server.key", false);
    let pg = Postgres::connect(&verifying(&server)).await.unwrap();
    pg.ping().await.unwrap();
    // The server's own view of this very connection.
    let row = sqlx::query("SELECT ssl, version FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
        .fetch_one(pg.pool())
        .await
        .unwrap();
    assert!(
        row.get::<bool, _>("ssl"),
        "the backend reports the connection as TLS"
    );
    assert!(row.get::<String, _>("version").starts_with("TLSv1."));
    pg.close().await;
}

#[tokio::test]
async fn a_server_that_is_tls_only_refuses_plain_connections() {
    let server = tls_server("server.pem", "server.key", false);
    let outcome = Postgres::connect(&config(&server).with_ssl_mode(SslMode::Disable)).await;
    assert!(outcome.is_err(), "pg_hba.conf has only hostssl rules");
}

#[tokio::test]
async fn certificates_that_do_not_verify_are_refused() {
    const CANARY: &str = "CANARY-pw-5c1e";
    for (name, cert, key, root) in [
        (
            "a CA that did not sign the server",
            "server.pem",
            "server.key",
            "other-ca.pem",
        ),
        (
            "a server signed by an untrusted CA",
            "untrusted-server.pem",
            "untrusted-server.key",
            "ca.pem",
        ),
        (
            "an expired server certificate",
            "expired-server.pem",
            "expired-server.key",
            "ca.pem",
        ),
        (
            "a certificate for another host name",
            "wrong-host.pem",
            "wrong-host.key",
            "ca.pem",
        ),
    ] {
        let server = tls_server(cert, key, false);
        let url = server.url("postgres").replacen(
            "steelwake_test@",
            &format!("steelwake_test:{CANARY}@"),
            1,
        );
        let config = PostgresConfig::new(url)
            .with_ssl_mode(SslMode::VerifyFull)
            .with_ssl_root_cert(path(root));
        let Err(error) = Postgres::connect(&config).await else {
            panic!("connecting with {name} must fail");
        };
        let public = error.to_string();
        let everything = format!("{error:?}");
        assert!(
            !public.contains("127.0.0.1") && !public.contains(CANARY),
            "{name}: {public}"
        );
        assert!(
            !everything.contains(CANARY),
            "{name}: the password leaked: {everything}"
        );
    }
}

#[tokio::test]
async fn verify_ca_works_with_a_matching_certificate_and_verify_full_checks_the_host_name() {
    let server = tls_server("server.pem", "server.key", false);
    let ca_only = config(&server)
        .with_ssl_mode(SslMode::VerifyCa)
        .with_ssl_root_cert(path("ca.pem"));
    let pg = Postgres::connect(&ca_only).await.unwrap();
    pg.ping().await.unwrap();
    pg.close().await;
    // (libpq's verify-ca ignores the host name; sqlx 0.8 with current rustls still reports a mismatch there, which is
    // stricter and safe. That difference is documented in ADR 0016 and deliberately not pinned by a test.)
    let other = tls_server("wrong-host.pem", "wrong-host.key", false);
    assert!(
        Postgres::connect(&verifying(&other)).await.is_err(),
        "verify-full refuses a certificate for another name"
    );
}

#[tokio::test]
async fn the_test_ca_is_not_trusted_unless_configured() {
    let server = tls_server("server.pem", "server.key", false);
    let no_root = config(&server).with_ssl_mode(SslMode::VerifyFull);
    assert!(
        Postgres::connect(&no_root).await.is_err(),
        "the system trust store does not know the test CA"
    );
}

#[tokio::test]
async fn mutual_tls_requires_a_certificate_the_server_trusts() {
    let server = tls_server("server.pem", "server.key", true);
    assert!(
        Postgres::connect(&verifying(&server)).await.is_err(),
        "no client certificate"
    );
    assert!(
        Postgres::connect(
            &verifying(&server)
                .with_ssl_client_identity(path("other-client.pem"), path("other-client.key"))
        )
        .await
        .is_err(),
        "a client certificate from an untrusted CA"
    );
    let pg = Postgres::connect(
        &verifying(&server).with_ssl_client_identity(path("client.pem"), path("client.key")),
    )
    .await
    .unwrap();
    pg.ping().await.unwrap();
    let cert: Option<String> =
        sqlx::query_scalar("SELECT client_dn FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
            .fetch_one(pg.pool())
            .await
            .unwrap();
    assert!(
        cert.unwrap_or_default().contains("steelwake-test-client"),
        "the server saw the client certificate"
    );
    pg.close().await;
}

#[test]
fn tls_settings_are_validated() {
    let url = "postgres://u:p@db.internal:5432/app";
    PostgresConfig::new(url)
        .with_ssl_mode(SslMode::VerifyFull)
        .with_ssl_root_cert("ca.pem")
        .validate()
        .unwrap();

    // A CA file only makes sense when the certificate is verified.
    assert!(
        PostgresConfig::new(url)
            .with_ssl_mode(SslMode::Require)
            .with_ssl_root_cert("ca.pem")
            .validate()
            .is_err()
    );
    assert!(
        PostgresConfig::new(url)
            .with_ssl_root_cert("ca.pem")
            .validate()
            .is_err(),
        "default mode is prefer"
    );
    // The URL's own sslmode counts.
    PostgresConfig::new(format!("{url}?sslmode=verify-full"))
        .with_ssl_root_cert("ca.pem")
        .validate()
        .unwrap();
    // A half client identity.
    let mut half = PostgresConfig::new(url).with_ssl_mode(SslMode::VerifyFull);
    half.ssl_client_key = Some("client.key".into());
    assert!(half.validate().is_err());

    // Production must verify the server unless the connection never leaves the machine.
    for local in [
        "postgres://u@127.0.0.1/app",
        "postgres://u@localhost/app",
        "postgres://u@[::1]/app",
    ] {
        let mut config = PostgresConfig::new(local);
        config.production = true;
        config.validate().unwrap_or_else(|e| panic!("{local}: {e}"));
    }
    let mut production = PostgresConfig::new(url);
    production.production = true;
    assert!(
        production.validate().is_err(),
        "prefer is not acceptable in production"
    );
    for weak in [SslMode::Disable, SslMode::Prefer, SslMode::Require] {
        let mut config = PostgresConfig::new(url).with_ssl_mode(weak);
        config.production = true;
        assert!(config.validate().is_err(), "{weak:?}");
    }
    let mut full = PostgresConfig::new(url).with_ssl_mode(SslMode::VerifyFull);
    full.production = true;
    full.validate().unwrap();
    full.ssl_root_cert = Some("private-ca.pem".into());
    full.validate().unwrap();
    // verify-ca does not check the host name: against the system trust store any host's certificate would pass, so
    // production needs it together with a private CA, or verify-full.
    let mut ca_only = PostgresConfig::new(url).with_ssl_mode(SslMode::VerifyCa);
    ca_only.production = true;
    let error = ca_only.validate().unwrap_err();
    assert!(
        error.issues().iter().any(|i| i.path == "postgres.ssl_mode"),
        "{:?}",
        error.issues()
    );
    ca_only.ssl_root_cert = Some("private-ca.pem".into());
    ca_only.validate().unwrap();
    let mut from_url = PostgresConfig::new(format!("{url}?sslmode=verify-ca"));
    from_url.production = true;
    assert!(from_url.validate().is_err());
    from_url.ssl_root_cert = Some("private-ca.pem".into());
    from_url.validate().unwrap();
    // The machine-local exemption is unchanged.
    let mut local =
        PostgresConfig::new("postgres://u@127.0.0.1/app").with_ssl_mode(SslMode::VerifyCa);
    local.production = true;
    local.validate().unwrap();
}

#[test]
fn ssl_mode_reads_from_configuration_files() {
    #[derive(serde::Deserialize)]
    struct Wrapper {
        postgres: PostgresConfig,
    }
    let parsed: Wrapper = toml::from_str(
        r#"
        [postgres]
        url = "postgres://u:p@db.internal/app"
        ssl_mode = "verify-full"
        ssl_root_cert = "/etc/ssl/db-ca.pem"
        "#,
    )
    .unwrap();
    assert_eq!(parsed.postgres.ssl_mode, Some(SslMode::VerifyFull));
    assert!(
        toml::from_str::<Wrapper>("[postgres]\nurl='postgres://u@h/d'\nssl_mode='verify_full'")
            .is_err(),
        "unknown spelling"
    );
}
