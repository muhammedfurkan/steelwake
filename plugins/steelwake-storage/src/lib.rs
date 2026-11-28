//! S3-compatible object storage for Steelwake.
//!
//! * [`StorageConfig`]: validated settings with [`Secret`](steelwake_core::Secret) credentials, bounded timeouts and retries; plain
//!   `http://` only to loopback.
//! * [`validate_key`]: keys are validated before any network call (no traversal, no control characters, a portable character
//!   set); the stored key is **exactly** the key you passed.
//! * [`Storage`]: `put` / `put_stream` / `get` / `get_range` / `head` / `delete` with a hard size limit on both directions,
//!   bounded retries, and [`PresignedUrl`]s whose validity is capped and whose upload content (SHA-256) is **signed** into the URL.
//! * Credentials and signed URLs never appear in `Debug`, logs or error responses.
//!
//! Built on the maintained `object_store` crate (Apache Arrow project) with `ring`; no AWS SDK.
//!
//! **Know the limits of presigned URLs:** expiry is enforced by the S3 service (`X-Amz-Expires`), not by this crate;
//! [`Storage::presign_put`] relies on the service verifying `x-amz-checksum-sha256`, and without a content type the uploader
//! chooses the stored `Content-Type`. Serve user-uploaded objects from a separate origin and with
//! [`Storage::presign_get_attachment`]; never from the bucket origin of your application. The HTTP client follows redirects and
//! honours `HTTP_PROXY`/`HTTPS_PROXY` (unlike the OIDC client), which only matters when `endpoint` is not fixed by you.
//!
//! **Not provided:** multipart presigning, bucket management, listing, server-side encryption options, object versioning,
//! conditional writes. Writes overwrite; see [`Storage::put`] for what that means for retries.

mod config;
mod error;
#[cfg(feature = "testing")]
pub mod testing;

pub use config::StorageConfig;
pub use object_store;

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::{Bytes, BytesMut};
use futures_util::stream::BoxStream;
use futures_util::{Stream, StreamExt};
use object_store::aws::AmazonS3Builder;
use object_store::path::Path;
use object_store::signer::{SignedUrlOptions, Signer};
use object_store::{
    Attribute, Attributes, ClientOptions, ObjectStore, ObjectStoreExt, PutOptions, PutPayload,
    RetryConfig, WriteMultipart,
};
use steelwake_core::{App, AppError, Result};

use crate::config::MAX_SIGNED_SECONDS;
use crate::error::{invalid, map_error};

/// Streaming uploads switch to a multipart upload beyond this many bytes (S3's minimum part size is 5 MiB).
const PART_BYTES: usize = 8 * 1024 * 1024;
/// Parts in flight at once during a streaming upload (bounds memory to `4 × 8 MiB`).
const PARTS_IN_FLIGHT: usize = 4;
const MAX_KEY_BYTES: usize = 1024;
const HEALTH_KEY: &str = ".steelwake-health-probe";

/// Checks an object key.
///
/// A key is 1–1024 bytes; it may not start or end with `/`, contain `//`, a `.` or `..` segment, a backslash or a control
/// character, nor any of the characters ``{ } ^ % ` ] [ " > < ~ # | * ?`` (the portable subset: the stored key is then byte-for-byte
/// the key you gave, with no re-encoding behind your back).
///
/// # Errors
/// `400` with code `SWKST-001`.
///
/// ```
/// use steelwake_storage::validate_key;
/// assert!(validate_key("avatars/2024/u-42.png").is_ok());
/// assert!(validate_key("../etc/passwd").is_err());
/// assert!(validate_key("a//b").is_err());
/// ```
pub fn validate_key(key: &str) -> Result<()> {
    let reject = |why: &'static str| Err(invalid(why));
    if key.is_empty() || key.len() > MAX_KEY_BYTES {
        return reject("A key is 1-1024 bytes.");
    }
    if key.starts_with('/') || key.ends_with('/') {
        return reject("A key may not start or end with '/'.");
    }
    if key.chars().any(char::is_control) {
        return reject("A key may not contain control characters.");
    }
    if key
        .split('/')
        .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return reject("A key may not contain empty, '.' or '..' segments.");
    }
    if key.chars().any(|c| {
        matches!(
            c,
            '\\' | '{'
                | '}'
                | '^'
                | '%'
                | '`'
                | ']'
                | '['
                | '"'
                | '>'
                | '<'
                | '~'
                | '#'
                | '|'
                | '*'
                | '?'
        )
    }) {
        return reject("A key may not contain any of \\ { } ^ % ` ] [ \" > < ~ # | * ?");
    }
    // The same rules as `object_store`'s own path parser, so a key we accept is never rewritten on its way to the service.
    if Path::parse(key).is_err() {
        return reject("The key is not valid.");
    }
    Ok(())
}

