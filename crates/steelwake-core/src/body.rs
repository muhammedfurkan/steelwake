//! The body type shared by requests and responses.

use std::error::Error as StdError;
use std::fmt;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use http_body_util::combinators::UnsyncBoxBody;
use http_body_util::{BodyExt, LengthLimitError, Limited};

use crate::codes;
use crate::error::{AppError, BoxError};

/// Failure while reading or producing a body.
#[derive(Debug)]
#[non_exhaustive]
pub enum BodyError {
    /// The configured byte limit was exceeded.
    LimitExceeded,
    /// The underlying transport or producer failed.
    Read(BoxError),
}

impl fmt::Display for BodyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LimitExceeded => f.write_str("body length limit exceeded"),
            Self::Read(err) => write!(f, "body read failed: {err}"),
        }
    }
}

impl StdError for BodyError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::LimitExceeded => None,
            Self::Read(err) => Some(&**err),
        }
    }
}

/// A type-erased, streaming HTTP body (`Send`, not necessarily `Sync`).
///
/// Empty and in-memory bodies are stored inline: the common case (a small buffered response, a request without a body)
/// costs no heap allocation. Only streams and wrapped bodies are boxed.
pub struct HttpBody {
    repr: Repr,
}

enum Repr {
    Empty,
    /// The bytes that are left to yield; an empty buffer is the end of the stream.
    Bytes(Bytes),
    Json(crate::response::JsonBuffer),
    Boxed(UnsyncBoxBody<Bytes, BodyError>),
}

#[cfg(feature = "server")]
pub(crate) enum WireBody {
    Bytes(Bytes),
    Json(crate::response::JsonBuffer),
}

#[cfg(feature = "server")]
impl std::ops::Deref for WireBody {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Json(buf) => buf.as_ref(),
        }
    }
}

#[cfg(feature = "server")]
impl From<WireBody> for HttpBody {
    fn from(body: WireBody) -> Self {
        match body {
            WireBody::Bytes(bytes) => Self::from_bytes(bytes),
            WireBody::Json(buf) => Self::from(buf),
        }
    }
}

impl From<crate::response::JsonBuffer> for HttpBody {
    fn from(buf: crate::response::JsonBuffer) -> Self {
        Self {
            repr: Repr::Json(buf),
        }
    }
}

impl HttpBody {
    /// An empty body.
    pub fn empty() -> Self {
        Self { repr: Repr::Empty }
    }

    /// A body holding exactly these bytes.
    pub fn from_bytes(bytes: impl Into<Bytes>) -> Self {
        Self {
            repr: Repr::Bytes(bytes.into()),
        }
    }

    #[cfg(feature = "server")]
    pub(crate) fn buffered_len(&self) -> Option<usize> {
        match &self.repr {
            Repr::Empty => Some(0),
            Repr::Bytes(bytes) => Some(bytes.len()),
            Repr::Json(buf) => Some(buf.as_ref().len()),
            Repr::Boxed(_) => None,
        }
    }

    #[cfg(feature = "server")]
    pub(crate) fn into_wire_body(self) -> Result<WireBody, Self> {
        match self.repr {
            Repr::Empty => Ok(WireBody::Bytes(Bytes::new())),
            Repr::Bytes(bytes) => Ok(WireBody::Bytes(bytes)),
            Repr::Json(buf) => Ok(WireBody::Json(buf)),
            Repr::Boxed(_) => Err(self),
        }
    }

    /// The bytes of a body that is held in memory, or the body itself when it streams. Lets a transport that writes
    /// buffered responses itself avoid the asynchronous body interface for them.
    pub(crate) fn into_buffered(self) -> Result<Bytes, Self> {
        match self.repr {
            Repr::Empty => Ok(Bytes::new()),
            Repr::Bytes(bytes) => Ok(bytes),
            Repr::Json(buf) => Ok(buf.into_bytes()),
            repr @ Repr::Boxed(_) => Err(Self { repr }),
        }
    }

