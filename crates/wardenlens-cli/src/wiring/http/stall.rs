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
//! * **Kill.** The socket lives in a [`SocketCell`] shared with the connection task. [`SocketCell::kill`]
//!   *drops the socket* (a hard close: the peer sees the end of the stream whether or not the
//!   owner ever polls it again), fails every later call with `ConnectionAborted` and wakes the
//!   tasks waiting in the wrapper. This works whoever owns the wrapper: hyper, or the task that
//!   took the socket over at an upgrade, even one that is not polling it.
//! * **Guard.** The wrapper carries one handle of the connection's release object (the permit,
//!   the open count and the control handle's server half); the connection task holds the other
//!   until hyper's connection is dropped. The guard is released when the last handle goes, after
//!   the socket is closed, or by force.

use std::future::Future;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::Sleep;

/// A mutex that a panicking holder cannot make unusable.
pub(super) fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// What a kill also does: release the connection's guard (set by the connection task).
type OnKill = Box<dyn FnOnce() + Send>;

/// The old name of [`SocketCell`], kept for the adversary's tests, which use it.
#[cfg(test)]
pub(super) type Kill<T> = SocketCell<T>;

/// The socket of one connection, shared between its [`StallIo`] and the connection task, with a
/// kill switch. A kill is **terminal**: it drops the socket, runs the release hook and fails every
/// later call with `ConnectionAborted`.
pub(super) struct SocketCell<T> {
    inner: Mutex<Option<T>>,
    killed: AtomicBool,
    read: Mutex<Option<Waker>>,
    write: Mutex<Option<Waker>>,
    on_kill: Mutex<Option<OnKill>>,
}

impl<T> SocketCell<T> {
    pub(super) fn new(inner: T) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Some(inner)),
            killed: AtomicBool::new(false),
            read: Mutex::new(None),
            write: Mutex::new(None),
            on_kill: Mutex::new(None),
        })
    }

    /// What a kill also does, once: the connection task sets it to force the guard's release.
    /// It is set only after hyper's connection is gone (an upgraded owner is then the only user
    /// of the socket), so a kill inside hyper's poll never releases ahead of the response body.
    /// A kill that already happened runs the hook at once.
    pub(super) fn set_on_kill(&self, hook: OnKill) {
        *locked(&self.on_kill) = Some(hook);
        // Re-check after storing: a kill that ran in between saw no hook.
        if self.is_killed() {
            self.run_hook();
        }
    }

    fn run_hook(&self) {
        let hook = locked(&self.on_kill).take();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Closes the socket now (it is dropped), runs the release hook, fails the owner's I/O from
    /// now on and wakes the tasks waiting in the wrapper. Idempotent: the hook runs once.
    pub(super) fn kill(&self) {
        self.killed.store(true, Ordering::SeqCst);
        self.close();
        self.run_hook();
        for slot in [&self.read, &self.write] {
            let waker = locked(slot).take();
            if let Some(w) = waker {
                w.wake();
            }
        }
    }

    /// Drops the socket (outside the lock).
    fn close(&self) {
        let socket = locked(&self.inner).take();
        drop(socket);
    }

    fn is_killed(&self) -> bool {
        self.killed.load(Ordering::SeqCst)
    }

    /// Runs `f` on the socket, or `None` when it is closed.
    fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        locked(&self.inner).as_mut().map(f)
    }

    fn park(slot: &Mutex<Option<Waker>>, cx: &Context<'_>) {
        *locked(slot) = Some(cx.waker().clone());
    }
}

/// The socket with a stall limit on its write side, a kill switch and a guard handle.
pub(super) struct StallIo<T, G = ()> {
    kill: Arc<SocketCell<T>>,
    limit: Duration,
    /// Running while a write-side call is pending.
    stalled: Option<Pin<Box<Sleep>>>,
    /// A write returned `Pending` and has not made progress since.
    write_waiting: bool,
    /// Dropped after the socket was closed (see `Drop`): a guard handle never outlives the
    /// socket's close.
    _guard: G,
}

impl<T> StallIo<T> {
    #[cfg(test)]
    pub(super) fn new(inner: T, limit: Duration) -> Self {
        Self::with_guard(SocketCell::new(inner), limit, ())
    }
}

impl<T, G> StallIo<T, G> {
    pub(super) fn with_guard(kill: Arc<SocketCell<T>>, limit: Duration, guard: G) -> Self {
        Self {
            kill,
            limit,
            stalled: None,
            write_waiting: false,
            _guard: guard,
        }
    }
}

impl<T, G> Drop for StallIo<T, G> {
    /// The owner is done with the socket: close it now, before the guard handle goes.
    fn drop(&mut self) {
        self.kill.close();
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

fn killed_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionAborted,
        "the connection was aborted",
    )
}