fn valid_content_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && value.split(';').next().is_some_and(|essence| {
            let mut parts = essence.trim().split('/');
            matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None) if !a.is_empty() && !b.is_empty())
        })
}

/// What the store knows about an object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectInfo {
    /// The key (without the configured prefix).
    pub key: String,
    /// Size in bytes.
    pub size: u64,
    /// The entity tag. For multipart uploads this is not a content hash.
    pub etag: Option<String>,
    /// Last modification, seconds since the Unix epoch.
    pub last_modified: i64,
    /// `Content-Type`, when the service returned one.
    pub content_type: Option<String>,
}

/// Options for an upload.
#[derive(Debug, Clone, Default)]
pub struct UploadOptions {
    /// `Content-Type` stored with the object (`type/subtype[; parameters]`, printable ASCII).
    pub content_type: Option<String>,
    /// A stricter limit than [`StorageConfig::max_object_bytes`] for this upload.
    pub max_bytes: Option<u64>,
}

impl UploadOptions {
    /// With a content type.
    #[must_use]
    pub fn content_type(mut self, value: impl Into<String>) -> Self {
        self.content_type = Some(value.into());
        self
    }
    /// With a size limit for this upload.
    #[must_use]
    pub fn max_bytes(mut self, limit: u64) -> Self {
        self.max_bytes = Some(limit);
        self
    }
}

/// A downloaded object: metadata and a bounded byte stream.
pub struct ObjectStream {
    /// Metadata (known before the first byte arrives).
    pub info: ObjectInfo,
    stream: BoxStream<'static, Result<Bytes>>,
}

impl std::fmt::Debug for ObjectStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ObjectStream")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Stream for ObjectStream {
    type Item = Result<Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.stream.poll_next_unpin(cx)
    }
}

impl ObjectStream {
    /// Reads the whole object into memory (already bounded by the download limit).
    ///
    /// # Errors
    /// The first stream error.
    pub async fn bytes(mut self) -> Result<Bytes> {
        let mut out = BytesMut::new();
        while let Some(chunk) = self.next().await {
            out.extend_from_slice(&chunk?);
        }
        Ok(out.freeze())
    }
}

/// A signed URL. The value is a credential for its lifetime: `Debug` and `Display` show only the host and path.
#[derive(Clone)]
pub struct PresignedUrl {
    url: String,
    /// `GET` or `PUT`.
    pub method: &'static str,
    /// When the URL stops working, seconds since the Unix epoch.
    pub expires_at: i64,
    /// Headers the caller **must** send with the request, exactly as given (they are part of the signature).
    pub required_headers: Vec<(String, String)>,
}

impl PresignedUrl {
    /// The full URL including the signature. Treat it like a password: do not log it.
    pub fn expose(&self) -> &str {
        &self.url
    }
}

impl std::fmt::Debug for PresignedUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let location = url::Url::parse(&self.url)
            .map(|u| format!("{}{}", u.host_str().unwrap_or("?"), u.path()))
            .unwrap_or_default();
        f.debug_struct("PresignedUrl")
            .field("method", &self.method)
            .field("location", &location)
            .field("expires_at", &self.expires_at)
            .field("signature", &"[REDACTED]")
            .finish()
    }
}

