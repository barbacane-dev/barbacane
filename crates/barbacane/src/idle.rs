//! Bounds on how long a connection may hold a slot without a request.
//!
//! hyper's header deadline runs once a request has started, and protocol
//! detection reads a connection's first bytes with no deadline of its own, so
//! a connection that sends nothing would be held forever. An HTTP/2
//! connection that only answers pings would be too. [`FirstByteDeadline`]
//! closes the first, [`Activity`] tells the serving loop when to close the
//! second. [`HoldingBody`] keeps a request's place under the cap on requests
//! in flight until its response is sent.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// An I/O stream whose first byte must arrive within a deadline; a read that
/// waits past it fails with [`io::ErrorKind::TimedOut`], which ends the
/// connection. Reads after the first byte have no deadline here.
pub struct FirstByteDeadline<T> {
    inner: T,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<T> FirstByteDeadline<T> {
    pub fn new(inner: T, within: Duration) -> Self {
        Self {
            inner,
            deadline: Some(Box::pin(tokio::time::sleep(within))),
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for FirstByteDeadline<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(result) => {
                if buf.filled().len() > before {
                    this.deadline = None;
                }
                Poll::Ready(result)
            }
            Poll::Pending => {
                if let Some(deadline) = this.deadline.as_mut() {
                    if deadline.as_mut().poll(cx).is_ready() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "no request within the keep-alive timeout",
                        )));
                    }
                }
                Poll::Pending
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for FirstByteDeadline<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

/// The requests in flight on one connection, and when the last one ended.
pub struct Activity {
    in_flight: AtomicUsize,
    opened: Instant,
    /// Milliseconds from `opened` to the end of the last request.
    last_ms: AtomicU64,
}

impl Activity {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            in_flight: AtomicUsize::new(0),
            opened: Instant::now(),
            last_ms: AtomicU64::new(0),
        })
    }

    /// Records a request until the returned guard is dropped.
    pub fn request(self: &Arc<Self>) -> RequestGuard {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        RequestGuard(Arc::clone(self))
    }

    /// How long the connection has had no request in flight; `None` while
    /// one is.
    pub fn idle_for(&self) -> Option<Duration> {
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let last = Duration::from_millis(self.last_ms.load(Ordering::SeqCst));
        Some(self.opened.elapsed().saturating_sub(last))
    }
}

/// A request in flight on a connection; see [`Activity::request`].
pub struct RequestGuard(Arc<Activity>);

impl Drop for RequestGuard {
    fn drop(&mut self) {
        let elapsed = u64::try_from(self.0.opened.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.0.last_ms.store(elapsed, Ordering::SeqCst);
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A response body that keeps `held` alive until the body is finished or
/// dropped, so what a request holds lasts as long as its streamed response.
pub struct HoldingBody<B, T> {
    body: B,
    _held: T,
}

impl<B, T> HoldingBody<B, T> {
    pub fn new(body: B, held: T) -> Self {
        Self { body, _held: held }
    }
}

impl<B: hyper::body::Body + Unpin, T: Unpin> hyper::body::Body for HoldingBody<B, T> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}

/// How often a serving loop checks a connection against `timeout`.
pub fn check_period(timeout: Duration) -> Duration {
    (timeout / 4).clamp(Duration::from_millis(100), Duration::from_secs(5))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// The permit a request is admitted with is given back when its response
    /// body is done with, not when the response head is.
    #[tokio::test]
    async fn a_held_permit_is_released_with_the_body() {
        use http_body_util::BodyExt;

        let cap = Arc::new(tokio::sync::Semaphore::new(1));
        let permit = Arc::clone(&cap).try_acquire_owned().expect("a permit");
        let mut body = HoldingBody::new(
            http_body_util::Full::new(bytes::Bytes::from_static(b"streamed")),
            permit,
        );
        assert_eq!(cap.available_permits(), 0);
        let frame = body.frame().await.expect("a frame").expect("data");
        assert_eq!(frame.into_data().expect("data").as_ref(), b"streamed");
        assert_eq!(cap.available_permits(), 0, "released before the body ended");
        drop(body);
        assert_eq!(cap.available_permits(), 1);
    }

    #[tokio::test]
    async fn a_stream_that_sends_nothing_times_out() {
        let (client, server) = tokio::io::duplex(64);
        let mut stream = FirstByteDeadline::new(server, Duration::from_millis(50));
        let mut buf = [0u8; 8];
        let err = stream.read(&mut buf).await.expect_err("timed out");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        drop(client);
    }

    #[tokio::test]
    async fn the_deadline_ends_with_the_first_byte() {
        let (mut client, server) = tokio::io::duplex(64);
        let mut stream = FirstByteDeadline::new(server, Duration::from_millis(50));
        client.write_all(b"G").await.expect("write");
        let mut buf = [0u8; 8];
        assert_eq!(stream.read(&mut buf).await.expect("first byte"), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.write_all(b"ET").await.expect("write");
        assert_eq!(stream.read(&mut buf).await.expect("later bytes"), 2);
    }

    #[test]
    fn a_connection_is_idle_only_without_a_request() {
        let activity = Activity::new();
        let guard = activity.request();
        assert!(activity.idle_for().is_none());
        drop(guard);
        assert!(activity.idle_for().is_some());
    }
}