impl<T: Unpin, G: Unpin> StallIo<T, G> {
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
        SocketCell::<T>::park(&self.kill.write, cx);
        let limit = self.limit;
        let timer = self
            .stalled
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
        if timer.as_mut().poll(cx).is_ready() {
            self.stalled = None;
            self.write_waiting = false;
            // A stall is terminal on every connection (plain, upgraded, h2): the socket is
            // closed and the guard released now, so an owner that keeps the wrapper cannot keep
            // the permit, and every later call fails with `ConnectionAborted`.
            self.kill.kill();
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the peer did not take written bytes within the stall limit",
            )));
        }
        Poll::Pending
    }

    /// One write-side call: fails when killed, else polls the socket and applies the stall rule.
    fn write_side<R>(
        &mut self,
        cx: &mut Context<'_>,
        call: Call,
        op: impl FnOnce(Pin<&mut T>, &mut Context<'_>) -> Poll<io::Result<R>>,
        progress: impl Fn(&R) -> bool,
    ) -> Poll<io::Result<R>> {
        let Some(polled) = self.kill.with(|t| op(Pin::new(t), cx)) else {
            return Poll::Ready(Err(killed_error()));
        };
        let out = self.guard(cx, call, polled, progress);
        // Killed (also by this wrapper's own stall) between the poll and the waker registration: do not sleep through it.
        if out.is_pending() && self.kill.is_killed() {
            return Poll::Ready(Err(killed_error()));
        }
        out
    }
}

