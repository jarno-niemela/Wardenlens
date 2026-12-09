//! The index mutex and everything that may lock it (#410, SEC-10).
//!
//! [`IndexCell`]'s fields are private to this module, and this module has no child modules, so
//! the mutex is unreachable from the rest of `wiring/`: the type system, not a text scan, is what
//! keeps a request-path closure from taking a bare lock. The only ways in are
//! [`IndexCell::read`] (lookup permit, absolute deadline, timed lock, then the work; the one
//! `spawn_blocking`) and [`IndexCell::lock_background`] (the bare lock, for the background
//! callers of `SegmentIndex` only). The timed lock follows ADR 0009 section 5.2: `std` has no
//! timed `Mutex::lock`, so the wait is a `try_lock` loop with a short backoff, against an
//! **absolute** deadline (follow-up #418: a closure that starts late gets no fresh budget); the
//! clock and the sleeper are injected, so the timeout branch is tested without real waiting.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use wardenlens_index::Index;

use super::RequestError;

/// ADR 0007 section 9: the lookup permits shared by every request-path index closure.
pub(super) const LOOKUP_PERMITS: usize = 16;
/// Permits that an unauthenticated caller can never take (ADR 0009 section 7, form B note,
/// decided in #420): a flood of bearer lookups for unknown tokens holds at most
/// `LOOKUP_PERMITS - AUTH_RESERVE` of the 16, so the reads of callers that are already
/// authenticated (the recordings list, a download's segment row, the writes) still find a permit.
pub(super) const AUTH_RESERVE: usize = 4;
/// What the unauthenticated callers share: the 12 of the 16 that are not reserved.
pub(super) const PREAUTH_PERMITS: usize = LOOKUP_PERMITS - AUTH_RESERVE;
/// ADR 0009 section 7: the deadline of a read or a lookup (permit wait plus lock wait).
pub(super) const READ_DEADLINE: Duration = Duration::from_secs(2);
/// ADR 0009 section 7: the deadline of a write (permit wait and lock wait end
/// [`SCOPED_BUSY_TIMEOUT`] before it, the statement's busy timeout ends it).
pub(super) const WRITE_DEADLINE: Duration = Duration::from_millis(2500);
/// ADR 0009 section 5.2: the busy timeout inside the lock, scoped and restored before the lock is
/// released. A write's lock wait is `WRITE_DEADLINE - SCOPED_BUSY_TIMEOUT` (2 s), so the whole is
/// the 2.5 s. **Reads use it too (decided in #420):** once a closure holds the lock, SQLite's own
/// 5 s `busy_timeout` would let one statement keep every other caller out for 5 s and turn each
/// of their 2 s deadlines into a `503`; a WAL read practically never waits on SQLite, so the
/// bound costs nothing and caps the harm. A read is therefore at most 2 s (permits and lock) plus
/// 0.5 s (statement), the same shape as a write.
pub(super) const SCOPED_BUSY_TIMEOUT: Duration = Duration::from_millis(500);

/// Who asks: decides which permits a closure may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Caller {
    /// Not authenticated yet (the bearer lookup itself): limited to [`PREAUTH_PERMITS`].
    PreAuth,
    /// Authenticated: any of the 16.
    Authenticated,
}

/// The permits of one closure, released when it is dropped (inside the blocking closure).
struct Permits {
    _pre: Option<OwnedSemaphorePermit>,
    _main: OwnedSemaphorePermit,
}

/// The index behind its lock, with the permits, the clock and the sleeper of the request path.
///
/// **Two clocks, on purpose.** The wait for a permit in the asynchronous paths is a tokio
/// `timeout` (it must be cancellable when the request future is dropped, and tokio's paused time
/// tests it); the wait for the lock (and for a permit in the blocking path) runs on a blocking
/// thread and is measured on the injected [`MonotonicClock`]. Both measure from the same
/// instant: the absolute lock deadline is read from the injected clock *before* the permit wait,
/// so a closure that starts late gets no fresh lock budget (#418), and the permit wait never
/// exceeds its own `timeout`, so the sum is at most one deadline plus scheduling.
pub(super) struct IndexCell {
    /// Test hook, declared **before** `mutex`: its drop runs first, so a test can hold the cell
    /// "mid-drop" with the `Index` still open (#601).
    #[cfg(test)]
    drop_hook: Option<Box<dyn Send + Sync>>,
    mutex: Mutex<Index>,
    permits: Arc<Semaphore>,
    /// The share of [`PREAUTH_PERMITS`] that the unauthenticated callers take first.
    preauth: Arc<Semaphore>,
    clock: Arc<dyn MonotonicClock>,
    sleeper: Arc<dyn Sleeper>,
    /// Closures started and not yet returned (the instrumented count of ADR 0007 W1).
    #[cfg(test)]
    outstanding: Arc<super::tests::Gauge>,
    /// **Must stay the last field.** Fields drop in declaration order, so this sender is dropped
    /// after `mutex` (the `Index`: connection close, WAL checkpoint, registry entry) and after
    /// every other field; its drop is what wakes the receivers of [`IndexCell::closed`]. `Arc`'s strong count reaches zero
    /// *before* the value is dropped, so a count says nothing about the `Index` being closed.
    closed: watch::Sender<()>,
}

