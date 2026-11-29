//! The write-stall bound (#344, cross-ADR ruling R3): a stream whose write stays pending longer
//! than a limit fails with `TimedOut`.
//!
//! The wrapper sits directly on the socket (or the TLS stream), underneath hyper, so it covers
//! every response, upgraded connections and HTTP/2 alike. A body that is merely slow to be
//! produced never counts: only a `poll_write`, `poll_write_vectored`, `poll_flush` or
//! `poll_shutdown` that returns `Pending`, that is, a peer that does not take bytes.

use std::future::Future;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;

/// `T` with a stall limit on its write side.
pub(crate) struct StallIo<T> {
    inner: T,
    limit: Duration,
    /// Running while a write-side call is pending; cleared by any write-side call that completes.
    stalled: Option<Pin<Box<Sleep>>>,
}

impl<T> StallIo<T> {
    pub(crate) fn new(inner: T, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            stalled: None,
        }
    }
}

impl<T: Unpin> StallIo<T> {
    /// Applies the stall rule to the result of one write-side call.
    fn guard<R>(
        &mut self,
        cx: &mut Context<'_>,
        polled: Poll<io::Result<R>>,
    ) -> Poll<io::Result<R>> {
        if polled.is_ready() {
            self.stalled = None;
            return polled;
        }
        let limit = self.limit;
        let timer = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        if timer.as_mut().poll(cx).is_ready() {
            self.stalled = None;
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the peer did not take written bytes within the stall limit",
            )));
        }
        Poll::Pending
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for StallIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for StallIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.guard(cx, polled)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let polled = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        self.guard(cx, polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_flush(cx);
        self.guard(cx, polled)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let polled = Pin::new(&mut self.inner).poll_shutdown(cx);
        self.guard(cx, polled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const LIMIT: Duration = Duration::from_secs(10);

    /// A pipe that holds 8 bytes; the far end is `peer`.
    fn pipe() -> (StallIo<tokio::io::DuplexStream>, tokio::io::DuplexStream) {
        let (a, b) = tokio::io::duplex(8);
        (StallIo::new(a, LIMIT), b)
    }

    async fn fill(io: &mut StallIo<tokio::io::DuplexStream>) {
        io.write_all(&[0u8; 8]).await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_the_peer_never_takes_fails_with_timed_out_at_the_limit() {
        let (mut io, _peer) = pipe();
        fill(&mut io).await;
        let started = tokio::time::Instant::now();
        let err = tokio::time::timeout(LIMIT * 2, io.write_all(&[1u8]))
            .await
            .expect("the stall limit never fired")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), LIMIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_vectored_write_the_peer_never_takes_fails_with_timed_out() {
        let (a, _peer) = tokio::io::duplex(8);
        let mut io = StallIo::new(a, LIMIT);
        fill(&mut io).await;
        let vectored = [IoSlice::new(&[2u8])];
        let err = tokio::time::timeout(
            LIMIT * 2,
            std::future::poll_fn(|cx| Pin::new(&mut io).poll_write_vectored(cx, &vectored)),
        )
        .await
        .expect("the stall limit never fired")
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_that_reads_in_time_keeps_the_stream_alive_for_ever() {
        let (mut io, mut peer) = pipe();
        // Each 8-byte write waits for the peer, which reads after 9 s: never past the limit.
        let reader = tokio::spawn(async move {
            let mut sink = [0u8; 8];
            for _ in 0..5 {
                tokio::time::sleep(Duration::from_secs(9)).await;
                peer.read_exact(&mut sink).await.unwrap();
            }
            peer
        });
        for _ in 0..6 {
            io.write_all(&[3u8; 8]).await.unwrap();
        }
        let _peer = reader.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn the_limit_restarts_after_a_write_completes() {
        let (mut io, mut peer) = pipe();
        fill(&mut io).await;
        // 6 s stalled, then the peer drains: the timer must be cleared, so a second stall of
        // 6 s (12 s in all) is not charged against the first.
        let mut sink = [0u8; 8];
        let reader = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(6)).await;
            peer.read_exact(&mut sink).await.unwrap();
            tokio::time::sleep(Duration::from_secs(6)).await;
            peer.read_exact(&mut sink).await.unwrap();
            peer
        });
        io.write_all(&[4u8; 8]).await.unwrap();
        io.write_all(&[5u8; 8]).await.unwrap();
        let _peer = reader.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn reading_is_never_limited() {
        let (a, mut peer) = tokio::io::duplex(8);
        let mut io = StallIo::new(a, LIMIT);
        let waiter = tokio::spawn(async move {
            let mut b = [0u8; 1];
            io.read_exact(&mut b).await.map(|_| b[0])
        });
        tokio::time::sleep(LIMIT * 5).await;
        peer.write_all(&[7u8]).await.unwrap();
        assert_eq!(waiter.await.unwrap().unwrap(), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn a_flush_or_shutdown_that_stays_pending_fails_with_timed_out() {
        /// A sink whose shutdown never completes.
        struct Stuck;
        impl AsyncWrite for Stuck {
            fn poll_write(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                b: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Ready(Ok(b.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Pending
            }
            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Pending
            }
        }
        let mut io = StallIo::new(Stuck, LIMIT);
        let err = tokio::time::timeout(LIMIT * 2, io.flush())
            .await
            .expect("the stall limit never fired on flush")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        let err = tokio::time::timeout(LIMIT * 2, io.shutdown())
            .await
            .expect("the stall limit never fired on shutdown")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
