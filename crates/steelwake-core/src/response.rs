//! Responses and the [`IntoResponse`] conversion.

use std::borrow::Cow;
use std::cell::RefCell;
use std::convert::Infallible;
use std::fmt;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use serde::Serialize;

use crate::body::HttpBody;
use crate::error::{AppError, Result};
use crate::secret::RedactedHeaders;

/// An HTTP response produced by a handler.
///
/// An error converted into a `Response` stays pending until the service
/// boundary, where it is rendered as problem+json with the request ID.
///
/// `Debug` never prints the values of `Set-Cookie`, `Authorization`, `Proxy-Authorization` or `Cookie` headers.
pub struct Response {
    body: HttpBody,
    status: StatusCode,
    parts: Option<Box<http::response::Parts>>,
    error: Option<AppError>,
    standard: Option<ContentType>,
}

impl fmt::Debug for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut shown = f.debug_struct("Response");
        shown.field("status", &self.status);
        if let Some(parts) = &self.parts {
            shown.field("headers", &RedactedHeaders(&parts.headers));
        }
        shown
            .field("body", &self.body)
            .field("error", &self.error)
            .field("standard", &self.standard)
            .finish_non_exhaustive()
    }
}

impl Response {
    /// A `200 OK` response with the given body and no content type.
    pub fn new(body: impl Into<HttpBody>) -> Self {
        Self {
            body: body.into(),
            status: StatusCode::OK,
            parts: None,
            error: None,
            standard: None,
        }
    }

    /// A body-less response with the given status.
    pub fn empty(status: StatusCode) -> Self {
        let mut res = Self::new(HttpBody::empty());
        res.status = status;
        res
    }

    /// A `200 OK` `text/plain; charset=utf-8` response.
    pub fn text(text: impl Into<String>) -> Self {
        plain_text(HttpBody::from(text.into()))
    }

    /// Serialises `value` eagerly into a `200 OK` `application/json` response.
    ///
    /// Serialisation failure is an internal error (`500`), not a panic.
    ///
    /// # Errors
    ///
    /// Returns a `500` internal error if `value` cannot be serialised to JSON.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self> {
        let bytes = serialize_json(value).map_err(|err| {
            AppError::internal(err).with_detail("The response could not be serialised.")
        })?;
        Ok(Self::typed(HttpBody::from(bytes), ContentType::Json))
    }

    pub(crate) fn typed(body: HttpBody, mime: ContentType) -> Self {
        let mut res = Self::new(body);
        res.standard = Some(mime);
        res
    }

    /// Replaces the status.
    #[must_use]
    pub fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    /// Sets a header, replacing any existing value.
    #[must_use]
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers_mut().insert(name, value);
        self
    }

    /// The status code.
    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The headers.
    pub fn headers(&self) -> &HeaderMap {
        match self.standard {
            Some(kind) => kind.headers(),
            None => {
                static EMPTY: std::sync::OnceLock<HeaderMap> = std::sync::OnceLock::new();
                self.parts
                    .as_ref()
                    .map_or_else(|| EMPTY.get_or_init(HeaderMap::new), |p| &p.headers)
            }
        }
    }

    /// Mutable headers.
    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        let parts = self
            .parts
            .get_or_insert_with(|| Box::new(http::Response::new(()).into_parts().0));
        if let Some(kind) = self.standard.take() {
            parts.headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(kind.as_str()),
            );
        }
        &mut parts.headers
    }

    /// Builds a response from an `http::Response`.
    pub fn from_http(inner: http::Response<HttpBody>) -> Self {
        let (parts, body) = inner.into_parts();
        Self {
            status: parts.status,
            body,
            parts: Some(Box::new(parts)),
            error: None,
            standard: None,
        }
    }

    /// Unwraps into the `http::Response`. A pending error is dropped; use only
    /// where the service boundary has already rendered it.
    pub fn into_http(self) -> http::Response<HttpBody> {
        let mut response = match self.parts {
            Some(parts) => http::Response::from_parts(*parts, self.body),
            None => http::Response::new(self.body),
        };
        *response.status_mut() = self.status;
        if let Some(kind) = self.standard {
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(kind.as_str()),
            );
        }
        response
    }

    #[cfg(feature = "server")]
    pub(crate) fn into_standard(
        mut self,
    ) -> Result<(StatusCode, ContentType, crate::body::WireBody), Self> {
        if let Some(kind) = self.standard {
            if self.parts.is_none()
                && !self.status.is_informational()
                && self.status != StatusCode::NO_CONTENT
                && self.status != StatusCode::NOT_MODIFIED
                && self.status.canonical_reason().is_some()
            {
                match self.body.into_wire_body() {
                    Ok(bytes) => return Ok((self.status, kind, bytes)),
                    Err(body) => self.body = body,
                }
            }
        }
        Err(self)
    }

    pub(crate) fn from_error(error: AppError) -> Self {
        let mut res = Self::empty(error.status());
        res.error = Some(error);
        res
    }

    pub(crate) fn take_error(&mut self) -> Option<AppError> {
        self.error.take()
    }

    pub(crate) fn set_problem(
        &mut self,
        status: StatusCode,
        mut headers: HeaderMap,
        body: JsonBuffer,
    ) {
        self.standard = if headers.is_empty() {
            Some(ContentType::Problem)
        } else {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(ContentType::Problem.as_str()),
            );
            None
        };
        self.status = status;
        if !headers.is_empty() || self.parts.is_some() {
            self.parts
                .get_or_insert_with(|| Box::new(http::Response::new(()).into_parts().0))
                .headers = headers;
        }
        self.body = HttpBody::from(body);
    }
}