impl IndexCell {
    pub(super) fn new(
        index: Index,
        clock: Arc<dyn MonotonicClock>,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        let (closed, _) = watch::channel(());
        Self {
            #[cfg(test)]
            drop_hook: None,
            mutex: Mutex::new(index),
            permits: Arc::new(Semaphore::new(LOOKUP_PERMITS)),
            preauth: Arc::new(Semaphore::new(PREAUTH_PERMITS)),
            clock,
            sleeper,
            #[cfg(test)]
            outstanding: Arc::default(),
            closed,
        }
    }

    /// The signal that this cell has been dropped, all of it: `changed()` on the receiver
    /// answers an error when the cell's last field (after the `Index`) is dropped. The receiver
    /// does not keep the cell alive; take it while a handle is held.
    pub(super) fn closed(&self) -> watch::Receiver<()> {
        self.closed.subscribe()
    }

    /// Test hook: `hook`'s drop runs before the `Index` is dropped.
    #[cfg(test)]
    pub(super) fn set_drop_hook(&mut self, hook: Box<dyn Send + Sync>) {
        self.drop_hook = Some(hook);
    }

    /// The bare lock, for the background tasks only (the recorders and the storage tick through
    /// `SegmentIndex` on `BackgroundIndex`).
    ///
    /// Every call is one statement or transaction: a panic elsewhere cannot leave half a row
    /// behind, so a poisoned lock is still usable (the storage crate holds the same rule).
    pub(super) fn lock_background(&self) -> MutexGuard<'_, Index> {
        self.mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The permits of `caller`, waiting at most `wait` (asynchronous: cancellable, tokio time).
    /// An unauthenticated caller takes one of its 12 first and then one of the 16, so the 4
    /// reserved are never held by it.
    async fn acquire(&self, caller: Caller, wait: Duration) -> Result<Permits, RequestError> {
        tokio::time::timeout(wait, async {
            let pre = match caller {
                Caller::PreAuth => Some(
                    Arc::clone(&self.preauth)
                        .acquire_owned()
                        .await
                        .map_err(|_| RequestError::Failed)?,
                ),
                Caller::Authenticated => None,
            };
            let main = Arc::clone(&self.permits)
                .acquire_owned()
                .await
                .map_err(|_| RequestError::Failed)?;
            Ok(Permits {
                _pre: pre,
                _main: main,
            })
        })
        .await
        .map_err(|_| RequestError::Unavailable)?
    }

    /// As [`acquire`](Self::acquire) for an authenticated caller that is already on a blocking
    /// thread (a download's segment row), until `deadline` on the injected clock. It waits
    /// **fairly**: one `acquire_owned` future is queued once, in tokio's FIFO, and polled between
    /// the backoff sleeps (a noop waker: this thread sleeps, nothing wakes it), so a download that
    /// began waiting is served before the asynchronous readers that queued after it, instead of
    /// being passed over by every later one as a `try_acquire` poll would be.
    ///
    /// Cost of the noop waker: a permit assigned to the queued future while this thread sleeps
    /// is taken only at the next poll, so it can sit idle for up to one backoff interval
    /// ([`MAX_BACKOFF`], 10 ms). A permit assigned during the last sleep is dropped, and so
    /// given back, with the future when that sleep ends at the deadline (`wait_until`).
    fn acquire_blocking(&self, deadline: Duration) -> Result<Permits, RequestError> {
        let mut waiting = Box::pin(Arc::clone(&self.permits).acquire_owned());
        let mut cx = Context::from_waker(Waker::noop());
        wait_until(
            deadline,
            self.clock.as_ref(),
            self.sleeper.as_ref(),
            || match waiting.as_mut().poll(&mut cx) {
                Poll::Ready(Ok(main)) => Some(Ok(Permits {
                    _pre: None,
                    _main: main,
                })),
                Poll::Ready(Err(_)) => Some(Err(RequestError::Failed)),
                Poll::Pending => None,
            },
        )
        .map_err(|_| RequestError::Unavailable)?
    }

