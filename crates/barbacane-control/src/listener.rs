//! The control plane's HTTP listener: HTTP/1.1 with WebSocket upgrades, and
//! HTTP/2, at most [`Limits::max_connections`] connections, and a deadline for
//! each request's headers and for a connection's first byte. A connection with
//! no request in flight for [`Limits::header_read_timeout`] is closed, so a
//! client cannot hold sockets by sending nothing, part of the HTTP/2 preface,
//! headers slowly, or nothing after its last request.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Router;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto;
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;

/// The bounds a listener serves within.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Connections served at once; one past it is closed as soon as it is
    /// accepted.
    pub max_connections: usize,
    /// How long a request's headers, and a connection's first byte, may take
    /// to arrive; an idle keep-alive connection is closed after it too.
    pub header_read_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 4096,
            header_read_timeout: Duration::from_secs(30),
        }
    }
}

/// Serve `app` on `listener` within `limits` until `shutdown` completes, then
/// let open connections finish for at most `grace`.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    limits: Limits,
    shutdown: impl Future<Output = ()>,
    grace: Duration,
) {
    let permits = Arc::new(tokio::sync::Semaphore::new(limits.max_connections));
    let (stopping, stopped) = tokio::sync::watch::channel(false);
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
            tracing::warn!(%peer, "connection limit reached; dropping connection");
            continue;
        };
        let io = TokioIo::new(FirstByteDeadline::new(stream, limits.header_read_timeout));
        let activity = Activity::new();
        let service = {
            let activity = Arc::clone(&activity);
            let inner = TowerToHyperService::new(app.clone());
            hyper::service::service_fn(move |req| {
                let request = activity.request();
                let response = hyper::service::Service::call(&inner, req);
                async move {
                    let response = response.await;
                    drop(request);
                    response
                }
            })
        };
        let mut stopped = stopped.clone();
        let idle_limit = limits.header_read_timeout;
        tokio::spawn(async move {
            let _permit = permit;
            let mut builder = auto::Builder::new(TokioExecutor::new());
            builder
                .http1()
                .timer(TokioTimer::new())
                .header_read_timeout(idle_limit);
            // A peer that stops answering pings is closed, including one that
            // leaves a graceful shutdown waiting for its acknowledgement.
            builder
                .http2()
                .timer(TokioTimer::new())
                .keep_alive_interval(Some(idle_limit))
                .keep_alive_timeout(idle_limit);
            let connection = builder.serve_connection_with_upgrades(io, service);
            tokio::pin!(connection);
            let mut idle_check = tokio::time::interval(check_period(idle_limit));
            let mut closing = false;
            loop {
                tokio::select! {
                    result = connection.as_mut() => {
                        if let Err(e) = result {
                            tracing::debug!(error = %e, "connection ended with an error");
                        }
                        break;
                    }
                    changed = stopped.changed(), if !closing => {
                        if changed.is_err() || *stopped.borrow() {
                            closing = true;
                            connection.as_mut().graceful_shutdown();
                        }
                    }
                    _ = idle_check.tick(), if !closing => {
                        if activity.idle_for().is_some_and(|idle| idle >= idle_limit) {
                            closing = true;
                            connection.as_mut().graceful_shutdown();
                        }
                    }
                }
            }
        });
    }
    let _ = stopping.send(true);
    // Every connection holds a permit until it ends.
    let all = u32::try_from(limits.max_connections).unwrap_or(u32::MAX);
    if tokio::time::timeout(grace, permits.acquire_many(all))
        .await
        .is_err()
    {
        tracing::warn!("Connections still open after the shutdown grace period; stopping");
    }
}

/// When a connection last had a request in flight. A connection that has
/// had none for the idle limit is closed: one that sent part of the HTTP/2
/// preface, a bare preface, or nothing after its last response.
struct Activity {
    in_flight: AtomicUsize,
    opened: Instant,
    /// Milliseconds from `opened` to the end of the last request.
    last_ms: AtomicU64,
}

impl Activity {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            in_flight: AtomicUsize::new(0),
            opened: Instant::now(),
            last_ms: AtomicU64::new(0),
        })
    }

    /// Records a request until the returned guard is dropped.
    fn request(self: &Arc<Self>) -> RequestGuard {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        RequestGuard(Arc::clone(self))
    }

    /// How long the connection has had no request in flight; `None` while
    /// one is.
    fn idle_for(&self) -> Option<Duration> {
        if self.in_flight.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let last = Duration::from_millis(self.last_ms.load(Ordering::SeqCst));
        Some(self.opened.elapsed().saturating_sub(last))
    }
}

