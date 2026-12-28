//! A stream that notes when a byte last moved through it: the proxy's idle timer reads it.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};

/// A stream that notes, in `last` (milliseconds since `began`, on `stund`'s reading), when a byte last moved through it.
pub(super) struct Active<T> {
    inner: T,
    last: Arc<AtomicU64>,
    began: Duration,
    /// The bytes read by every stream that shares the counter, and the most they may be.
    cap: Option<(Arc<AtomicU64>, u64)>,
}

impl<T> Active<T> {
    pub(super) fn new(inner: T, last: Arc<AtomicU64>, began: Duration) -> Self {
        Active {
            inner,
            last,
            began,
            cap: None,
        }
    }

    /// Counts what is read in COUNT; a read that takes it over MAX fails, which ends the tunnel.
    pub(super) fn capped(mut self, count: Arc<AtomicU64>, max: u64) -> Self {
        self.cap = Some((count, max));
        self
    }

    fn touch(&self) {
        let ms =
            u64::try_from(stund::now().saturating_sub(self.began).as_millis()).unwrap_or(u64::MAX);
        self.last.fetch_max(ms, Ordering::Relaxed);
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Active<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(r, std::task::Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.touch();
            let got = (buf.filled().len() - before) as u64;
            if let Some((count, max)) = &self.cap
                && count.fetch_add(got, Ordering::SeqCst) + got > *max
            {
                return std::task::Poll::Ready(Err(io::Error::other(
                    "the transfer is over the size limit",
                )));
            }
        }
        r
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Active<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        let r = Pin::new(&mut self.inner).poll_write(cx, buf);
        if matches!(r, std::task::Poll::Ready(Ok(n)) if n > 0) {
            self.touch();
        }
        r
    }

    fn poll_flush(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
