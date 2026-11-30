//! The write-stall bound and the hard kill of one connection's I/O (#344, cross-ADR rulings R3
//! and R9).
//!
//! * **Stall.** A stream whose write stays pending longer than a limit fails with `TimedOut`. The
//!   wrapper sits directly on the socket (the `TcpStream`; under TLS the TLS stream is layered on
//!   top of it, so the wrapper still sees the socket), underneath hyper, so it covers every
//!   response, upgraded connections and HTTP/2 alike. A body that is merely slow to be produced
//!   never counts: only a write-side call that returns `Pending`, that is, a peer that does not
//!   take bytes. The timer runs from the first `Pending` and is cleared only by real write
//!   progress (a write that accepted bytes) or by an error; a `flush` or `shutdown` that
//!   completes while a write is still waiting clears nothing.
//! * **Kill.** [`Kill`] is shared with the connection task. Once it is set, every call fails with
//!   `ConnectionAborted` and the socket is shut down, whoever owns the wrapper: hyper, or the
//!   task that took the socket over at an upgrade.
//! * **Guard.** The wrapper owns the connection's guard (permit, open count, control end) and
//!   drops it after the socket, so the guard is released only once the socket is closed.

use std::future::Future;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;

/// The kill switch of one connection's I/O. Setting it fails every later call and wakes the
/// tasks waiting in the wrapper.
#[derive(Debug, Default)]
pub(super) struct Kill {
    killed: AtomicBool,
    read: Mutex<Option<Waker>>,
    write: Mutex<Option<Waker>>,
}

impl Kill {
    /// Fails the connection's I/O from now on. Idempotent.
    pub(super) fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        for slot in [&self.read, &self.write] {
            let waker = match slot.lock() {
                Ok(mut w) => w.take(),
                Err(p) => p.into_inner().take(),
            };
            if let Some(w) = waker {
                w.wake();
            }
        }
    }

    fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    fn park(slot: &Mutex<Option<Waker>>, cx: &Context<'_>) {
        match slot.lock() {
            Ok(mut w) => *w = Some(cx.waker().clone()),
            Err(p) => *p.into_inner() = Some(cx.waker().clone()),
        }
    }
}

/// `T` with a stall limit on its write side, a kill switch and a guard.
pub(super) struct StallIo<T, G = ()> {
    inner: T,
    /// Dropped after `inner`: the guard outlives the socket's close, never the other way round.
    _guard: G,
    limit: Duration,
    /// Running while a write-side call is pending.
    stalled: Option<Pin<Box<Sleep>>>,
    /// A write returned `Pending` and has not made progress since.
    write_waiting: bool,
    kill: std::sync::Arc<Kill>,
}

impl<T> StallIo<T> {
    #[cfg(test)]
    pub(super) fn new(inner: T, limit: Duration) -> Self {
        Self::with_guard(inner, limit, std::sync::Arc::default(), ())
    }
}

impl<T, G> StallIo<T, G> {
    pub(super) fn with_guard(
        inner: T,
        limit: Duration,
        kill: std::sync::Arc<Kill>,
        guard: G,
    ) -> Self {
        Self {
            inner,
            _guard: guard,
            limit,
            stalled: None,
            write_waiting: false,
            kill,
        }
    }
}

/// Which kind of call a result came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Call {
    /// `poll_write` or `poll_write_vectored`: `Ready(Ok(n))` is progress when `n > 0`.
    Write,
    /// `poll_flush` or `poll_shutdown`: completing is no progress while a write waits.
    Other,
}