    /// The one helper of every request-path read closure: a lookup permit inside the request's
    /// own deadline, the timed lock against the same absolute deadline, the scoped busy timeout,
    /// then `work`. The permit moves into the blocking closure and is released there, when the
    /// closure returns, never when this future is dropped, so closing a request leaves a closure
    /// that is still counted against the 16.
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(super) async fn read<R, F>(
        self: &Arc<Self>,
        caller: Caller,
        work: F,
    ) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.run(caller, READ_DEADLINE, move |i| work(i)).await
    }

    /// The write variant (ADR 0009 section 7, rule 1): the same permits (an authenticated
    /// caller); the permit wait and the lock deadline are both [`SCOPED_BUSY_TIMEOUT`] short of
    /// the [`WRITE_DEADLINE`] (`start + 2 s`). A closure whose permit or lock comes at or after
    /// that deadline answers `Unavailable` without running (`locked`, `wait_until`), so a
    /// statement starts only before `start + 2 s` and, under the 0.5 s busy timeout, ends by
    /// `start + 2.5 s` except for the disk time of the write itself. The busy timeout is
    /// restored before the lock is released.
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(super) async fn write<R, F>(self: &Arc<Self>, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> R + Send + 'static,
    {
        // A permit that comes after the lock deadline is refused in `locked`, so the permit wait
        // is capped at the lock deadline too: no closure is started only to be refused.
        let wait = WRITE_DEADLINE.saturating_sub(SCOPED_BUSY_TIMEOUT);
        self.run(Caller::Authenticated, wait, work).await
    }

    /// `wait` bounds the permit wait; the lock deadline is `wait` from now, taken before the
    /// permit wait.
    async fn run<R, F>(
        self: &Arc<Self>,
        caller: Caller,
        wait: Duration,
        work: F,
    ) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> R + Send + 'static,
    {
        // Absolute, taken before the permit wait: a closure that starts late gets no new budget.
        let deadline = self.clock.now().saturating_add(wait);
        let permits = self.acquire(caller, wait).await?;
        let cell = Arc::clone(self);
        // The handle on the cell and then the permits are released last, in this order, inside the
        // closure: a holder of every permit (`quiesce`) is therefore sure that no closure of this
        // function still holds the cell (other holders: see `quiesce`).
        tokio::task::spawn_blocking(move || {
            let done = cell.locked(&permits, deadline, work);
            drop(cell);
            drop(permits);
            done
        })
        .await
        .map_err(|_| RequestError::Failed)?
    }

    /// The deadline of a read that starts now: absolute, on the injected clock.
    pub(super) fn read_deadline(&self) -> Duration {
        self.clock.now().saturating_add(READ_DEADLINE)
    }

    /// A read from a blocking thread that is already bounded elsewhere (a download's segment
    /// row; `MAX_DOWNLOADS` caps those threads): the same permits, lock deadline and busy
    /// timeout as [`read`](Self::read), on the injected clock, with no extra thread. The caller
    /// passes the **absolute** `deadline` (from [`read_deadline`](Self::read_deadline)), so a
    /// second read of the same download (the re-read after `ENOENT`) spends what the first left.
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(super) fn read_blocking_until<R>(
        &self,
        deadline: Duration,
        work: impl FnOnce(&Index) -> R,
    ) -> Result<R, RequestError> {
        let permits = self.acquire_blocking(deadline)?;
        self.locked(&permits, deadline, move |i| work(i))
    }

    /// Holding `permits`: the timed lock until `deadline`, then `work` under the scoped busy
    /// timeout. A deadline that has already passed answers `Unavailable` **before the first lock
    /// attempt** (the timed lock tries once before it looks at the clock, so a permit that
    /// arrived late would otherwise still take a free lock and run past the deadline). The
    /// permits drop last, after the count falls and the lock is released.
    fn locked<R>(
        &self,
        permits: &Permits,
        deadline: Duration,
        work: impl FnOnce(&mut Index) -> R,
    ) -> Result<R, RequestError> {
        // The caller drops the permits after this returns: the count falls before they are released.
        let _ = permits;
        #[cfg(test)]
        let _count = self.outstanding.enter();
        if self.clock.now() >= deadline {
            return Err(RequestError::Unavailable);
        }
        let mut guard = lock_until(
            &self.mutex,
            deadline,
            self.clock.as_ref(),
            self.sleeper.as_ref(),
        )
        .map_err(|_| RequestError::Unavailable)?;
        guard
            .with_busy_timeout(SCOPED_BUSY_TIMEOUT, work)
            .map_err(|_| RequestError::Failed)
    }

    /// Waits until every closure that took a permit has returned and dropped its handle on the
    /// cell, for at most `limit` (tokio time), and then **closes both semaphores**, so that no
    /// closure can start afterwards: a later `read`, `write` or `read_blocking_until` answers
    /// [`RequestError::Failed`] without running. `false` when one is still running at `limit`
    /// (a blocking closure cannot be cancelled: the future that started it may long be dropped);
    /// the semaphores stay open then.
    ///
    /// This covers the closures of [`run`](Self::run) only. A download's thread holds the cell
    /// outside its permit window (the row read releases the permit before the file is opened),
    /// and so do a camera set-up and the login job: the one answer to "is the index closed" is
    /// `index::close`, which waits for the cell itself to be dropped.
    pub(super) async fn quiesce(&self, limit: Duration) -> bool {
        let all = u32::try_from(LOOKUP_PERMITS).unwrap_or(u32::MAX);
        let Ok(Ok(held)) =
            tokio::time::timeout(limit, Arc::clone(&self.permits).acquire_many_owned(all)).await
        else {
            return false;
        };
        // Closed while every permit is held, so no acquirer slips in between the two.
        self.permits.close();
        self.preauth.close();
        drop(held);
        true
    }

    #[cfg(test)]
    pub(super) fn permits(&self) -> Arc<Semaphore> {
        Arc::clone(&self.permits)
    }

    #[cfg(test)]
    pub(super) fn preauth_permits(&self) -> Arc<Semaphore> {
        Arc::clone(&self.preauth)
    }

    #[cfg(test)]
    pub(super) fn outstanding(&self) -> &Arc<super::tests::Gauge> {
        &self.outstanding
    }

    #[cfg(test)]
    pub(super) fn is_poisoned(&self) -> bool {
        self.mutex.is_poisoned()
    }
}