    /// Wraps any compatible body, including streaming ones, without buffering it.
    pub fn new<B>(body: B) -> Self
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        Self {
            repr: Repr::Boxed(body.map_err(|e| BodyError::Read(e.into())).boxed_unsync()),
        }
    }

    /// Wraps a body and enforces a byte limit on it in one step (one allocation, where `new(..).limited(..)` needs two).
    /// A body that is already at its end is stored inline: there is nothing to limit.
    pub fn new_limited<B>(body: B, limit: usize) -> Self
    where
        B: Body<Data = Bytes> + Send + 'static,
        B::Error: Into<BoxError>,
    {
        if body.is_end_stream() {
            return Self::empty();
        }
        Self {
            repr: Repr::Boxed(Limited::new(body, limit).map_err(classify).boxed_unsync()),
        }
    }

    /// Enforces a byte limit on the stream; exceeding it yields [`BodyError::LimitExceeded`].
    #[must_use]
    pub fn limited(self, limit: usize) -> Self {
        if matches!(self.repr, Repr::Empty) {
            return self;
        }
        Self {
            repr: Repr::Boxed(Limited::new(self, limit).map_err(classify).boxed_unsync()),
        }
    }

    /// Reads the whole body into memory, failing with `413` past `limit` bytes.
    ///
    /// # Errors
    ///
    /// Returns `413` ([`AppError::payload_too_large`]) when the body exceeds `limit` bytes, and a
    /// `BODY_READ_FAILED` error (with the transport error as its source) when reading the body fails.
    pub async fn read_to_bytes(self, limit: usize) -> Result<Bytes, AppError> {
        match self.into_buffered() {
            Ok(bytes) if bytes.len() <= limit => Ok(bytes),
            Ok(_) => Err(AppError::payload_too_large(limit)),
            Err(stream) => stream.collect_limited(limit).await,
        }
    }

    async fn collect_limited(self, limit: usize) -> Result<Bytes, AppError> {
        match self.limited(limit).collect().await {
            Ok(collected) => Ok(collected.to_bytes()),
            Err(BodyError::LimitExceeded) => Err(AppError::payload_too_large(limit)),
            Err(BodyError::Read(cause)) => Err(AppError::from_code(
                &codes::BODY_READ_FAILED,
                "The request body could not be read.",
            )
            .with_source(cause)),
        }
    }
}

fn classify(err: BoxError) -> BodyError {
    if err.is::<LengthLimitError>() {
        return BodyError::LimitExceeded;
    }
    match err.downcast::<BodyError>() {
        Ok(inner) => *inner,
        Err(other) => BodyError::Read(other),
    }
}

impl Body for HttpBody {
    type Data = Bytes;
    type Error = BodyError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BodyError>>> {
        match &mut self.repr {
            Repr::Empty => Poll::Ready(None),
            Repr::Bytes(bytes) => {
                Poll::Ready((!bytes.is_empty()).then(|| Ok(Frame::data(std::mem::take(bytes)))))
            }
            Repr::Json(buf) => {
                Poll::Ready((!buf.as_ref().is_empty()).then(|| Ok(Frame::data(buf.take_bytes()))))
            }
            Repr::Boxed(boxed) => Pin::new(boxed).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match &self.repr {
            Repr::Empty => true,
            Repr::Bytes(bytes) => bytes.is_empty(),
            Repr::Json(buf) => buf.as_ref().is_empty(),
            Repr::Boxed(boxed) => boxed.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match &self.repr {
            Repr::Empty => SizeHint::with_exact(0),
            Repr::Bytes(bytes) => SizeHint::with_exact(bytes.len() as u64),
            Repr::Json(buf) => SizeHint::with_exact(buf.as_ref().len() as u64),
            Repr::Boxed(boxed) => boxed.size_hint(),
        }
    }
}

impl fmt::Debug for HttpBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpBody")
            .field("size_hint", &self.size_hint())
            .finish()
    }
}

impl Default for HttpBody {
    fn default() -> Self {
        Self::empty()
    }
}

impl From<Bytes> for HttpBody {
    fn from(value: Bytes) -> Self {
        Self::from_bytes(value)
    }
}

impl From<String> for HttpBody {
    fn from(value: String) -> Self {
        Self::from_bytes(value)
    }
}

