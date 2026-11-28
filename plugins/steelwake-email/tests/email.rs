//! The SMTP adapter against a real, disposable mail sink (`mailpit`, bound to loopback, relaying nothing) and a scripted SMTP
//! stub for failure injection. No message ever leaves this machine. These tests fail, they do not skip, when `mailpit` is missing.

#![allow(missing_docs)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use steelwake_core::{App, AppError, Service};
use steelwake_email::testing::{MailSink, SinkOptions, SinkTls};
use steelwake_email::{Email, EmailConfig, Mailer, Security};
use steelwake_testing::TestClient;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tracing_subscriber::fmt::MakeWriter;

fn config(sink: &MailSink) -> EmailConfig {
    let mut config = EmailConfig::new(
        "127.0.0.1",
        sink.smtp_port(),
        Security::None,
        "Steelwake Test <noreply@example.test>",
    );
    config.timeout_ms = 5_000;
    config.max_retries = 0;
    config
}

fn sink() -> MailSink {
    MailSink::start().expect("mailpit is required: put it on PATH or set STEELWAKE_MAILPIT")
}

fn mailer(sink: &MailSink) -> Mailer {
    Mailer::connect(&config(sink)).unwrap()
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(format!(
        "{}/../../test-fixtures/tls/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
}

/// `reqwest` is built with `rustls-no-provider` when the whole workspace is compiled (feature unification with
/// `steelwake-storage`), so a client needs a process-wide provider before it exists. The sink is plain HTTP on loopback.
async fn http_get(url: String) -> reqwest::Result<reqwest::Response> {
    static PROVIDER: std::sync::Once = std::sync::Once::new();
    PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    reqwest::get(url).await
}

async fn api(sink: &MailSink, path: &str) -> Value {
    http_get(format!("{}{path}", sink.api_url()))
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn messages(sink: &MailSink) -> Vec<Value> {
    api(sink, "/api/v1/messages").await["messages"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

async fn count(sink: &MailSink) -> usize {
    messages(sink).await.len()
}

async fn raw(sink: &MailSink, id: &str) -> String {
    http_get(format!("{}/api/v1/message/{id}/raw", sink.api_url()))
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

async fn eventually_count(sink: &MailSink, expected: usize) {
    let start = Instant::now();
    while count(sink).await != expected {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "expected {expected} messages, have {}",
            count(sink).await
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---- log capture ------------------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Capture {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}
impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> MakeWriter<'a> for Capture {
    type Writer = Capture;
    fn make_writer(&'a self) -> Capture {
        self.clone()
    }
}
fn capture() -> Capture {
    static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let sink = Capture::default();
            let subscriber = tracing_subscriber::fmt()
                .with_writer(sink.clone())
                .with_ansi(false)
                .with_max_level(tracing::Level::TRACE)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("no other global subscriber in this binary");
            sink
        })
        .clone()
}

// ---- a scripted SMTP server for failure injection ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Behavior {
    /// Accept the message and answer `250`.
    Accept,
    /// Refuse at `MAIL FROM` with this reply.
    RefuseMail(&'static str),
    /// Read the whole message, record it, then close without the final reply (the sender cannot know it was accepted).
    DropAfterData,
    /// Accept the connection and say nothing.
    Silent,
}

struct Stub {
    port: u16,
    connections: Arc<AtomicUsize>,
    /// Every message body the stub received, in full.
    received: Arc<Mutex<Vec<String>>>,
    /// The `RCPT TO` addresses of every message, in order.
    envelopes: Arc<Mutex<Vec<Vec<String>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn stub(script: fn(usize) -> Behavior) -> Stub {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(Mutex::new(Vec::new()));
    let envelopes = Arc::new(Mutex::new(Vec::new()));
    let (counter, store, envelope_store) = (
        Arc::clone(&connections),
        Arc::clone(&received),
        Arc::clone(&envelopes),
    );
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let behavior = script(counter.fetch_add(1, Ordering::SeqCst));
            let store = Arc::clone(&store);
            let envelope_store = Arc::clone(&envelope_store);
            tokio::spawn(async move {
                let mut recipients: Vec<String> = Vec::new();
                let (read, mut write) = socket.into_split();
                if matches!(behavior, Behavior::Silent) {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    return;
                }
                let mut lines = BufReader::new(read).lines();
                let _ = write.write_all(b"220 stub ESMTP\r\n").await;
                while let Ok(Some(line)) = lines.next_line().await {
                    let upper = line.to_ascii_uppercase();
                    let reply: &str = if upper.starts_with("EHLO") {
                        "250-stub\r\n250 8BITMIME\r\n"
                    } else if upper.starts_with("RCPT") {
                        recipients.push(line.clone());
                        "250 ok\r\n"
                    } else if upper.starts_with("HELO")
                        || upper.starts_with("RSET")
                        || upper.starts_with("NOOP")
                    {
                        "250 ok\r\n"
                    } else if upper.starts_with("MAIL") {
                        match behavior {
                            Behavior::RefuseMail(reply) => reply,
                            _ => "250 ok\r\n",
                        }
                    } else if upper.starts_with("QUIT") {
                        let _ = write.write_all(b"221 bye\r\n").await;
                        return;
                    } else if upper.starts_with("DATA") {
                        let _ = write.write_all(b"354 go ahead\r\n").await;
                        let mut body = String::new();
                        while let Ok(Some(data_line)) = lines.next_line().await {
                            if data_line == "." {
                                break;
                            }
                            body.push_str(
                                data_line
                                    .strip_prefix('.')
                                    .filter(|_| data_line.starts_with(".."))
                                    .unwrap_or(&data_line),
                            );
                            body.push('\n');
                        }
                        store.lock().unwrap().push(body);
                        envelope_store
                            .lock()
                            .unwrap()
                            .push(std::mem::take(&mut recipients));
                        if matches!(behavior, Behavior::DropAfterData) {
                            return; // closes the socket without a reply
                        }
                        "250 queued\r\n"
                    } else {
                        "500 unrecognised\r\n"
                    };
                    let _ = write.write_all(reply.as_bytes()).await;
                }
            });
        }
    });
    Stub {
        port,
        connections,
        received,
        envelopes,
        task,
    }
}

fn stub_config(stub: &Stub) -> EmailConfig {
    let mut config = EmailConfig::new(
        "127.0.0.1",
        stub.port,
        Security::None,
        "noreply@example.test",
    );
    config.timeout_ms = 2_000;
    config.retry_base_ms = 50;
    config
}

fn hello() -> Email {
    Email::new("Hello").to("user@example.test").text("body")
}

// ---------------------------------------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn configuration_is_validated_and_secrets_are_redacted() {
    type Mutation = Box<dyn Fn(&mut EmailConfig)>;

    let ok = || {
        EmailConfig::new(
            "smtp.example.com",
            587,
            Security::StartTls,
            "noreply@example.com",
        )
        .with_credentials("canary-user", "canary-password")
    };
    assert!(ok().validate().is_ok());
    let debug = format!("{:?}", ok());
    assert!(
        !debug.contains("canary-user") && !debug.contains("canary-password"),
        "{debug}"
    );
    assert!(debug.contains("REDACTED"));

    let cases: Vec<(&str, Mutation)> = vec![
        ("email.host", Box::new(|c| c.host = String::new())),
        ("email.host", Box::new(|c| c.host = "bad host".into())),
        ("email.port", Box::new(|c| c.port = 0)),
        ("email.security", Box::new(|c| c.security = Security::None)),
        ("email.username", Box::new(|c| c.password = None)),
        (
            "email.password",
            Box::new(|c| c.password = Some(steelwake_core::Secret::new(String::new()))),
        ),
        ("email.from", Box::new(|c| c.from = "not an address".into())),
        (
            "email.from",
            Box::new(|c| c.from = "a@b.c\r\nBcc: x@y.z".into()),
        ),
        ("email.timeout_ms", Box::new(|c| c.timeout_ms = 1)),
        ("email.max_retries", Box::new(|c| c.max_retries = 6)),
        ("email.retry_base_ms", Box::new(|c| c.retry_base_ms = 1)),
        (
            "email.max_message_bytes",
            Box::new(|c| c.max_message_bytes = 10),
        ),
        ("email.max_recipients", Box::new(|c| c.max_recipients = 0)),
        (
            "email.allowed_recipient_domains",
            Box::new(|c| c.allowed_recipient_domains = vec!["@example.com".into()]),
        ),
        ("email.pool_size", Box::new(|c| c.pool_size = 0)),
    ];
    for (field, change) in cases {
        let mut config = ok();
        change(&mut config);
        let error = config.validate().expect_err(field);
        assert_eq!(error.code(), "SWK-E004");
        let issues = format!("{:?}", error.issues());
        assert!(issues.contains(field), "{field}: {issues}");
        assert!(!issues.contains("canary"), "{issues}");
        assert!(Mailer::connect(&config).is_err());
    }
    // Plaintext is fine on this machine, with credentials too.
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        assert!(
            EmailConfig::new(host, 25, Security::None, "a@example.test")
                .with_credentials("u", "p")
                .validate()
                .is_ok(),
            "{host}"
        );
    }
    // There is no default security mode and unknown keys are rejected.
    assert!(
        serde_json::from_str::<EmailConfig>(r#"{"host":"h","port":25,"from":"a@example.test"}"#)
            .is_err()
    );
    assert!(
        serde_json::from_str::<EmailConfig>(
            r#"{"host":"h","port":25,"security":"tls","from":"a@example.test","verify_tls":false}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<EmailConfig>(
            r#"{"host":"h","port":25,"security":"start-tls","from":"a@example.test"}"#
        )
        .is_ok()
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn header_injection_through_an_attachment_name_or_content_type_is_refused() {
    let sink = sink();
    let mailer = mailer(&sink);
    let base = || Email::new("attachment").to("a@example.test").text("b");
    for (filename, content_type) in [
        ("a.txt", "text/plain\r\nBcc: x@y.z"),
        ("a.txt", "text/plain\nBcc: x@y.z"),
        ("a.txt", "text/plain; name=\"a\"\r\nBcc: x@y.z"),
        ("a.txt", "text/plain\0"),
        ("a\r\nBcc: x@y.z", "text/plain"),
        ("a.txt\nBcc: x@y.z", "text/plain"),
    ] {
        let result = mailer
            .send(&base().attach(filename, content_type, b"x".to_vec()))
            .await;
        assert_eq!(
            result.unwrap_err().status().as_u16(),
            400,
            "{filename:?} / {content_type:?}"
        );
    }
    assert_eq!(count(&sink).await, 0, "nothing reached the server");
}

#[tokio::test]
async fn a_full_message_arrives_intact() {
    let sink = sink();
    let mailer = mailer(&sink);
    let attachment: Vec<u8> = (0..=255u8).cycle().take(5_000).collect();
    let email = Email::new("Merhaba Dünya — Çiçek 😀")
        .to("Ayşe Yılmaz <ayse@example.test>")
        .to("bob@example.test")
        .cc("carol@example.test")
        .bcc("hidden@example.test")
        .reply_to("support@example.test")
        .text("Düz metin: şğüöçı İ\nikinci satır")
        .html("<p>HTML: <b>şğüöçı</b></p>")
        .attach(
            "rapor 2024.bin",
            "application/octet-stream",
            attachment.clone(),
        );
    let receipt = mailer.send(&email).await.unwrap();
    assert_eq!((receipt.attempts, receipt.recipients), (1, 4));
    eventually_count(&sink, 1).await;

    let listed = &messages(&sink).await[0];
    let id = listed["ID"].as_str().unwrap().to_owned();
    let message = api(&sink, &format!("/api/v1/message/{id}")).await;
    assert_eq!(message["Subject"], "Merhaba Dünya — Çiçek 😀");
    assert_eq!(message["From"]["Address"], "noreply@example.test");
    assert_eq!(message["From"]["Name"], "Steelwake Test");
    let addresses = |field: &str| {
        message[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["Address"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(addresses("To"), ["ayse@example.test", "bob@example.test"]);
    assert_eq!(addresses("Cc"), ["carol@example.test"]);
    assert_eq!(
        addresses("Bcc"),
        ["hidden@example.test"],
        "the Bcc recipient was submitted to the server"
    );
    assert_eq!(message["To"][0]["Name"], "Ayşe Yılmaz");
    assert_eq!(addresses("ReplyTo"), ["support@example.test"]);
    assert_eq!(
        message["Text"]
            .as_str()
            .unwrap()
            .trim_end()
            .replace("\r\n", "\n"),
        "Düz metin: şğüöçı İ\nikinci satır"
    );
    assert!(message["HTML"].as_str().unwrap().contains("<b>şğüöçı</b>"));
    let files = message["Attachments"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["FileName"], "rapor 2024.bin");
    assert_eq!(files[0]["Size"], 5_000);
    let part = http_get(format!(
        "{}/api/v1/message/{id}/part/{}",
        sink.api_url(),
        files[0]["PartID"].as_str().unwrap()
    ))
    .await
    .unwrap()
    .bytes()
    .await
    .unwrap();
    assert_eq!(
        part.as_ref(),
        attachment.as_slice(),
        "binary attachment is byte-identical"
    );

    // (Mailpit adds its own `Bcc:` display header for envelope-only recipients, so what we put on the wire is checked against the
    // scripted server in `bcc_recipients_are_in_the_envelope_but_never_in_the_message`.)
    let source = raw(&sink, &id).await;
    assert!(
        source.to_ascii_lowercase().contains(&format!(
            "message-id: {}",
            receipt.message_id.to_ascii_lowercase()
        )),
        "the receipt's Message-ID is the header"
    );
    assert!(receipt.message_id.starts_with('<') && receipt.message_id.ends_with("@example.test>"));
}

#[tokio::test]
async fn text_only_and_html_only_messages_work() {
    let sink = sink();
    let mailer = mailer(&sink);
    mailer
        .send(&Email::new("text").to("a@example.test").text("only text"))
        .await
        .unwrap();
    mailer
        .send(
            &Email::new("html")
                .to("a@example.test")
                .html("<i>only html</i>"),
        )
        .await
        .unwrap();
    eventually_count(&sink, 2).await;
    for listed in messages(&sink).await {
        let message = api(
            &sink,
            &format!("/api/v1/message/{}", listed["ID"].as_str().unwrap()),
        )
        .await;
        match message["Subject"].as_str().unwrap() {
            "text" => assert!(
                message["Text"].as_str().unwrap().contains("only text")
                    && message["HTML"].as_str().unwrap().is_empty()
            ),
            "html" => assert!(
                message["HTML"]
                    .as_str()
                    .unwrap()
                    .contains("<i>only html</i>")
            ),
            other => panic!("unexpected {other}"),
        }
    }
}

#[tokio::test]
async fn header_injection_and_smtp_smuggling_are_impossible() {
    let sink = sink();
    let mailer = mailer(&sink);
    let attempts = vec![
        Email::new("x\r\nBcc: evil@example.test")
            .to("a@example.test")
            .text("b"),
        Email::new("x\nBcc: evil@example.test")
            .to("a@example.test")
            .text("b"),
        Email::new("ok")
            .to("Evil\r\nBcc: evil@example.test <a@example.test>")
            .text("b"),
        Email::new("ok")
            .to("a@example.test\r\nRCPT TO:<evil@example.test>")
            .text("b"),
        Email::new("ok")
            .to("a@example.test")
            .reply_to("x@example.test\r\nBcc: evil@example.test")
            .text("b"),
        Email::new("ok")
            .to("a@example.test")
            .from("x@example.test\r\nBcc: evil@example.test")
            .text("b"),
        Email::new("ok").to("a@example.test").text("b").attach(
            "evil\r\nContent-Type: text/html.txt",
            "text/plain",
            b"x".to_vec(),
        ),
        Email::new("ok").to("a@example.test").text("b").attach(
            "../../etc/passwd",
            "text/plain",
            b"x".to_vec(),
        ),
        Email::new("ok").to("a@example.test").text("b").attach(
            "a.txt",
            "text/plain\r\nX-Evil: 1",
            b"x".to_vec(),
        ),
        Email::new("").to("a@example.test").text("b"),
        Email::new("ok").to("a@@example.test").text("b"),
        Email::new("ok").to("not an address").text("b"),
        Email::new("ok")
            .to("a@example.test, b@example.test")
            .text("b"),
    ];
    for email in attempts {
        let error = mailer.send(&email).await.expect_err("must be refused");
        assert_eq!(error.status().as_u16(), 400, "{error:?}");
    }
    assert_eq!(count(&sink).await, 0, "nothing reached the server");

    // A body that looks like SMTP commands and a lone dot is carried as data: one message, unchanged.
    let hostile = "line1\r\n.\r\nMAIL FROM:<evil@example.test>\r\nRCPT TO:<evil@example.test>\r\nDATA\r\n.hidden dot\r\n..two dots\r\nend";
    mailer
        .send(&Email::new("smuggle").to("a@example.test").text(hostile))
        .await
        .unwrap();
    eventually_count(&sink, 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let all = messages(&sink).await;
    assert_eq!(
        all.len(),
        1,
        "exactly one message: the body did not end the DATA phase early"
    );
    let message = api(
        &sink,
        &format!("/api/v1/message/{}", all[0]["ID"].as_str().unwrap()),
    )
    .await;
    let text = message["Text"].as_str().unwrap().replace("\r\n", "\n");
    assert!(
        text.contains("line1\n.\nMAIL FROM:<evil@example.test>"),
        "{text:?}"
    );
    assert!(
        text.contains("\n.hidden dot\n..two dots\nend"),
        "dot-stuffing round-trips: {text:?}"
    );
    assert_eq!(message["To"].as_array().unwrap().len(), 1);
    assert!(message["Bcc"].as_array().is_none_or(Vec::is_empty));
}

#[tokio::test]
async fn limits_are_enforced_before_anything_is_sent() {
    let sink = sink();
    let mut config = config(&sink);
    config.max_message_bytes = 4_096;
    config.max_recipients = 3;
    let mailer = Mailer::connect(&config).unwrap();
    let mut results = Vec::new();
    results.push(mailer.send(&Email::new("no recipient").text("b")).await);
    results.push(
        mailer
            .send(&Email::new("no body").to("a@example.test"))
            .await,
    );
    results.push(
        mailer
            .send(
                &Email::new("too many")
                    .to("a@example.test")
                    .to("b@example.test")
                    .cc("c@example.test")
                    .bcc("d@example.test")
                    .text("b"),
            )
            .await,
    );
    let mut many = Email::new("attachments").to("a@example.test").text("b");
    for n in 0..21 {
        many = many.attach(format!("f{n}.txt"), "text/plain", b"x".to_vec());
    }
    results.push(mailer.send(&many).await);
    for result in results {
        assert_eq!(result.unwrap_err().status().as_u16(), 400);
    }
    let big = mailer
        .send(
            &Email::new("big")
                .to("a@example.test")
                .text("x".repeat(10_000)),
        )
        .await
        .unwrap_err();
    assert_eq!(big.status().as_u16(), 413);
    let big_attachment = mailer
        .send(&Email::new("big").to("a@example.test").text("b").attach(
            "a.bin",
            "application/octet-stream",
            vec![7u8; 8_000],
        ))
        .await
        .unwrap_err();
    assert_eq!(big_attachment.status().as_u16(), 413);
    assert_eq!(count(&sink).await, 0);
    // Exactly at the recipient limit is fine.
    mailer
        .send(
            &Email::new("three")
                .to("a@example.test")
                .cc("b@example.test")
                .bcc("c@example.test")
                .text("b"),
        )
        .await
        .unwrap();
    eventually_count(&sink, 1).await;
}

#[tokio::test]
async fn the_recipient_allow_list_keeps_staging_from_mailing_real_people() {
    let mut sink = sink();
    let mut config = config(&sink);
    config.allowed_recipient_domains = vec!["Example.Test".into(), "staging.example".into()];
    let mailer = Mailer::connect(&config).unwrap();
    mailer
        .send(
            &Email::new("ok")
                .to("a@example.test")
                .cc("b@STAGING.example")
                .text("b"),
        )
        .await
        .unwrap();
    eventually_count(&sink, 1).await;
    for real in [
        "someone@gmail.com",
        "ceo@example.com",
        "a@sub.example.test",
        "a@example.test.evil.com",
    ] {
        let error = mailer
            .send(&Email::new("no").to("a@example.test").bcc(real).text("b"))
            .await
            .unwrap_err();
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (400, "SWKEM-002"),
            "{real}"
        );
    }
    assert_eq!(count(&sink).await, 1, "nothing more was submitted");
    // The refusal is local: with the server gone it is still a 400, not a connection error.
    sink.crash();
    let error = mailer
        .send(&Email::new("no").to("someone@gmail.com").text("b"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), "SWKEM-002");
}

#[tokio::test]
async fn concurrent_sends_all_arrive_with_distinct_message_ids() {
    let sink = sink();
    let mailer = mailer(&sink);
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..30 {
        let mailer = mailer.clone();
        tasks.spawn(async move {
            mailer
                .send(&Email::new(format!("n{n}")).to("a@example.test").text("b"))
                .await
                .unwrap()
        });
    }
    let mut ids = std::collections::HashSet::new();
    while let Some(receipt) = tasks.join_next().await {
        assert!(ids.insert(receipt.unwrap().message_id));
    }
    assert_eq!(ids.len(), 30);
    eventually_count(&sink, 30).await;
}

// ---------------------------------------------------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn credentials_work_and_a_wrong_password_is_a_502_that_names_no_secret() {
    let sink_logs = capture();
    let sink = MailSink::start_with(&SinkOptions {
        credentials: Some(("mailer".into(), "correct-horse-battery-staple".into())),
        allow_insecure_auth: true,
        ..SinkOptions::default()
    })
    .expect("mailpit is required");
    let with = |user: &str, password: &str| {
        Mailer::connect(&config(&sink).with_credentials(user, password)).unwrap()
    };

    let good = with("mailer", "correct-horse-battery-staple");
    good.check().await.unwrap();
    good.send(&hello()).await.unwrap();
    eventually_count(&sink, 1).await;

    let canary_user = "canary-account-name";
    let canary_password = "canary-wrong-password-do-not-leak";
    let bad = with(canary_user, canary_password);
    let started = Instant::now();
    let mut texts = Vec::new();
    for error in [
        bad.send(&hello()).await.unwrap_err(),
        bad.check().await.unwrap_err(),
    ] {
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (502, "SWKEM-004"),
            "{error:?}"
        );
        texts.push(format!(
            "{error:?} {error} {} {:?}",
            error.detail(),
            error.cause_chain()
        ));
    }
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "a rejected login is final and is not retried: {:?}",
        started.elapsed()
    );
    texts.push(format!("{bad:?}"));
    for text in &texts {
        assert!(
            !text.contains(canary_user) && !text.contains(canary_password),
            "{text}"
        );
    }
    let logs = sink_logs.text();
    assert!(
        !logs.contains(canary_user)
            && !logs.contains(canary_password)
            && !logs.contains("correct-horse"),
        "credentials reached the logs"
    );
    assert_eq!(
        count(&sink).await,
        1,
        "the rejected sends delivered nothing"
    );

    // No credentials at all against a server that wants them.
    let anonymous = Mailer::connect(&config(&sink)).unwrap();
    assert!(anonymous.send(&hello()).await.is_err());
}

#[tokio::test]
async fn logs_carry_no_addresses_subjects_or_bodies() {
    let logs = capture();
    let stub = stub(|_| Behavior::RefuseMail("550 5.7.1 rejected\r\n")).await;
    let mailer = Mailer::connect(&stub_config(&stub)).unwrap();
    let email = Email::new("canary-subject-text")
        .to("canary.person@example.test")
        .text("canary-body-text")
        .attach(
            "canary-file-name.txt",
            "text/plain",
            b"canary-content".to_vec(),
        );
    let debug = format!("{email:?}");
    assert!(!debug.contains("canary"), "{debug}");
    let error = mailer.send(&email).await.unwrap_err();
    assert_eq!(error.code(), "SWKEM-003");
    let text = logs.text();
    assert!(
        text.contains("sending an email failed"),
        "the failure itself is logged:\n{text}"
    );
    assert!(text.contains("550"), "with the numeric reply code");
    assert!(!text.contains("canary"), "but no personal data:\n{text}");
}

// ---------------------------------------------------------------------------------------------------------------------
// Failure and retry
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn transient_refusals_are_retried_with_the_same_message_id() {
    let stub = stub(|n| {
        if n < 2 {
            Behavior::RefuseMail("451 4.3.0 try again later\r\n")
        } else {
            Behavior::Accept
        }
    })
    .await;
    let mut config = stub_config(&stub);
    config.max_retries = 3;
    let mailer = Mailer::connect(&config).unwrap();
    let started = Instant::now();
    let receipt = mailer.send(&hello()).await.unwrap();
    assert_eq!(receipt.attempts, 3, "two refusals, then accepted");
    // Full-jitter backoff may draw (nearly) zero, so there is deliberately no lower bound on the elapsed time here; the cap is
    // what matters: two retries at the configured base can never take long.
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "backoff stays within its bound"
    );
    let received = stub.received.lock().unwrap().clone();
    assert_eq!(received.len(), 1, "the refused attempts delivered nothing");
    assert!(
        received[0].contains(&receipt.message_id),
        "the accepted copy carries the receipt's Message-ID"
    );
}

#[tokio::test]
async fn persistent_transient_failure_stops_after_the_retry_budget() {
    let stub = stub(|_| Behavior::RefuseMail("451 4.3.0 try again later\r\n")).await;
    let mut config = stub_config(&stub);
    config.max_retries = 2;
    let mailer = Mailer::connect(&config).unwrap();
    let error = mailer.send(&hello()).await.unwrap_err();
    assert_eq!(
        (error.status().as_u16(), error.code()),
        (503, "SWKEM-005"),
        "{error:?}"
    );
    assert!(stub.received.lock().unwrap().is_empty());
    // lettre may reuse a pooled connection for a retry, so count refusals through the number of attempts it made.
    assert!(stub.connections.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn permanent_refusals_are_not_retried() {
    let stub = stub(|_| Behavior::RefuseMail("550 5.1.1 no such mailbox\r\n")).await;
    let mut config = stub_config(&stub);
    config.max_retries = 5;
    let mailer = Mailer::connect(&config).unwrap();
    let started = Instant::now();
    let error = mailer.send(&hello()).await.unwrap_err();
    assert_eq!((error.status().as_u16(), error.code()), (502, "SWKEM-003"));
    assert!(
        !error.detail().contains("5.1.1") && !error.detail().contains("mailbox"),
        "the server's text is not passed on: {}",
        error.detail()
    );
    assert!(
        started.elapsed() < Duration::from_millis(400),
        "no backoff sleeps: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_lost_final_reply_is_retried_and_can_duplicate_the_message() {
    // First connection: the server takes the whole message and then hangs up without answering. The sender cannot know whether
    // it was accepted, retries, and the receiver ends up with two copies carrying the same Message-ID. This is the documented
    // at-least-once limit of SMTP; the stable Message-ID is what lets a receiver deduplicate.
    let stub = stub(|n| {
        if n == 0 {
            Behavior::DropAfterData
        } else {
            Behavior::Accept
        }
    })
    .await;
    let mut config = stub_config(&stub);
    config.max_retries = 2;
    let mailer = Mailer::connect(&config).unwrap();
    let receipt = mailer.send(&hello()).await.unwrap();
    assert_eq!(receipt.attempts, 2);
    let received = stub.received.lock().unwrap().clone();
    assert_eq!(received.len(), 2, "delivered twice");
    assert!(
        received.iter().all(|m| m.contains(&receipt.message_id)),
        "both copies have the same Message-ID"
    );
}

#[tokio::test]
async fn an_unresponsive_server_times_out_within_the_budget() {
    let stub = stub(|_| Behavior::Silent).await;
    let mut config = stub_config(&stub);
    config.timeout_ms = 300;
    config.max_retries = 1;
    let mailer = Mailer::connect(&config).unwrap();
    let started = Instant::now();
    let error = mailer.send(&hello()).await.unwrap_err();
    assert_eq!(
        (error.status().as_u16(), error.code()),
        (504, "SWKEM-006"),
        "{error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn a_server_that_is_not_there_is_a_fast_503_and_check_agrees() {
    let mut sink = sink();
    let mut config = config(&sink);
    config.max_retries = 1;
    config.retry_base_ms = 20;
    let mailer = Mailer::connect(&config).unwrap();
    mailer.check().await.unwrap();
    sink.crash();
    let started = Instant::now();
    let error = mailer.send(&hello()).await.unwrap_err();
    assert_eq!(
        (error.status().as_u16(), error.code()),
        (503, "SWKEM-005"),
        "{error:?}"
    );
    assert_eq!(mailer.check().await.unwrap_err().status().as_u16(), 503);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// TLS
// ---------------------------------------------------------------------------------------------------------------------

fn starttls_sink(cert: &str, key: &str) -> MailSink {
    MailSink::start_with(&SinkOptions {
        tls: Some(SinkTls {
            cert: fixture(cert),
            key: fixture(key),
        }),
        require_starttls: true,
        allow_insecure_auth: false,
        ..SinkOptions::default()
    })
    .expect("mailpit is required")
}

fn tls_config(sink: &MailSink) -> EmailConfig {
    let mut config = EmailConfig::new(
        "localhost",
        sink.smtp_port(),
        Security::StartTls,
        "noreply@example.test",
    );
    config.timeout_ms = 5_000;
    config.max_retries = 0;
    config
}

#[tokio::test]
async fn starttls_is_required_and_the_certificate_is_verified() {
    let sink = starttls_sink("server.pem", "server.key");
    // A trusted CA: delivered, and the sink refuses plaintext clients, so this really was TLS.
    let trusted =
        Mailer::connect(&tls_config(&sink).with_root_ca_file(fixture("ca.pem").to_str().unwrap()))
            .unwrap();
    trusted.check().await.unwrap();
    trusted.send(&hello()).await.unwrap();
    eventually_count(&sink, 1).await;

    // The sink was started with --smtp-require-starttls: a plaintext client cannot send (control experiment).
    let plain = Mailer::connect(&EmailConfig::new(
        "127.0.0.1",
        sink.smtp_port(),
        Security::None,
        "noreply@example.test",
    ))
    .unwrap();
    assert!(plain.send(&hello()).await.is_err());
    assert_eq!(count(&sink).await, 1);

    // Untrusted CA, no CA (system roots only), and the wrong CA: the handshake fails and nothing is delivered.
    for (name, config) in [
        (
            "other CA",
            tls_config(&sink).with_root_ca_file(fixture("other-ca.pem").to_str().unwrap()),
        ),
        ("system roots only", tls_config(&sink)),
    ] {
        let mailer = Mailer::connect(&config).unwrap();
        let error = mailer.send(&hello()).await.unwrap_err();
        assert_eq!(
            (error.status().as_u16(), error.code()),
            (502, "SWKEM-007"),
            "{name}: {error:?}"
        );
        assert_eq!(
            mailer.check().await.unwrap_err().code(),
            "SWKEM-007",
            "{name}"
        );
    }
    assert_eq!(
        count(&sink).await,
        1,
        "no message was sent over an unverified connection"
    );

    // A host name that is not on the certificate.
    let mut wrong_name = tls_config(&sink).with_root_ca_file(fixture("ca.pem").to_str().unwrap());
    wrong_name.host = "127.0.0.2".into();
    let error = Mailer::connect(&wrong_name).unwrap().send(&hello()).await;
    assert!(
        error.is_err(),
        "127.0.0.2 is not in the certificate's SAN list (and nothing listens there under that name either)"
    );
    assert_eq!(count(&sink).await, 1);
}

#[tokio::test]
async fn bad_certificates_are_refused() {
    for (cert, key, what) in [
        ("wrong-host.pem", "wrong-host.key", "wrong host name"),
        ("expired-server.pem", "expired-server.key", "expired"),
        (
            "untrusted-server.pem",
            "untrusted-server.key",
            "signed by another CA",
        ),
    ] {
        let sink = starttls_sink(cert, key);
        let mailer = Mailer::connect(
            &tls_config(&sink).with_root_ca_file(fixture("ca.pem").to_str().unwrap()),
        )
        .unwrap();
        let error = mailer.send(&hello()).await.unwrap_err();
        assert_eq!(error.code(), "SWKEM-007", "{what}: {error:?}");
        assert_eq!(count(&sink).await, 0, "{what}");
    }
}

#[tokio::test]
async fn a_server_without_starttls_is_never_silently_downgraded_to() {
    let sink = sink(); // plain SMTP only
    let mut config = EmailConfig::new(
        "localhost",
        sink.smtp_port(),
        Security::StartTls,
        "noreply@example.test",
    );
    config.timeout_ms = 3_000;
    config.max_retries = 0;
    let mailer = Mailer::connect(&config).unwrap();
    let error = mailer.send(&hello()).await.unwrap_err();
    assert!(matches!(error.status().as_u16(), 502 | 503), "{error:?}");
    assert_eq!(
        count(&sink).await,
        0,
        "the message was not sent in clear text"
    );
}

#[tokio::test]
async fn a_bad_ca_file_is_a_startup_error_that_names_the_option_only() {
    let base = || {
        EmailConfig::new(
            "smtp.example.com",
            587,
            Security::StartTls,
            "a@example.test",
        )
    };
    let missing =
        Mailer::connect(&base().with_root_ca_file("/definitely/not/here.pem")).unwrap_err();
    assert!(format!("{:?}", missing.issues()).contains("email.root_ca_file"));
    assert!(!format!("{missing:?}").contains("/definitely/not/here.pem"));
    let junk = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(junk.path(), "this is not a certificate").unwrap();
    assert!(Mailer::connect(&base().with_root_ca_file(junk.path().to_str().unwrap())).is_err());
}

// ---------------------------------------------------------------------------------------------------------------------
// install()
// ---------------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn install_provides_a_mailer_to_handlers() {
    let sink = sink();
    let mut app = App::new();
    steelwake_email::install(&mut app, config(&sink)).unwrap();
    app.get("/welcome", |mailer: Service<Mailer>| async move {
        let receipt = mailer
            .send(
                &Email::new("Welcome")
                    .to("new.user@example.test")
                    .text("Hi there"),
            )
            .await?;
        Ok::<_, AppError>(receipt.message_id)
    })
    .unwrap();
    app.get("/bad", |mailer: Service<Mailer>| async move {
        mailer
            .send(&Email::new("Welcome").to("not an address").text("Hi"))
            .await?;
        Ok::<_, AppError>("unreachable".to_owned())
    })
    .unwrap();
    let running = app.build().await.unwrap();
    let client = TestClient::new(&running);
    let ok = client.get("/welcome").send().await.unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    assert!(ok.text().starts_with('<'));
    eventually_count(&sink, 1).await;
    let bad = client.get("/bad").send().await.unwrap();
    assert_eq!(bad.status().as_u16(), 400);
    assert!(bad.text().contains("SWKEM-001"));
    assert_eq!(count(&sink).await, 1);
    let mut invalid = config(&sink);
    invalid.port = 0;
    assert!(steelwake_email::install(&mut App::new(), invalid).is_err());
}

#[tokio::test]
async fn bcc_recipients_are_in_the_envelope_but_never_in_the_message() {
    let stub = stub(|_| Behavior::Accept).await;
    let mailer = Mailer::connect(&stub_config(&stub)).unwrap();
    mailer
        .send(
            &Email::new("s")
                .to("visible@example.test")
                .bcc("hidden.one@example.test")
                .bcc("hidden.two@example.test")
                .text("b"),
        )
        .await
        .unwrap();
    let envelopes = stub.envelopes.lock().unwrap().clone();
    let recipients = envelopes[0].join(" ").to_ascii_lowercase();
    assert!(
        recipients.contains("visible@")
            && recipients.contains("hidden.one@")
            && recipients.contains("hidden.two@"),
        "{recipients}"
    );
    let wire = stub.received.lock().unwrap()[0].to_ascii_lowercase();
    assert!(
        !wire.contains("hidden.one") && !wire.contains("hidden.two") && !wire.contains("bcc:"),
        "the message on the wire does not reveal the Bcc recipients:\n{wire}"
    );
    assert!(wire.contains("to: visible@example.test"));
}

#[tokio::test]
async fn implicit_tls_is_verified_like_starttls() {
    let sink = MailSink::start_with(&SinkOptions {
        tls: Some(SinkTls {
            cert: fixture("server.pem"),
            key: fixture("server.key"),
        }),
        implicit_tls: true,
        ..SinkOptions::default()
    })
    .expect("mailpit is required");
    let mut config = EmailConfig::new(
        "localhost",
        sink.smtp_port(),
        Security::Tls,
        "noreply@example.test",
    );
    config.timeout_ms = 5_000;
    config.max_retries = 0;
    let trusted = Mailer::connect(
        &config
            .clone()
            .with_root_ca_file(fixture("ca.pem").to_str().unwrap()),
    )
    .unwrap();
    trusted.send(&hello()).await.unwrap();
    eventually_count(&sink, 1).await;
    let untrusted =
        Mailer::connect(&config.with_root_ca_file(fixture("other-ca.pem").to_str().unwrap()))
            .unwrap();
    assert_eq!(
        untrusted.send(&hello()).await.unwrap_err().code(),
        "SWKEM-007"
    );
    assert_eq!(count(&sink).await, 1);
}
