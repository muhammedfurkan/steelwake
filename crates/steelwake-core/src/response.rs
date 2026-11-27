//! Responses and the [`IntoResponse`] conversion.

use std::borrow::Cow;
use std::cell::RefCell;
use std::convert::Infallible;

use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use serde::Serialize;

use crate::body::HttpBody;
use crate::error::{AppError, Result};

/// An HTTP response produced by a handler.
///
/// An error converted into a `Response` stays pending until the service
/// boundary, where it is rendered as problem+json with the request ID.
#[derive(Debug)]
pub struct Response {
    inner: http::Response<HttpBody>,
    error: Option<AppError>,
}

impl Response {
    /// A `200 OK` response with the given body and no content type.
    pub fn new(body: impl Into<HttpBody>) -> Self {
        Self {
            inner: http::Response::new(body.into()),
            error: None,
        }
    }

    /// A body-less response with the given status.
    pub fn empty(status: StatusCode) -> Self {
        let mut res = Self::new(HttpBody::empty());
        *res.inner.status_mut() = status;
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
        Ok(Self::typed(HttpBody::from(bytes), "application/json"))
    }

    pub(crate) fn typed(body: HttpBody, mime: &'static str) -> Self {
        let mut res = Self::new(body);
        *res.headers_mut() = single_content_type(mime);
        res
    }

    /// Replaces the status.
    #[must_use]
    pub fn with_status(mut self, status: StatusCode) -> Self {
        *self.inner.status_mut() = status;
        self
    }

    /// Sets a header, replacing any existing value.
    #[must_use]
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.inner.headers_mut().insert(name, value);
        self
    }

    /// The status code.
    pub fn status(&self) -> StatusCode {
        self.inner.status()
    }

    /// The headers.
    pub fn headers(&self) -> &HeaderMap {
        self.inner.headers()
    }

    /// Mutable headers.
    pub fn headers_mut(&mut self) -> &mut HeaderMap {
        self.inner.headers_mut()
    }

    /// Builds a response from an `http::Response`.
    pub fn from_http(inner: http::Response<HttpBody>) -> Self {
        Self { inner, error: None }
    }

    /// Unwraps into the `http::Response`. A pending error is dropped; use only
    /// where the service boundary has already rendered it.
    pub fn into_http(self) -> http::Response<HttpBody> {
        self.inner
    }

    pub(crate) fn from_error(error: AppError) -> Self {
        let mut res = Self::empty(error.status());
        res.error = Some(error);
        res
    }

    pub(crate) fn take_error(&mut self) -> Option<AppError> {
        self.error.take()
    }

    pub(crate) fn parts_mut(&mut self) -> &mut http::Response<HttpBody> {
        &mut self.inner
    }
}

/// Large buffers are handed to the response instead of being kept on the worker thread.
const JSON_SCRATCH_LIMIT: usize = 8 * 1024;

thread_local! {
    static JSON_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Serialises small JSON responses with one allocation for the finished body.
/// A re-entrant serializer uses its own buffer.
pub(crate) fn serialize_json<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Bytes> {
    JSON_SCRATCH
        .try_with(|cell| {
            let Ok(mut scratch) = cell.try_borrow_mut() else {
                return serde_json::to_vec(value).map(Bytes::from);
            };
            // Own the buffer during serialization so a panicking serializer drops it.
            let mut buffer = std::mem::take(&mut *scratch);
            buffer.clear();
            let result = serde_json::to_writer(&mut buffer, value);
            if buffer.capacity() > JSON_SCRATCH_LIMIT {
                return result.map(|()| Bytes::from(buffer));
            }
            let body = result.map(|()| Bytes::copy_from_slice(&buffer));
            *scratch = buffer;
            body
        })
        .unwrap_or_else(|_| serde_json::to_vec(value).map(Bytes::from))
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

thread_local! {
    static EMPTY_HEADERS: std::cell::Cell<Option<HeaderMap>> = const { std::cell::Cell::new(None) };
}

pub(crate) fn single_content_type(mime: &'static str) -> HeaderMap {
    let mut headers = EMPTY_HEADERS
        .try_with(std::cell::Cell::take)
        .ok()
        .flatten()
        .unwrap_or_default();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers
}

#[cfg(feature = "server")]
pub(crate) fn recycle_headers(mut headers: HeaderMap) {
    if headers.capacity() <= 16 {
        headers.clear();
        let _ = EMPTY_HEADERS.try_with(|slot| slot.set(Some(headers)));
    }
}

fn plain_text(body: HttpBody) -> Response {
    Response::typed(body, "text/plain; charset=utf-8")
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
            *res.inner.status_mut() = status;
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
        JSON_SCRATCH.with_borrow(|buf| assert!(buf.capacity() <= JSON_SCRATCH_LIMIT));
        assert_eq!(serialize_json(&"next").unwrap(), r#""next""#);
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
        assert_eq!(response, r#"["start","[\"middle\"]","end"]"#);
    }
}