impl From<&'static str> for HttpBody {
    fn from(value: &'static str) -> Self {
        Self::from_bytes(Bytes::from_static(value.as_bytes()))
    }
}

impl From<Vec<u8>> for HttpBody {
    fn from(value: Vec<u8>) -> Self {
        Self::from_bytes(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::Full;
    use std::task::Poll;

    #[tokio::test]
    async fn inline_bodies_report_their_size_and_yield_their_bytes_once() {
        let empty = HttpBody::empty();
        assert!(empty.is_end_stream());
        assert_eq!(empty.size_hint().exact(), Some(0));
        assert!(empty.collect().await.unwrap().to_bytes().is_empty());

        let full = HttpBody::from("hello");
        assert!(!full.is_end_stream());
        assert_eq!(full.size_hint().exact(), Some(5));
        assert_eq!(full.collect().await.unwrap().to_bytes(), "hello");

        // A zero-length buffer is the end of the stream from the start, like `Empty`.
        assert!(HttpBody::from_bytes(Bytes::new()).is_end_stream());
    }

    #[tokio::test]
    async fn new_limited_keeps_the_limit_for_streams_and_skips_empty_bodies() {
        let at_limit = HttpBody::new_limited(Full::new(Bytes::from_static(b"12345")), 5);
        assert_eq!(at_limit.collect().await.unwrap().to_bytes(), "12345");

        let over = HttpBody::new_limited(Full::new(Bytes::from_static(b"123456")), 5);
        assert!(matches!(
            over.collect().await,
            Err(BodyError::LimitExceeded)
        ));

        // Nothing to read, nothing to limit: stored inline, with a zero limit even.
        let nothing = HttpBody::new_limited(http_body_util::Empty::<Bytes>::new(), 0);
        assert!(nothing.is_end_stream());
        assert!(matches!(nothing.repr, Repr::Empty));
    }

    #[tokio::test]
    async fn read_to_bytes_applies_the_same_limit_to_inline_and_streamed_bodies() {
        let bytes = Bytes::from_static(b"hello");
        let inline = HttpBody::from_bytes(bytes.clone());
        let streamed = HttpBody::new(Full::new(bytes.clone()));
        assert_eq!(inline.read_to_bytes(5).await.unwrap(), bytes);
        assert_eq!(streamed.read_to_bytes(5).await.unwrap(), bytes);
        let inline = HttpBody::from_bytes(bytes.clone());
        let streamed = HttpBody::new(Full::new(bytes));
        assert_eq!(inline.read_to_bytes(4).await.unwrap_err().status(), 413);
        assert_eq!(streamed.read_to_bytes(4).await.unwrap_err().status(), 413);
        assert!(HttpBody::empty().read_to_bytes(0).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn limited_wraps_a_non_empty_body_and_leaves_an_empty_one_alone() {
        assert!(matches!(HttpBody::empty().limited(1).repr, Repr::Empty));
        let over = HttpBody::from("abcdef").limited(3);
        assert!(matches!(
            over.collect().await,
            Err(BodyError::LimitExceeded)
        ));
    }

    #[test]
    fn only_streams_refuse_to_be_taken_as_bytes() {
        assert!(HttpBody::empty().into_buffered().unwrap().is_empty());
        assert_eq!(HttpBody::from("abc").into_buffered().unwrap(), "abc");
        let stream = HttpBody::new_limited(Full::new(Bytes::from_static(b"abc")), 10);
        let back = stream.into_buffered().expect_err("a wrapped body streams");
        assert_eq!(back.size_hint().exact(), Some(3));
    }

    #[test]
    fn polling_an_exhausted_inline_body_stays_at_the_end() {
        let waker = futures_util::task::noop_waker();
        let mut cx = TaskContext::from_waker(&waker);
        let mut body = HttpBody::from("x");
        assert!(matches!(
            Pin::new(&mut body).poll_frame(&mut cx),
            Poll::Ready(Some(Ok(_)))
        ));
        assert!(matches!(
            Pin::new(&mut body).poll_frame(&mut cx),
            Poll::Ready(None)
        ));
        assert!(body.is_end_stream());
    }
}