impl<T: Unpin, G: Unpin> StallIo<T, G> {
    fn killed_error() -> io::Error {
        io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "the connection was aborted",
        )
    }

    /// Applies the stall rule to the result of one write-side call. `progress` says whether a
    /// `Ready(Ok(..))` result moved bytes.
    fn guard<R>(
        &mut self,
        cx: &mut Context<'_>,
        call: Call,
        polled: Poll<io::Result<R>>,
        progress: impl Fn(&R) -> bool,
    ) -> Poll<io::Result<R>> {
        match &polled {
            Poll::Ready(Err(_)) => {
                self.stalled = None;
                self.write_waiting = false;
                return polled;
            }
            Poll::Ready(Ok(r)) => {
                if call == Call::Write && progress(r) {
                    self.stalled = None;
                    self.write_waiting = false;
                } else if call == Call::Other && !self.write_waiting {
                    self.stalled = None;
                }
                return polled;
            }
            Poll::Pending => {}
        }
        if call == Call::Write {
            self.write_waiting = true;
        }
        Kill::park(&self.kill.write, cx);
        let limit = self.limit;
        let timer = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        if timer.as_mut().poll(cx).is_ready() {
            self.stalled = None;
            self.write_waiting = false;
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the peer did not take written bytes within the stall limit",
            )));
        }
        Poll::Pending
    }

    /// The killed state: shut the socket down (best effort) and fail.
    fn dead<R>(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<R>>
    where
        T: AsyncWrite,
    {
        let _ = Pin::new(&mut self.inner).poll_shutdown(cx);
        Poll::Ready(Err(Self::killed_error()))
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin, G: Unpin> AsyncRead for StallIo<T, G> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.kill.is_killed() {
            return self.dead(cx);
        }
        let polled = Pin::new(&mut self.inner).poll_read(cx, buf);
        if polled.is_pending() {
            Kill::park(&self.kill.read, cx);
            // Closed in between: do not sleep through the wake-up that already happened.
            if self.kill.is_killed() {
                return self.dead(cx);
            }
        }
        polled
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin, G: Unpin> AsyncWrite for StallIo<T, G> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.kill.is_killed() {
            return self.dead(cx);
        }
        let polled = Pin::new(&mut self.inner).poll_write(cx, buf);
        let out = self.guard(cx, Call::Write, polled, |n| *n > 0);
        if out.is_pending() && self.kill.is_killed() {
            return self.dead(cx);
        }
        out
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        if self.kill.is_killed() {
            return self.dead(cx);
        }
        let polled = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        let out = self.guard(cx, Call::Write, polled, |n| *n > 0);
        if out.is_pending() && self.kill.is_killed() {
            return self.dead(cx);
        }
        out
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.kill.is_killed() {
            return self.dead(cx);
        }
        let polled = Pin::new(&mut self.inner).poll_flush(cx);
        let out = self.guard(cx, Call::Other, polled, |()| true);
        if out.is_pending() && self.kill.is_killed() {
            return self.dead(cx);
        }
        out
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.kill.is_killed() {
            // Already dead: the shutdown was asked for, so it is done as far as the caller goes.
            let _ = Pin::new(&mut self.inner).poll_shutdown(cx);
            return Poll::Ready(Ok(()));
        }
        let polled = Pin::new(&mut self.inner).poll_shutdown(cx);
        let out = self.guard(cx, Call::Other, polled, |()| true);
        if out.is_pending() && self.kill.is_killed() {
            return Poll::Ready(Ok(()));
        }
        out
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
        impl AsyncRead for Stuck {
            fn poll_read(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Pending
            }
        }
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

    /// A sink whose `write` never completes and whose `flush` always does.
    struct WriteStuckFlushOk;
    impl AsyncRead for WriteStuckFlushOk {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }
    impl AsyncWrite for WriteStuckFlushOk {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Pending
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Pending write, then a flush that completes, then Pending again: the flush is no
    /// progress, so the timer keeps its start.
    #[tokio::test(start_paused = true)]
    async fn a_flush_that_completes_does_not_restart_the_stall_timer_of_a_waiting_write() {
        let mut io = StallIo::new(WriteStuckFlushOk, LIMIT);
        let first = std::future::poll_fn(|cx| {
            Poll::Ready(Pin::new(&mut io).poll_write(cx, &[1u8]).is_pending())
        })
        .await;
        assert!(first, "the write should be pending");
        tokio::time::sleep(Duration::from_secs(6)).await;
        io.flush().await.unwrap();
        let flushed = tokio::time::Instant::now();
        let err = tokio::time::timeout(LIMIT * 2, io.write_all(&[1u8]))
            .await
            .expect("the stall limit never fired")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            flushed.elapsed(),
            Duration::from_secs(4),
            "the flush restarted the timer"
        );
    }

    /// Whole-write progress clears it: a zero-length write that completes does not.
    #[tokio::test(start_paused = true)]
    async fn a_completed_zero_byte_write_is_no_progress() {
        let (a, _peer) = tokio::io::duplex(8);
        let mut io = StallIo::new(a, LIMIT);
        fill(&mut io).await;
        let first = std::future::poll_fn(|cx| {
            Poll::Ready(Pin::new(&mut io).poll_write(cx, &[1u8]).is_pending())
        })
        .await;
        assert!(first);
        tokio::time::sleep(Duration::from_secs(6)).await;
        let zero = std::future::poll_fn(|cx| Pin::new(&mut io).poll_write(cx, &[])).await;
        assert_eq!(zero.unwrap(), 0);
        let started = tokio::time::Instant::now();
        let err = tokio::time::timeout(LIMIT * 2, io.write_all(&[1u8]))
            .await
            .expect("the stall limit never fired")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(started.elapsed(), Duration::from_secs(4));
    }

    #[tokio::test(start_paused = true)]
    async fn a_killed_stream_fails_every_call_with_connection_aborted() {
        let (a, peer) = tokio::io::duplex(8);
        let kill = std::sync::Arc::new(Kill::default());
        let mut io = StallIo::with_guard(a, LIMIT, std::sync::Arc::clone(&kill), ());
        kill.kill();
        let mut b = [0u8; 1];
        assert_eq!(
            io.read(&mut b).await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            io.write(&[1u8]).await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        assert_eq!(
            io.flush().await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        let vectored = [IoSlice::new(&[2u8])];
        let err = std::future::poll_fn(|cx| Pin::new(&mut io).poll_write_vectored(cx, &vectored))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        // The socket was shut down: the peer sees the end of the stream.
        let mut peer = peer;
        let mut rest = Vec::new();
        peer.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_kill_wakes_a_pending_read_and_a_pending_write() {
        let (a, _peer) = tokio::io::duplex(8);
        let kill = std::sync::Arc::new(Kill::default());
        let mut io = StallIo::with_guard(
            a,
            Duration::from_secs(3600),
            std::sync::Arc::clone(&kill),
            (),
        );
        fill(&mut io).await;
        let (mut reader, mut writer) = tokio::io::split(io);
        let read = tokio::spawn(async move { reader.read(&mut [0u8; 1]).await });
        let write = tokio::spawn(async move { writer.write(&[1u8]).await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!read.is_finished() && !write.is_finished());
        kill.kill();
        let r = tokio::time::timeout(Duration::from_secs(1), read)
            .await
            .expect("the pending read was not woken")
            .unwrap();
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
        let w = tokio::time::timeout(Duration::from_secs(1), write)
            .await
            .expect("the pending write was not woken")
            .unwrap();
        assert_eq!(w.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
    }

    /// The guard is released after the socket.
    #[test]
    fn the_guard_is_dropped_after_the_socket() {
        use std::sync::{Arc, Mutex};
        struct Note(&'static str, Arc<Mutex<Vec<&'static str>>>);
        impl Drop for Note {
            fn drop(&mut self) {
                self.1.lock().unwrap().push(self.0);
            }
        }
        struct Sock {
            _note: Note,
        }
        impl AsyncRead for Sock {
            fn poll_read(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Pending
            }
        }
        impl AsyncWrite for Sock {
            fn poll_write(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                b: &[u8],
            ) -> Poll<io::Result<usize>> {
                Poll::Ready(Ok(b.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
                Poll::Ready(Ok(()))
            }
        }
        let order = Arc::new(Mutex::new(Vec::new()));
        let io = StallIo::with_guard(
            Sock {
                _note: Note("socket", Arc::clone(&order)),
            },
            LIMIT,
            Arc::default(),
            Note("guard", Arc::clone(&order)),
        );
        drop(io);
        assert_eq!(*order.lock().unwrap(), ["socket", "guard"]);
    }
}