impl<T: AsyncRead + AsyncWrite + Unpin, G: Unpin> AsyncRead for StallIo<T, G> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let Some(polled) = self.kill.with(|t| Pin::new(t).poll_read(cx, buf)) else {
            return Poll::Ready(Err(killed_error()));
        };
        if polled.is_pending() {
            SocketCell::<T>::park(&self.kill.read, cx);
            // Killed in between: do not sleep through the wake-up that already happened.
            if self.kill.is_killed() {
                return Poll::Ready(Err(killed_error()));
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
        self.write_side(cx, Call::Write, |t, cx| t.poll_write(cx, buf), |n| *n > 0)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.write_side(
            cx,
            Call::Write,
            |t, cx| t.poll_write_vectored(cx, bufs),
            |n| *n > 0,
        )
    }

    fn is_write_vectored(&self) -> bool {
        self.kill.with(|t| t.is_write_vectored()).unwrap_or(false)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.write_side(cx, Call::Other, AsyncWrite::poll_flush, |()| true)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.write_side(cx, Call::Other, AsyncWrite::poll_shutdown, |()| true) {
            // Already killed: the socket is closed, which is what the caller asked for.
            Poll::Ready(Err(e))
                if self.kill.is_killed() && e.kind() == io::ErrorKind::ConnectionAborted =>
            {
                Poll::Ready(Ok(()))
            }
            other => other,
        }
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
        // The stall is terminal: the next call fails at once, it does not start a new timer.
        let err = tokio::time::timeout(Duration::from_millis(1), io.flush())
            .await
            .expect("a flush after the stall waited again")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        let mut other = StallIo::new(Stuck, LIMIT);
        let err = tokio::time::timeout(LIMIT * 2, other.shutdown())
            .await
            .expect("the stall limit never fired on shutdown")
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    /// A write stall is terminal and releases the guard: the hook runs once, the socket is
    /// closed (the peer sees the end), and every later call fails with `ConnectionAborted`
    /// (`shutdown` is `Ok`: the socket is closed, as asked).
    #[tokio::test(start_paused = true)]
    async fn a_write_stall_kills_the_socket_runs_the_hook_and_fails_every_later_call() {
        use std::sync::atomic::AtomicUsize;
        let (a, mut peer) = tokio::io::duplex(8);
        let cell = SocketCell::new(a);
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&runs);
        cell.set_on_kill(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let mut io = StallIo::with_guard(Arc::clone(&cell), LIMIT, ());
        fill(&mut io).await;
        let err = io.write_all(&[1u8]).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the stall did not release");
        for _ in 0..2 {
            assert_eq!(
                io.write(&[1u8]).await.unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
            assert_eq!(
                io.read(&mut [0u8; 1]).await.unwrap_err().kind(),
                io::ErrorKind::ConnectionAborted
            );
        }
        io.shutdown().await.unwrap();
        cell.kill();
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the hook ran twice");
        let mut rest = Vec::new();
        peer.read_to_end(&mut rest).await.unwrap();
        assert_eq!(rest, [0u8; 8], "the peer saw more than what was written");
    }

    /// A hook set after a kill already happened (a stall between the `101` and the linger) runs
    /// at once, and once.
    #[tokio::test(start_paused = true)]
    async fn a_hook_set_after_a_kill_runs_at_once_and_only_once() {
        use std::sync::atomic::AtomicUsize;
        let (a, _peer) = tokio::io::duplex(8);
        let cell = SocketCell::new(a);
        cell.kill();
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&runs);
        cell.set_on_kill(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(runs.load(Ordering::SeqCst), 1, "the late hook did not run");
        cell.kill();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    /// A hook set before any kill does not run until one happens.
    #[tokio::test(start_paused = true)]
    async fn a_hook_set_before_a_kill_waits_for_it() {
        use std::sync::atomic::AtomicUsize;
        let (a, _peer) = tokio::io::duplex(8);
        let cell = SocketCell::new(a);
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&runs);
        cell.set_on_kill(Box::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        cell.kill();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    /// A shutdown that fails with `ConnectionAborted` for any reason but a kill is passed on.
    #[tokio::test(start_paused = true)]
    async fn a_connection_aborted_from_the_socket_itself_is_not_mapped_to_ok_by_shutdown() {
        struct Aborts;
        impl AsyncRead for Aborts {
            fn poll_read(
                self: Pin<&mut Self>,
                _: &mut Context<'_>,
                _: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Pending
            }
        }
        impl AsyncWrite for Aborts {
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
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "peer",
                )))
            }
        }
        let mut io = StallIo::new(Aborts, LIMIT);
        let err = io.shutdown().await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert_eq!(err.to_string(), "peer");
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
        let kill = SocketCell::new(a);
        let mut io = StallIo::with_guard(std::sync::Arc::clone(&kill), LIMIT, ());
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
        let kill = SocketCell::new(a);
        let mut io =
            StallIo::with_guard(std::sync::Arc::clone(&kill), Duration::from_secs(3600), ());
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
        // The connection task keeps its own handle of the cell: the socket still closes when
        // the wrapper goes, before the guard handle.
        let cell = SocketCell::new(Sock {
            _note: Note("socket", Arc::clone(&order)),
        });
        let io = StallIo::with_guard(Arc::clone(&cell), LIMIT, Note("guard", Arc::clone(&order)));
        drop(io);
        assert_eq!(*order.lock().unwrap(), ["socket", "guard"]);
        drop(cell);
    }

    /// A kill closes the socket at once, even though nobody polls the wrapper: the peer sees the
    /// end of the stream, and the wrapper's calls fail afterwards.
    #[tokio::test(start_paused = true)]
    async fn a_kill_closes_the_socket_without_any_poll_by_the_owner() {
        let (a, mut peer) = tokio::io::duplex(8);
        let kill = SocketCell::new(a);
        let mut io = StallIo::with_guard(Arc::clone(&kill), LIMIT, ());
        kill.kill();
        let mut rest = Vec::new();
        tokio::time::timeout(Duration::from_secs(1), peer.read_to_end(&mut rest))
            .await
            .expect("the peer never saw the end of the stream")
            .unwrap();
        assert_eq!(
            io.write(&[1u8]).await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        // Idempotent.
        kill.kill();
    }

    /// Adversary r3: a kill racing polls from other threads (read half and write half on their
    /// own tasks, a multi-thread runtime) never panics or deadlocks, and each side ends with an
    /// error or EOF once killed.
    #[test]
    #[expect(
        clippy::many_single_char_names,
        reason = "the adversary's test is kept verbatim; only this exemption was added"
    )]
    fn a_kill_racing_polls_on_other_threads_neither_panics_nor_deadlocks() {
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                for _ in 0..200 {
                    let (a, mut peer) = tokio::io::duplex(64);
                    let kill = Kill::new(a);
                    let io = StallIo::with_guard(Arc::clone(&kill), LIMIT, ());
                    let (mut r, mut w) = tokio::io::split(io);
                    let echo = tokio::spawn(async move {
                        let mut b = [0u8; 64];
                        loop {
                            match peer.read(&mut b).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if peer.write_all(&b[..n]).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                    let reader = tokio::spawn(async move {
                        let mut b = [0u8; 64];
                        loop {
                            match r.read(&mut b).await {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {}
                            }
                        }
                    });
                    let writer = tokio::spawn(async move {
                        loop {
                            if w.write_all(&[9u8; 17]).await.is_err() {
                                break;
                            }
                            if w.flush().await.is_err() {
                                break;
                            }
                        }
                    });
                    tokio::task::yield_now().await;
                    let k = Arc::clone(&kill);
                    tokio::task::spawn_blocking(move || k.kill()).await.unwrap();
                    reader.await.unwrap();
                    writer.await.unwrap();
                    echo.await.unwrap();
                }
            });
            let _ = done_tx.send(());
        });
        done_rx
            .recv_timeout(Duration::from_secs(60))
            .expect("a kill racing polls deadlocked or hung");
    }
}
