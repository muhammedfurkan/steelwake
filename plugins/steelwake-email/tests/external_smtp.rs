//! The adapter against a **real SMTP provider**, run by the person who owns the mailbox. Opt-in: the test is `#[ignore]`d, so it
//! shows up as ignored (never as passed) unless run with `--ignored`, and then it **fails** when a variable is missing.
//! It sends exactly one real e-mail to the recipient you name. Nothing is read from files and nothing is printed except the
//! host, the recipient domain and the `Message-ID`; the user name and password are never logged.
//!
//! Variables: `STEELWAKE_EXTERNAL_SMTP_HOST`, `_PORT`, `_USER`, `_PASS`, `_TO` (one recipient); optional `_FROM` (default: the
//! user name) and `_SECURITY` (`start-tls` or `tls`; default: `tls` for port 465, otherwise `start-tls`).
//! See `scripts/external-smtp.sh`.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use steelwake_email::{Email, EmailConfig, Mailer, Security};

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set to run this test"))
}

fn config() -> EmailConfig {
    let user = var("STEELWAKE_EXTERNAL_SMTP_USER");
    let port: u16 = var("STEELWAKE_EXTERNAL_SMTP_PORT")
        .parse()
        .expect("STEELWAKE_EXTERNAL_SMTP_PORT must be a port number");
    let security = match std::env::var("STEELWAKE_EXTERNAL_SMTP_SECURITY").as_deref() {
        Ok("tls") => Security::Tls,
        Ok("start-tls") => Security::StartTls,
        Ok(other) => {
            panic!("STEELWAKE_EXTERNAL_SMTP_SECURITY must be tls or start-tls, got {other}")
        }
        Err(_) if port == 465 => Security::Tls,
        Err(_) => Security::StartTls,
    };
    let from = std::env::var("STEELWAKE_EXTERNAL_SMTP_FROM").unwrap_or_else(|_| user.clone());
    let mut config = EmailConfig::new(var("STEELWAKE_EXTERNAL_SMTP_HOST"), port, security, from)
        .with_credentials(user, var("STEELWAKE_EXTERNAL_SMTP_PASS"));
    config.timeout_ms = 30_000;
    config.max_retries = 0; // a retry after a lost reply could deliver the message twice
    config
}

#[tokio::test]
#[ignore = "sends one real e-mail through a real provider; run with --ignored and the STEELWAKE_EXTERNAL_SMTP_* variables"]
async fn one_real_message_is_accepted_by_the_provider() {
    let to = var("STEELWAKE_EXTERNAL_SMTP_TO");
    let domain = to.rsplit('@').next().unwrap().to_owned();

    // The staging safety rail works before any network call: another domain is refused locally.
    let mut railed = config();
    railed.allowed_recipient_domains = vec![domain.clone()];
    let mailer = Mailer::connect(&railed).unwrap();
    let refused = mailer
        .send(
            &Email::new("must not leave")
                .to("someone@not-allowed.invalid")
                .text("x"),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "SWKEM-002", "{refused}");

    // One real message (TLS is verified against the system trust store; there is no switch to turn that off).
    let mailer = Mailer::connect(&config()).unwrap();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let email = Email::new(format!("Steelwake SMTP check {stamp}"))
        .to(to.as_str())
        .text(
            "This message was sent by the opt-in external SMTP test of the Steelwake email adapter (plugins/steelwake-email/tests/external_smtp.rs).\n\
             If you did not expect it, you can ignore it.\n",
        );
    let receipt = mailer.send(&email).await.unwrap_or_else(|e| {
        panic!(
            "the provider did not accept the message: {} ({})",
            e.code(),
            e
        )
    });
    assert_eq!(receipt.recipients, 1);
    assert_eq!(receipt.attempts, 1);
    println!(
        "   accepted by {} for a recipient at {domain}; Message-ID {} (accepted is not delivered: check the inbox and the spam folder)",
        var("STEELWAKE_EXTERNAL_SMTP_HOST"),
        receipt.message_id
    );
}
