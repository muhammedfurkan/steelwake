//! Outbound email over SMTP for Steelwake.
//!
//! * [`EmailConfig`]: validated settings, **no default security mode**, credentials as [`Secret`](steelwake_core::Secret),
//!   plaintext only to loopback, `STARTTLS` *required* when chosen (no silent downgrade), optional private CA, recipient-domain
//!   allow-list as a staging safety rail.
//! * [`Email`]: a typed message (text and/or HTML, attachments). There are **no custom headers**, and every address, name and
//!   subject is checked for line breaks, so header injection is impossible by construction.
//! * [`Mailer`]: bounded retries for transient failures with exponential backoff and full jitter, a **stable `Message-ID`
//!   across retries**, size and recipient limits, and errors that carry only a kind and an SMTP reply code.
//! * Credentials, addresses, subjects and bodies are never logged.
//!
//! **Delivery semantics.** `send` returning `Ok` means the SMTP server accepted the message for delivery, nothing more.
//! Delivery to the mailbox is not confirmed, and this crate does not process bounces. A retry after a lost final reply can
//! deliver the message **twice** (SMTP has no idempotency token); the stable `Message-ID` lets a receiver deduplicate.
//!
//! **Not provided:** provider HTTP APIs (SES/Sendgrid/...: use their SMTP interface), templates, bounce/complaint handling,
//! DKIM signing (do it in your relay), inbound mail.

mod config;
mod error;
#[cfg(feature = "testing")]
pub mod testing;

pub use config::{EmailConfig, Security};

use std::sync::Arc;
use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::{Attachment as LettreAttachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::PoolConfig;
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use steelwake_core::{App, AppError, Result};

use crate::error::{Retry, classify, invalid, timed_out};

const MAX_SUBJECT: usize = 998;
const MAX_ATTACHMENTS: usize = 20;
const MAX_BACKOFF: Duration = Duration::from_secs(30);

pub(crate) fn parse_mailbox(text: &str) -> std::result::Result<Mailbox, ()> {
    if text.is_empty() || text.len() > 320 || text.chars().any(char::is_control) {
        return Err(());
    }
    text.parse::<Mailbox>().map_err(|_| ())
}

/// A file attached to a message.
#[derive(Clone)]
pub struct Attachment {
    /// The name shown to the recipient: 1–255 characters, no path separators or control characters.
    pub filename: String,
    /// `type/subtype`.
    pub content_type: String,
    /// The content.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment")
            .field("filename", &"[omitted]")
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// A message to send. `Debug` shows only counts and sizes: addresses, subject and body are personal data.
#[derive(Clone, Default)]
pub struct Email {
    from: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    reply_to: Option<String>,
    subject: String,
    text: Option<String>,
    html: Option<String>,
    attachments: Vec<Attachment>,
}

impl std::fmt::Debug for Email {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Email")
            .field(
                "recipients",
                &(self.to.len() + self.cc.len() + self.bcc.len()),
            )
            .field("text_bytes", &self.text.as_ref().map(String::len))
            .field("html_bytes", &self.html.as_ref().map(String::len))
            .field("attachments", &self.attachments.len())
            .finish_non_exhaustive()
    }
}

impl Email {
    /// A message with a subject. Add at least one recipient and a body.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }
    /// Overrides the configured sender.
    #[must_use]
    pub fn from(mut self, address: impl Into<String>) -> Self {
        self.from = Some(address.into());
        self
    }
    /// Adds a `To` recipient.
    #[must_use]
    pub fn to(mut self, address: impl Into<String>) -> Self {
        self.to.push(address.into());
        self
    }
    /// Adds a `Cc` recipient.
    #[must_use]
    pub fn cc(mut self, address: impl Into<String>) -> Self {
        self.cc.push(address.into());
        self
    }
    /// Adds a `Bcc` recipient (never written into the message headers).
    #[must_use]
    pub fn bcc(mut self, address: impl Into<String>) -> Self {
        self.bcc.push(address.into());
        self
    }
    /// Sets `Reply-To`.
    #[must_use]
    pub fn reply_to(mut self, address: impl Into<String>) -> Self {
        self.reply_to = Some(address.into());
        self
    }
    /// The plain-text body.
    #[must_use]
    pub fn text(mut self, body: impl Into<String>) -> Self {
        self.text = Some(body.into());
        self
    }
    /// The HTML body (with a text body: sent as `multipart/alternative`).
    #[must_use]
    pub fn html(mut self, body: impl Into<String>) -> Self {
        self.html = Some(body.into());
        self
    }
    /// Attaches a file.
    #[must_use]
    pub fn attach(
        mut self,
        filename: impl Into<String>,
        content_type: impl Into<String>,
        data: impl Into<Vec<u8>>,
    ) -> Self {
        self.attachments.push(Attachment {
            filename: filename.into(),
            content_type: content_type.into(),
            data: data.into(),
        });
        self
    }
}

/// What a successful [`Mailer::send`] means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendReceipt {
    /// The `Message-ID` header (the same on every retry).
    pub message_id: String,
    /// SMTP attempts made (1 = no retry needed).
    pub attempts: u32,
    /// Recipients the message was submitted for.
    pub recipients: usize,
}