/// Large buffers are handed to the response instead of being kept on the worker thread.
const JSON_SCRATCH_LIMIT: usize = 8 * 1024;

thread_local! {
    static JSON_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Owns serialized bytes until the transport has finished the write. Re-entrant and
/// concurrent responses always own different vectors.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct JsonBuffer(pub(crate) Vec<u8>);

impl JsonBuffer {
    pub(crate) fn new(size: usize) -> Self {
        let mut buf = JSON_SCRATCH.try_with(RefCell::take).unwrap_or_default();
        buf.reserve(size);
        Self(buf)
    }

    pub(crate) fn take_bytes(&mut self) -> Bytes {
        Bytes::from(std::mem::take(&mut self.0))
    }

    pub(crate) fn into_bytes(mut self) -> Bytes {
        self.take_bytes()
    }
}

impl AsRef<[u8]> for JsonBuffer {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl std::ops::Deref for JsonBuffer {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

impl Drop for JsonBuffer {
    fn drop(&mut self) {
        if (1..=JSON_SCRATCH_LIMIT).contains(&self.0.capacity()) {
            self.0.clear();
            let _ = JSON_SCRATCH.try_with(|slot| slot.replace(std::mem::take(&mut self.0)));
        }
    }
}

pub(crate) fn serialize_json<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<JsonBuffer> {
    let mut buffer = JsonBuffer::new(128);
    serde_json::to_writer(&mut buffer.0, value)?;
    Ok(buffer)
}

/// Converts a value into a [`Response`].
pub trait IntoResponse {
    /// Performs the conversion.
    fn into_response(self) -> Response;
}

impl IntoResponse for Response {
    fn into_response(self) -> Response {
        self
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        Response::from_error(self)
    }
}

impl IntoResponse for Infallible {
    fn into_response(self) -> Response {
        match self {}
    }
}

impl IntoResponse for () {
    fn into_response(self) -> Response {
        Response::empty(StatusCode::NO_CONTENT)
    }
}

impl IntoResponse for StatusCode {
    fn into_response(self) -> Response {
        Response::empty(self)
    }
}

impl IntoResponse for &'static str {
    fn into_response(self) -> Response {
        plain_text(HttpBody::from_bytes(Bytes::from_static(self.as_bytes())))
    }
}

impl IntoResponse for String {
    fn into_response(self) -> Response {
        Response::text(self)
    }
}

impl IntoResponse for Cow<'static, str> {
    fn into_response(self) -> Response {
        match self {
            Cow::Borrowed(text) => text.into_response(),
            Cow::Owned(text) => text.into_response(),
        }
    }
}

/// Framework-generated content types have a shared read-only map until a caller edits headers.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ContentType {
    Text,
    Json,
    Problem,
}

impl ContentType {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text/plain; charset=utf-8",
            Self::Json => "application/json",
            Self::Problem => "application/problem+json",
        }
    }

    fn headers(self) -> &'static HeaderMap {
        use std::sync::OnceLock;
        static MAPS: [OnceLock<HeaderMap>; 3] = [const { OnceLock::new() }; 3];
        MAPS[self as usize].get_or_init(|| {
            let mut map = HeaderMap::new();
            map.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(self.as_str()),
            );
            map
        })
    }
}