/// The first sleep of the backoff.
const MIN_BACKOFF: Duration = Duration::from_millis(1);
/// The backoff doubles up to this cap: 1, 2, 4, 8, 10, 10, ... ms.
const MAX_BACKOFF: Duration = Duration::from_millis(10);

/// A monotonic clock, as a duration since an origin of its own. Never the wall clock.
pub(super) trait MonotonicClock: Send + Sync {
    fn now(&self) -> Duration;
}

/// Sleeps the calling (blocking-pool) thread.
pub(super) trait Sleeper: Send + Sync {
    fn sleep(&self, d: Duration);
}

/// Production clock: time since it was made, from [`Instant`].
#[derive(Debug)]
pub(super) struct RealClock(Instant);

impl RealClock {
    pub(super) fn new() -> Self {
        Self(Instant::now())
    }
}

impl MonotonicClock for RealClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// Production sleeper: `thread::sleep`.
#[derive(Debug)]
pub(super) struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The lock was still held when the deadline was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LockTimeout;

/// Runs `attempt` until it gives a value or `clock` reaches `deadline` (`now >= deadline`, so a
/// clock exactly at the deadline is a timeout and one tick before it is another try). The sleeps
/// follow the backoff of ADR 0009 section 5.2 and the last one is cut to the time left, so the
/// wait never overshoots by a sleep it controls. **The clock is read again after every sleep,
/// before the next attempt**: a sleep that ends at or past the deadline (a `thread::sleep` that
/// overshoots on a loaded host, or the cut sleep that lands exactly on it) is a timeout even if
/// the lock or permit came free meanwhile; whatever was assigned to a queued attempt is dropped
/// with it. The first attempt is made at once; a caller that must not start work at an already
/// passed deadline checks the clock first (`IndexCell::locked`).
pub(super) fn wait_until<T>(
    deadline: Duration,
    clock: &dyn MonotonicClock,
    sleeper: &dyn Sleeper,
    mut attempt: impl FnMut() -> Option<T>,
) -> Result<T, LockTimeout> {
    let mut backoff = MIN_BACKOFF;
    loop {
        if let Some(value) = attempt() {
            return Ok(value);
        }
        let now = clock.now();
        if now >= deadline {
            return Err(LockTimeout);
        }
        sleeper.sleep(backoff.min(deadline.saturating_sub(now)));
        if clock.now() >= deadline {
            return Err(LockTimeout);
        }
        backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
    }
}

/// Takes `mutex` or gives up at `deadline` ([`wait_until`]). A poisoned lock is still usable
/// (every index call is one statement or transaction), so the guard is returned.
pub(super) fn lock_until<'a, T>(
    mutex: &'a Mutex<T>,
    deadline: Duration,
    clock: &dyn MonotonicClock,
    sleeper: &dyn Sleeper,
) -> Result<MutexGuard<'a, T>, LockTimeout> {
    wait_until(deadline, clock, sleeper, || match mutex.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    })
}
