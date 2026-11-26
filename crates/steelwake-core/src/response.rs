//! Responses and the [`IntoResponse`] conversion.

use std::borrow::Cow;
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
        let mut res = Self::new(HttpBody::from(text.into()));
        res.inner.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        res
    }

    /// Serialises `value` eagerly into a `200 OK` `application/json` response.
    ///
    /// Serialisation failure is an internal error (`500`), not a panic.
    ///
    /// # Errors
    ///
    /// Returns a `500` internal error if `value` cannot be serialised to JSON.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self> {
        let bytes = serde_json::to_vec(value).map_err(|err| {
            AppError::internal(err).with_detail("The response could not be serialised.")
        })?;
        let mut res = Self::new(HttpBody::from(bytes));
        res.inner.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        Ok(res)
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
        Response::text(self)
    }
}

impl IntoResponse for String {
    fn into_response(self) -> Response {
        Response::text(self)
    }
}

impl IntoResponse for Cow<'static, str> {
    fn into_response(self) -> Response {
        Response::text(self.into_owned())
    }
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