fn plain_text(body: HttpBody) -> Response {
    Response::typed(body, ContentType::Text)
}

impl IntoResponse for Bytes {
    fn into_response(self) -> Response {
        octet_stream(HttpBody::from_bytes(self))
    }
}

impl IntoResponse for Vec<u8> {
    fn into_response(self) -> Response {
        octet_stream(HttpBody::from_bytes(self))
    }
}

fn octet_stream(body: HttpBody) -> Response {
    Response::new(body).with_header(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    )
}

impl<T: IntoResponse, E: IntoResponse> IntoResponse for std::result::Result<T, E> {
    fn into_response(self) -> Response {
        match self {
            Ok(ok) => ok.into_response(),
            Err(err) => err.into_response(),
        }
    }
}

impl<T: IntoResponse> IntoResponse for (StatusCode, T) {
    fn into_response(self) -> Response {
        let (status, inner) = self;
        let mut res = inner.into_response();
        // An error response keeps the status decided by the error.
        if res.error.is_none() {
            res.status = status;
        }
        res
    }
}

/// JSON response wrapper: serialises `T` with `serde_json`, `200` by default.
///
/// Serialisation failure becomes a sanitised `500`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Json<T>(pub T);

impl<T: Serialize> IntoResponse for Json<T> {
    fn into_response(self) -> Response {
        match Response::json(&self.0) {
            Ok(res) => res,
            Err(err) => err.into_response(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_large_json_body_does_not_keep_its_buffer_on_the_thread() {
        let large = "y".repeat(JSON_SCRATCH_LIMIT * 3);
        let body = serialize_json(&large).unwrap();
        assert_eq!(body.as_ref(), serde_json::to_vec(&large).unwrap());
        drop(body);
        JSON_SCRATCH.with_borrow(|buf| assert!(buf.capacity() <= JSON_SCRATCH_LIMIT));
        assert_eq!(serialize_json(&"next").unwrap().as_ref(), br#""next""#);
    }

    #[test]
    fn custom_response_metadata_survives_status_and_header_edits() {
        let mut original = http::Response::builder()
            .version(http::Version::HTTP_10)
            .header("x-old", "one")
            .body(HttpBody::from("body"))
            .unwrap();
        original.extensions_mut().insert(17_u32);
        let response = Response::from_http(original)
            .with_status(StatusCode::ACCEPTED)
            .with_header(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/custom"),
            )
            .into_http();
        assert_eq!(response.version(), http::Version::HTTP_10);
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(response.headers()["x-old"], "one");
        assert_eq!(response.headers()[header::CONTENT_TYPE], "text/custom");
        assert_eq!(response.extensions().get::<u32>(), Some(&17));
    }

    #[test]
    fn editing_a_typed_responses_headers_only_affects_that_response() {
        let mut first = Json(1).into_response();
        let other = Json(2).into_response();
        assert_eq!(first.headers()[header::CONTENT_TYPE], "application/json");
        first.headers_mut().clear();
        assert!(first.into_http().headers().is_empty());
        assert_eq!(
            other.into_http().headers()[header::CONTENT_TYPE],
            "application/json"
        );
        let custom = "hello".into_response().with_header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/custom"),
        );
        assert_eq!(
            custom.into_http().headers()[header::CONTENT_TYPE],
            "text/custom"
        );
    }

    #[test]
    fn another_json_response_cannot_overwrite_a_live_body() {
        let held = serialize_json(&[1, 2]).unwrap();
        for value in 0..32 {
            drop(serialize_json(&[value; 8]).unwrap());
        }
        assert_eq!(&*held, b"[1,2]");
    }

    #[test]
    fn nested_json_serialization_keeps_both_responses_intact() {
        struct Nested;

        impl Serialize for Nested {
            fn serialize<S: serde::Serializer>(
                &self,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                let inner = serialize_json(&["middle"]).map_err(serde::ser::Error::custom)?;
                let json = std::str::from_utf8(&inner).map_err(serde::ser::Error::custom)?;
                serializer.serialize_str(json)
            }
        }

        let response = serialize_json(&("start", Nested, "end")).unwrap();
        assert_eq!(response.as_ref(), br#"["start","[\"middle\"]","end"]"#);
    }
}