struct Prepared {
    message_id: String,
    envelope: lettre::address::Envelope,
    raw: Vec<u8>,
    recipients: usize,
}

/// An SMTP client with a connection pool. Cheap to clone.
#[derive(Clone)]
pub struct Mailer {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    max_message: usize,
    max_recipients: usize,
    allowed_domains: Arc<Vec<String>>,
    max_retries: u32,
    retry_base: Duration,
    attempt_timeout: Duration,
}

impl std::fmt::Debug for Mailer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mailer")
            .field("max_retries", &self.max_retries)
            .finish_non_exhaustive()
    }
}

fn random_hex() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // Extremely unlikely; fall back to the clock so two messages still differ.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        bytes = nanos.to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_unit() -> f64 {
    let mut bytes = [0u8; 8];
    if getrandom::fill(&mut bytes).is_err() {
        return 0.5;
    }
    (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64
}

fn tls_error() -> AppError {
    AppError::from_code(
        &steelwake_core::codes::INVALID_CONFIG,
        "The email configuration is invalid.",
    )
    .with_issue(steelwake_core::FieldIssue::new(
        "email.root_ca_file",
        "invalid",
        "cannot be read or contains no valid certificate",
    ))
}

impl Mailer {
    /// Validates `config` and builds the client. **No network call is made**: use [`Mailer::check`] for that. Must be called
    /// inside a Tokio runtime (the connection pool needs one); invalid settings are reported without one.
    ///
    /// # Errors
    /// `SWK-E004` for invalid settings or an unreadable `root_ca_file` (the message names the option, never a value).
    pub fn connect(config: &EmailConfig) -> Result<Self> {
        config.validate()?;
        let from = parse_mailbox(&config.from)
            .map_err(|()| invalid("The sender address is not valid."))?;
        let host = config.host.trim_start_matches('[').trim_end_matches(']');
        // Everything that can fail is done before the transport exists: building it needs a Tokio runtime.
        let tls = if config.security == Security::None {
            Tls::None
        } else {
            let mut parameters = TlsParameters::builder(host.to_owned());
            if let Some(path) = &config.root_ca_file {
                let pem = std::fs::read(path).map_err(|_| tls_error())?;
                if !String::from_utf8_lossy(&pem).contains("-----BEGIN CERTIFICATE-----") {
                    return Err(tls_error());
                }
                let certificate = Certificate::from_pem(&pem).map_err(|_| tls_error())?;
                parameters = parameters.add_root_certificate(certificate);
            }
            let parameters = parameters.build_rustls().map_err(|_| {
                AppError::from_code(
                    &steelwake_core::codes::INVALID_CONFIG,
                    "The email TLS settings could not be built.",
                )
            })?;
            match config.security {
                Security::Tls => Tls::Wrapper(parameters),
                _ => Tls::Required(parameters),
            }
        };
        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
            .port(config.port)
            .timeout(Some(Duration::from_millis(config.timeout_ms)))
            .pool_config(PoolConfig::new().max_size(config.pool_size))
            .tls(tls);
        if let (Some(user), Some(password)) = (&config.username, &config.password) {
            builder = builder.credentials(Credentials::new(
                user.expose().clone(),
                password.expose().clone(),
            ));
        }
        Ok(Self {
            transport: builder.build(),
            from,
            max_message: config.max_message_bytes,
            max_recipients: config.max_recipients,
            allowed_domains: Arc::new(
                config
                    .allowed_recipient_domains
                    .iter()
                    .map(|d| d.to_ascii_lowercase())
                    .collect(),
            ),
            max_retries: config.max_retries,
            retry_base: Duration::from_millis(config.retry_base_ms),
            attempt_timeout: Duration::from_millis(config.timeout_ms),
        })
    }