/// A request in flight on a connection; see [`Activity::request`].
struct RequestGuard(Arc<Activity>);

impl Drop for RequestGuard {
    fn drop(&mut self) {
        let elapsed = u64::try_from(self.0.opened.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.0.last_ms.store(elapsed, Ordering::SeqCst);
        self.0.in_flight.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How often a connection checks its idle time: a quarter of the limit,
/// between 100 ms and 5 s.
fn check_period(limit: Duration) -> Duration {
    (limit / 4).clamp(Duration::from_millis(100), Duration::from_secs(5))
}

/// An I/O stream whose first byte must arrive within a deadline; a read that
/// waits past it fails, which ends the connection.
struct FirstByteDeadline<T> {
    inner: T,
    deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<T> FirstByteDeadline<T> {
    fn new(inner: T, within: Duration) -> Self {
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
                            "no request within the header read timeout",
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn started(limits: Limits) -> (std::net::SocketAddr, tokio::sync::oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/health", get(|| async { "ok" }))
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    "slow"
                }),
            );
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(serve(
            listener,
            app,
            limits,
            async move {
                let _ = stopped.await;
            },
            Duration::from_secs(1),
        ));
        (addr, stop)
    }

    /// Whether the server closes `socket` within `within`.
    async fn closed_within(socket: &mut TcpStream, within: Duration) -> bool {
        tokio::time::timeout(within, async {
            let mut buf = [0u8; 1024];
            loop {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
            }
        })
        .await
        .is_ok()
    }

    fn short() -> Limits {
        Limits {
            max_connections: 8,
            header_read_timeout: Duration::from_millis(500),
        }
    }

    #[tokio::test]
    async fn a_connection_that_sends_nothing_or_half_a_request_is_closed() {
        let (addr, _stop) = started(short()).await;
        let mut silent = TcpStream::connect(addr).await.unwrap();
        let mut partial = TcpStream::connect(addr).await.unwrap();
        partial
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\n")
            .await
            .unwrap();
        assert!(
            closed_within(&mut silent, Duration::from_secs(5)).await,
            "a silent connection stayed open"
        );
        assert!(
            closed_within(&mut partial, Duration::from_secs(5)).await,
            "a half-sent request stayed open"
        );
    }

    #[tokio::test]
    async fn a_connection_past_the_cap_is_closed() {
        let (addr, _stop) = started(Limits {
            max_connections: 2,
            header_read_timeout: Duration::from_secs(30),
        })
        .await;
        let _held: Vec<TcpStream> = vec![
            TcpStream::connect(addr).await.unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        ];
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut third = TcpStream::connect(addr).await.unwrap();
        assert!(
            closed_within(&mut third, Duration::from_secs(5)).await,
            "a third connection was served"
        );
    }

    #[tokio::test]
    async fn a_request_is_served() {
        let (addr, _stop) = started(short()).await;
        let mut socket = TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("ok"), "{response}");
    }
    /// Protocol detection reads until it can tell HTTP/1 from the HTTP/2
    /// preface, and an HTTP/2 connection waits for its first stream: a client
    /// that stops after one byte, or after the preface, is closed all the same.
    #[tokio::test]
    async fn a_connection_that_stops_inside_or_after_the_http2_preface_is_closed() {
        let (addr, _stop) = started(short()).await;
        let mut one_byte = TcpStream::connect(addr).await.unwrap();
        one_byte.write_all(b"P").await.unwrap();
        let mut preface = TcpStream::connect(addr).await.unwrap();
        preface
            .write_all(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n")
            .await
            .unwrap();
        assert!(
            closed_within(&mut one_byte, Duration::from_secs(5)).await,
            "a connection that sent one byte stayed open"
        );
        assert!(
            closed_within(&mut preface, Duration::from_secs(5)).await,
            "a connection that sent only the HTTP/2 preface stayed open"
        );
    }

    /// A keep-alive connection with nothing after its last response is
    /// closed once it has been idle for the limit.
    #[tokio::test]
    async fn an_idle_keep_alive_connection_is_closed() {
        let (addr, _stop) = started(short()).await;
        let mut socket = TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        assert!(
            closed_within(&mut socket, Duration::from_secs(5)).await,
            "an idle keep-alive connection stayed open"
        );
    }

    /// The idle limit counts from the end of the last request: a request that
    /// takes longer than the limit is still answered.
    #[tokio::test]
    async fn a_request_longer_than_the_idle_limit_is_answered() {
        let (addr, _stop) = started(short()).await;
        let mut socket = TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(b"GET /slow HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.unwrap();
        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert!(response.ends_with("slow"), "{response}");
    }
}