impl std::fmt::Display for PresignedUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

/// A handle to one bucket. Cheap to clone.
#[derive(Clone)]
pub struct Storage {
    store: Arc<object_store::aws::AmazonS3>,
    prefix: Option<String>,
    max_object: u64,
    max_signed: Duration,
}

impl std::fmt::Debug for Storage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Storage")
            .field("prefix", &self.prefix)
            .field("max_object_bytes", &self.max_object)
            .finish_non_exhaustive()
    }
}

/// `reqwest` is built with `rustls-no-provider` (so that no second crypto library is compiled in) and refuses to build a client
/// until a rustls provider exists. If the process has none yet, install `ring`, the workspace's provider; if the application
/// installed its own first, leave it alone.
fn ensure_crypto_provider() {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            // Err means another thread installed one in the meantime: equally fine.
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Storage {
    /// Validates `config` and builds the client. **No network call is made**: use [`Storage::check`] for that.
    ///
    /// # Errors
    /// `SWK-E004` for invalid settings or an unreadable/invalid `root_ca_file` (the message names the option, never a value).
    pub fn connect(config: &StorageConfig) -> Result<Self> {
        config.validate()?;
        ensure_crypto_provider();
        let mut client = ClientOptions::new()
            .with_timeout(config.request_timeout())
            .with_connect_timeout(Duration::from_millis(config.connect_timeout_ms))
            .with_allow_http(config.endpoint_is_local_http());
        if let Some(path) = &config.root_ca_file {
            let pem = std::fs::read(path)
                .map_err(|_| invalid_config("storage.root_ca_file", "cannot be read"))?;
            let certificates = object_store::Certificate::from_pem_bundle(&pem).map_err(|_| {
                invalid_config("storage.root_ca_file", "is not a valid PEM certificate")
            })?;
            if certificates.is_empty() {
                return Err(invalid_config(
                    "storage.root_ca_file",
                    "contains no certificate",
                ));
            }
            for certificate in certificates {
                client = client.with_root_certificate(certificate);
            }
        }
        let retry = RetryConfig {
            backoff: object_store::BackoffConfig {
                init_backoff: Duration::from_millis(100),
                max_backoff: Duration::from_secs(5),
                base: 2.0,
            },
            max_retries: config.max_retries as usize,
            retry_timeout: Duration::from_millis(config.retry_timeout_ms),
        };
        let mut builder = AmazonS3Builder::new()
            .with_region(&config.region)
            .with_bucket_name(&config.bucket)
            .with_access_key_id(config.access_key_id.expose())
            .with_secret_access_key(config.secret_access_key.expose())
            .with_virtual_hosted_style_request(!config.path_style)
            .with_client_options(client)
            .with_retry(retry);
        if let Some(endpoint) = &config.endpoint {
            builder = builder.with_endpoint(endpoint);
        }
        let store = builder.build().map_err(|_| {
            invalid_config(
                "storage",
                "the S3 client could not be built from these settings",
            )
        })?;
        Ok(Self {
            store: Arc::new(store),
            prefix: config.key_prefix.clone(),
            max_object: config.max_object_bytes,
            max_signed: Duration::from_secs(config.max_signed_url_seconds.min(MAX_SIGNED_SECONDS)),
        })
    }

    fn path(&self, key: &str) -> Result<Path> {
        validate_key(key)?;
        let full = match &self.prefix {
            Some(prefix) => format!("{prefix}/{key}"),
            None => key.to_owned(),
        };
        Path::parse(&full).map_err(|_| invalid("The key is not valid."))
    }

    fn strip(&self, path: &Path) -> String {
        let text = path.as_ref();
        match &self.prefix {
            Some(prefix) => text
                .strip_prefix(prefix.as_str())
                .map_or(text, |r| r.trim_start_matches('/'))
                .to_owned(),
            None => text.to_owned(),
        }
    }

    fn info(&self, meta: &object_store::ObjectMeta, attributes: Option<&Attributes>) -> ObjectInfo {
        ObjectInfo {
            key: self.strip(&meta.location),
            size: meta.size,
            etag: meta.e_tag.clone(),
            last_modified: meta.last_modified.timestamp(),
            content_type: attributes
                .and_then(|a| a.get(&Attribute::ContentType))
                .map(|v| v.as_ref().to_owned()),
        }
    }

    fn upload_limit(&self, options: &UploadOptions) -> Result<u64> {
        match options.max_bytes {
            Some(0) => Err(invalid("max_bytes must be positive.")),
            Some(limit) => Ok(limit.min(self.max_object)),
            None => Ok(self.max_object),
        }
    }

    fn put_options(options: &UploadOptions) -> Result<PutOptions> {
        let mut attributes = Attributes::new();
        if let Some(content_type) = &options.content_type {
            if !valid_content_type(content_type) {
                return Err(invalid("The content type is not valid."));
            }
            attributes.insert(Attribute::ContentType, content_type.clone().into());
        }
        Ok(PutOptions {
            attributes,
            ..PutOptions::default()
        })
    }

    /// Whether the bucket answers and the credentials work: a `HEAD` of a probe key that may be absent (absence is success).
    /// Usable as a readiness check.
    ///
    /// # Errors
    /// The mapped error (`502` for rejected credentials, `503`/`504` for an unreachable service).
    pub async fn check(&self) -> Result<()> {
        let path = Path::parse(HEALTH_KEY).map_err(|_| invalid("probe key"))?;
        match self.store.head(&path).await {
            Ok(_) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(map_error(&error, "check")),
        }
    }

    /// Stores `body` under `key`, replacing any existing object.
    ///
    /// **Retries and idempotency.** A failed request is retried with backoff; a retry of a `PUT` that actually succeeded on the
    /// server (the response was lost) writes the same bytes again, which is harmless for the same key and content but is **not**
    /// atomic with anything else: there is no conditional write, so two writers of one key race and the last one wins.
    ///
    /// # Errors
    /// `400` for an invalid key or content type, `413` over the limit, the mapped service error otherwise.
    pub async fn put(&self, key: &str, body: Bytes, options: UploadOptions) -> Result<ObjectInfo> {
        let path = self.path(key)?;
        let limit = self.upload_limit(&options)?;
        if body.len() as u64 > limit {
            return Err(too_large(limit));
        }
        let put_options = Self::put_options(&options)?;
        let size = body.len() as u64;
        let result = self
            .store
            .put_opts(&path, PutPayload::from_bytes(body), put_options)
            .await
            .map_err(|e| map_error(&e, "put"))?;
        Ok(ObjectInfo {
            key: key.to_owned(),
            size,
            etag: result.e_tag,
            last_modified: now_unix(),
            content_type: options.content_type,
        })
    }

    /// Stores a stream of unknown length. Up to 8 MiB is sent as one request; beyond that a multipart upload runs with at most
    /// 4 parts in flight, so memory stays near 32 MiB whatever the size. Exceeding the limit **aborts** the upload (no
    /// partial object is left behind) and returns `413`. A body that fails mid-way aborts the upload and returns `400`.
    ///
    /// A streaming upload is not replayed by the retry logic of the stream itself (a stream cannot be rewound); individual
    /// parts are retried.
    ///
    /// # Errors
    /// As [`Storage::put`].
    pub async fn put_stream<S, E>(
        &self,
        key: &str,
        mut body: S,
        options: UploadOptions,
    ) -> Result<ObjectInfo>
    where
        S: Stream<Item = std::result::Result<Bytes, E>> + Unpin,
        E: std::error::Error + Send + Sync + 'static,
    {
        let path = self.path(key)?;
        let limit = self.upload_limit(&options)?;
        let put_options = Self::put_options(&options)?;
        let mut total: u64 = 0;
        let mut buffer = BytesMut::new();
        let mut multipart: Option<WriteMultipart> = None;
        loop {
            let chunk = match body.next().await {
                None => break,
                Some(Ok(chunk)) => chunk,
                Some(Err(_)) => {
                    abort(multipart).await;
                    return Err(AppError::bad_request(
                        "The upload body failed before it was complete.",
                    ));
                }
            };
            total += chunk.len() as u64;
            if total > limit {
                abort(multipart).await;
                return Err(too_large(limit));
            }
            match multipart.as_mut() {
                Some(upload) => {
                    upload.put(chunk);
                    if upload.wait_for_capacity(PARTS_IN_FLIGHT).await.is_err() {
                        abort(multipart).await;
                        return Err(map_error(
                            &object_store::Error::Generic {
                                store: "S3",
                                source: "part upload failed".into(),
                            },
                            "put_stream",
                        ));
                    }
                }
                None => {
                    buffer.extend_from_slice(&chunk);
                    if buffer.len() >= PART_BYTES {
                        let upload = self
                            .store
                            .put_multipart_opts(&path, put_options.attributes.clone().into())
                            .await
                            .map_err(|e| map_error(&e, "put_stream"))?;
                        let mut writer = WriteMultipart::new_with_chunk_size(upload, PART_BYTES);
                        writer.put(buffer.split().freeze());
                        multipart = Some(writer);
                    }
                }
            }
        }
        let etag = match multipart {
            Some(writer) => {
                writer
                    .finish()
                    .await
                    .map_err(|e| map_error(&e, "put_stream"))?
                    .e_tag
            }
            None => {
                self.store
                    .put_opts(&path, PutPayload::from_bytes(buffer.freeze()), put_options)
                    .await
                    .map_err(|e| map_error(&e, "put_stream"))?
                    .e_tag
            }
        };
        Ok(ObjectInfo {
            key: key.to_owned(),
            size: total,
            etag,
            last_modified: now_unix(),
            content_type: options.content_type,
        })
    }

    /// Opens an object for streaming. Refused with `413` **before** the first byte when the object is larger than
    /// the download limit; a service that sends more than it declared is cut off at the limit.
    ///
    /// # Errors
    /// `404` when absent; see [`Storage::put`] for the rest.
    pub async fn get(&self, key: &str) -> Result<ObjectStream> {
        self.get_with_limit(key, self.max_object).await
    }

    /// [`Storage::get`] with a stricter limit.
    ///
    /// # Errors
    /// As [`Storage::get`].
    pub async fn get_with_limit(&self, key: &str, limit: u64) -> Result<ObjectStream> {
        let path = self.path(key)?;
        let limit = limit.min(self.max_object);
        let result = self
            .store
            .get(&path)
            .await
            .map_err(|e| map_error(&e, "get"))?;
        let info = self.info(&result.meta, Some(&result.attributes));
        if info.size > limit {
            return Err(too_large(limit));
        }
        let mut seen: u64 = 0;
        let stream = result
            .into_stream()
            .map(move |chunk| match chunk {
                Ok(bytes) => {
                    seen += bytes.len() as u64;
                    if seen > limit {
                        Err(too_large(limit))
                    } else {
                        Ok(bytes)
                    }
                }
                Err(error) => Err(map_error(&error, "get")),
            })
            .boxed();
        Ok(ObjectStream { info, stream })
    }

    /// Reads a byte range (`start..end`, end exclusive, at most the download limit long).
    ///
    /// # Errors
    /// `400` for an empty/inverted/oversized range, `404` when absent.
    pub async fn get_range(&self, key: &str, range: std::ops::Range<u64>) -> Result<Bytes> {
        let path = self.path(key)?;
        if range.start >= range.end || range.end - range.start > self.max_object {
            return Err(invalid(
                "The range is empty or larger than the download limit.",
            ));
        }
        self.store
            .get_range(&path, range)
            .await
            .map_err(|e| map_error(&e, "get_range"))
    }

    /// Metadata of an object, or `None` when it does not exist.
    ///
    /// # Errors
    /// The mapped service error (absence is not an error).
    pub async fn head(&self, key: &str) -> Result<Option<ObjectInfo>> {
        let path = self.path(key)?;
        match self.store.head(&path).await {
            Ok(meta) => Ok(Some(self.info(&meta, None))),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(map_error(&error, "head")),
        }
    }

    /// Deletes an object. **Idempotent**: deleting a missing key succeeds.
    ///
    /// # Errors
    /// The mapped service error.
    pub async fn delete(&self, key: &str) -> Result<()> {
        let path = self.path(key)?;
        match self.store.delete(&path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(error) => Err(map_error(&error, "delete")),
        }
    }

    fn expiry(&self, expires_in: Duration) -> Result<Duration> {
        if expires_in < Duration::from_secs(1) || expires_in > self.max_signed {
            return Err(invalid(
                "A signed URL must be valid for at least 1 second and at most the configured maximum.",
            ));
        }
        // Whole seconds: SigV4 expiry is an integer (rounded down, never up past the maximum).
        Ok(Duration::from_secs(expires_in.as_secs()))
    }

    /// A URL that lets whoever holds it **download** `key` until it expires, without credentials. It works for a missing key
    /// too (the request then fails with 404): a signature proves permission, not existence.
    ///
    /// # Errors
    /// `400` for an invalid key or an expiry of zero or beyond [`StorageConfig::max_signed_url_seconds`].
    pub async fn presign_get(&self, key: &str, expires_in: Duration) -> Result<PresignedUrl> {
        let path = self.path(key)?;
        let expires_in = self.expiry(expires_in)?;
        let url = self
            .store
            .signed_url(http::Method::GET, &path, expires_in)
            .await
            .map_err(|e| map_error(&e, "presign"))?;
        Ok(PresignedUrl {
            url: url.to_string(),
            method: "GET",
            expires_at: now_unix() + i64::try_from(expires_in.as_secs()).unwrap_or(i64::MAX),
            required_headers: Vec::new(),
        })
    }

    /// Like [`Storage::presign_get`], but the signed URL also carries `response-content-disposition=attachment`, so the
    /// service answers with `Content-Disposition: attachment` and a browser saves the object instead of rendering it.
    /// Use it for anything a user uploaded and another user may open (HTML and SVG would otherwise run script in the
    /// origin that serves the bucket). The parameter is covered by the signature: it cannot be removed or changed.
    ///
    /// Requires a service that honours the `response-content-disposition` query parameter (AWS S3 and most compatible
    /// services do). It does not change the stored `Content-Type`.
    ///
    /// # Errors
    /// As [`Storage::presign_get`].
    pub async fn presign_get_attachment(
        &self,
        key: &str,
        expires_in: Duration,
    ) -> Result<PresignedUrl> {
        let path = self.path(key)?;
        let expires_in = self.expiry(expires_in)?;
        let options = SignedUrlOptions::default()
            .with_query([("response-content-disposition", "attachment")]);
        let url = self
            .store
            .signed_url_opts(http::Method::GET, &path, expires_in, &options)
            .await
            .map_err(|e| map_error(&e, "presign"))?;
        Ok(PresignedUrl {
            url: url.to_string(),
            method: "GET",
            expires_at: now_unix() + i64::try_from(expires_in.as_secs()).unwrap_or(i64::MAX),
            required_headers: Vec::new(),
        })
    }

    /// A URL that lets whoever holds it **upload one specific content** to `key` until it expires.
    ///
    /// The SHA-256 of the content (and the content type, when given) are **signed into the URL** as `x-amz-checksum-sha256` and
    /// `content-type`: the service refuses a request that omits them or sends other values, and S3 itself verifies the body
    /// against the checksum, so the uploader can only store the content whose hash you signed (which also fixes its size).
    /// They are returned in [`PresignedUrl::required_headers`]; give them to the uploader verbatim.
    ///
    /// **What this does not do:** it cannot cap an upload whose content you do not know in advance. A signature cannot carry a
    /// maximum size (that needs an S3 POST policy, which this crate does not offer), and `object_store` refuses to sign
    /// `Content-Length`. For uploads of unknown content go through your own handler and [`Storage::put_stream`], which enforces
    /// the limit. The upload overwrites an existing object; the bytes are not inspected by this process.
    ///
    /// **Pass a fixed `content_type`** for user uploads: without one the uploader chooses the stored `Content-Type`, and
    /// `text/html` or `image/svg+xml` objects served from the bucket's origin run script there. Expiry is enforced by the
    /// service, and the checksum only if the service verifies `x-amz-checksum-sha256`.
    ///
    /// # Errors
    /// `400` for an invalid key, content type or expiry.
    pub async fn presign_put(
        &self,
        key: &str,
        expires_in: Duration,
        sha256: &[u8; 32],
        content_type: Option<&str>,
    ) -> Result<PresignedUrl> {
        let path = self.path(key)?;
        let expires_in = self.expiry(expires_in)?;
        let checksum = base64_standard(sha256);
        let mut options = SignedUrlOptions::default().with_signed_header(
            http::HeaderName::from_static("x-amz-checksum-sha256"),
            http::HeaderValue::from_str(&checksum)
                .map_err(|_| invalid("The checksum is not valid."))?,
        );
        let mut required = vec![("x-amz-checksum-sha256".to_owned(), checksum)];
        if let Some(content_type) = content_type {
            if !valid_content_type(content_type) {
                return Err(invalid("The content type is not valid."));
            }
            let value = http::HeaderValue::from_str(content_type)
                .map_err(|_| invalid("The content type is not valid."))?;
            options = options.with_signed_header(http::header::CONTENT_TYPE, value);
            required.push(("content-type".to_owned(), content_type.to_owned()));
        }
        let url = self
            .store
            .signed_url_opts(http::Method::PUT, &path, expires_in, &options)
            .await
            .map_err(|e| map_error(&e, "presign"))?;
        Ok(PresignedUrl {
            url: url.to_string(),
            method: "PUT",
            expires_at: now_unix() + i64::try_from(expires_in.as_secs()).unwrap_or(i64::MAX),
            required_headers: required,
        })
    }
}

/// Standard base64 with padding (the encoding of `x-amz-checksum-sha256`); 32 bytes in, 44 characters out.
fn base64_standard(bytes: &[u8; 32]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(44);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(char::from(TABLE[(n >> 18) as usize & 63]));
        out.push(char::from(TABLE[(n >> 12) as usize & 63]));
        out.push(if chunk.len() > 1 {
            char::from(TABLE[(n >> 6) as usize & 63])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(TABLE[n as usize & 63])
        } else {
            '='
        });
    }
    out
}

async fn abort(upload: Option<WriteMultipart>) {
    if let Some(upload) = upload {
        if upload.abort().await.is_err() {
            tracing::warn!(
                "aborting a multipart upload failed; the service may keep the incomplete parts until its own lifecycle rule removes them"
            );
        }
    }
}

fn too_large(limit: u64) -> AppError {
    AppError::payload_too_large(usize::try_from(limit).unwrap_or(usize::MAX))
}

fn invalid_config(path: &str, why: &'static str) -> AppError {
    AppError::from_code(
        &steelwake_core::codes::INVALID_CONFIG,
        "The storage configuration is invalid.",
    )
    .with_issue(steelwake_core::FieldIssue::new(path, "invalid", why))
}

/// Registers [`StorageConfig`] and a [`Storage`] provider on `app`. The client is built at `build` (no network call); add
/// [`Storage::check`] to your readiness checks to find out whether the bucket is reachable.
///
/// # Errors
/// Invalid configuration or an already registered provider.
pub fn install(app: &mut App, config: StorageConfig) -> Result<&mut App> {
    config.validate()?;
    app.provide(config)?;
    app.provide_with(|config: Arc<StorageConfig>| async move { Storage::connect(&config) })?;
    Ok(app)
}