    fn mailboxes(&self, list: &[String], count: &mut usize) -> Result<Vec<Mailbox>> {
        list.iter()
            .map(|text| {
                let mailbox = parse_mailbox(text)
                    .map_err(|()| invalid("A recipient address is not valid."))?;
                *count += 1;
                if !self.allowed_domains.is_empty() {
                    let domain = mailbox.email.domain().to_ascii_lowercase();
                    if !self.allowed_domains.contains(&domain) {
                        return Err(AppError::custom(
                            http::StatusCode::BAD_REQUEST,
                            "SWKEM-002",
                            "A recipient is not in an allowed domain for this environment.",
                        ));
                    }
                }
                Ok(mailbox)
            })
            .collect()
    }

    fn prepare(&self, email: &Email) -> Result<Prepared> {
        if email.subject.is_empty()
            || email.subject.len() > MAX_SUBJECT
            || email.subject.chars().any(char::is_control)
        {
            return Err(invalid(
                "The subject is 1-998 bytes without control characters.",
            ));
        }
        if email.text.is_none() && email.html.is_none() {
            return Err(invalid("A message needs a text or an HTML body."));
        }
        if email.attachments.len() > MAX_ATTACHMENTS {
            return Err(invalid("A message may have at most 20 attachments."));
        }
        let from = match &email.from {
            Some(text) => {
                parse_mailbox(text).map_err(|()| invalid("The sender address is not valid."))?
            }
            None => self.from.clone(),
        };
        let mut count = 0;
        let to = self.mailboxes(&email.to, &mut count)?;
        let cc = self.mailboxes(&email.cc, &mut count)?;
        let bcc = self.mailboxes(&email.bcc, &mut count)?;
        if count == 0 || count > self.max_recipients {
            return Err(invalid(
                "A message needs between 1 and the configured maximum number of recipients.",
            ));
        }
        let message_id = format!("<{}@{}>", random_hex(), from.email.domain());
        let mut builder = Message::builder()
            .from(from)
            .subject(email.subject.clone())
            .message_id(Some(message_id.clone()))
            .date_now();
        for mailbox in to {
            builder = builder.to(mailbox);
        }
        for mailbox in cc {
            builder = builder.cc(mailbox);
        }
        for mailbox in bcc {
            builder = builder.bcc(mailbox);
        }
        if let Some(reply_to) = &email.reply_to {
            builder = builder.reply_to(
                parse_mailbox(reply_to)
                    .map_err(|()| invalid("The reply-to address is not valid."))?,
            );
        }
        let body = match (&email.text, &email.html) {
            (Some(text), Some(html)) => {
                MultiPart::alternative_plain_html(text.clone(), html.clone())
            }
            (Some(text), None) => MultiPart::mixed().singlepart(SinglePart::plain(text.clone())),
            (None, Some(html)) => MultiPart::mixed().singlepart(SinglePart::html(html.clone())),
            (None, None) => return Err(invalid("A message needs a text or an HTML body.")),
        };
        let mut multipart = body;
        if !email.attachments.is_empty() {
            let mut mixed = MultiPart::mixed().multipart(multipart);
            for attachment in &email.attachments {
                let name_ok = !attachment.filename.is_empty()
                    && attachment.filename.len() <= 255
                    && !attachment
                        .filename
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '/' | '\\' | '"'));
                if !name_ok {
                    return Err(invalid(
                        "An attachment name is 1-255 characters without path separators, quotes or control characters.",
                    ));
                }
                let content_type = ContentType::parse(&attachment.content_type)
                    .map_err(|_| invalid("An attachment content type is not valid."))?;
                mixed = mixed.singlepart(
                    LettreAttachment::new(attachment.filename.clone())
                        .body(attachment.data.clone(), content_type),
                );
            }
            multipart = mixed;
        }
        let message = builder
            .multipart(multipart)
            .map_err(|_| invalid("The message could not be built from these fields."))?;
        let raw = message.formatted();
        if raw.len() > self.max_message {
            return Err(AppError::payload_too_large(self.max_message));
        }
        Ok(Prepared {
            message_id,
            envelope: message.envelope().clone(),
            raw,
            recipients: count,
        })
    }

    /// Sends `email`.
    ///
    /// Transient failures (connection errors, timeouts, `4xx` replies) are retried up to `max_retries` times with exponential
    /// backoff and full jitter; permanent failures (`5xx`, rejected credentials, TLS problems) are not. See the crate docs for
    /// what a successful result does and does not promise.
    ///
    /// # Errors
    /// `400` for invalid input (code `SWKEM-001`, or `SWKEM-002` for a recipient outside the allow-list), `413` for a message over
    /// the limit, and `502`/`503`/`504` for server-side failures (`SWKEM-003`…`SWKEM-008`).
    pub async fn send(&self, email: &Email) -> Result<SendReceipt> {
        let prepared = self.prepare(email)?;
        let attempts_allowed = self.max_retries + 1;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let outcome = tokio::time::timeout(
                self.attempt_timeout,
                self.transport.send_raw(&prepared.envelope, &prepared.raw),
            )
            .await;
            let (retry, app_error, kind, code) = match outcome {
                Ok(Ok(_)) => {
                    return Ok(SendReceipt {
                        message_id: prepared.message_id,
                        attempts: attempt,
                        recipients: prepared.recipients,
                    });
                }
                Ok(Err(error)) => classify(&error),
                Err(_) => timed_out(),
            };
            tracing::warn!(
                attempt,
                kind,
                code = code.as_deref().unwrap_or("-"),
                "sending an email failed"
            );
            if retry == Retry::No || attempt >= attempts_allowed {
                return Err(app_error);
            }
            let exponent = (attempt - 1).min(16);
            let ceiling = self
                .retry_base
                .saturating_mul(1u32 << exponent)
                .min(MAX_BACKOFF);
            tokio::time::sleep(ceiling.mul_f64(random_unit())).await;
        }
    }

    /// Opens a connection and issues `NOOP` (and authenticates when credentials are configured): whether the server is
    /// reachable and the credentials work. Usable as a readiness check. No message is sent.
    ///
    /// # Errors
    /// The mapped error (`503`/`504`, `502` for rejected credentials or a TLS problem).
    pub async fn check(&self) -> Result<()> {
        match tokio::time::timeout(self.attempt_timeout, self.transport.test_connection()).await {
            Err(_) => Err(timed_out().1),
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err(AppError::custom(
                http::StatusCode::SERVICE_UNAVAILABLE,
                "SWKEM-005",
                "The mail server is unreachable.",
            )),
            Ok(Err(error)) => {
                let (_, app_error, kind, code) = classify(&error);
                tracing::warn!(
                    kind,
                    code = code.as_deref().unwrap_or("-"),
                    "the mail server check failed"
                );
                Err(app_error)
            }
        }
    }
}

/// Registers [`EmailConfig`] and a [`Mailer`] provider on `app`. The client is built at `build` without connecting; add
/// [`Mailer::check`] to your readiness checks to learn whether the server is reachable.
///
/// # Errors
/// Invalid configuration or an already registered provider.
pub fn install(app: &mut App, config: EmailConfig) -> Result<&mut App> {
    config.validate()?;
    app.provide(config)?;
    app.provide_with(|config: Arc<EmailConfig>| async move { Mailer::connect(&config) })?;
    Ok(app)
}
