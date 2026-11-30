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

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;
use wardenlens_index::Index;

use super::RequestError;

/// ADR 0007 section 9: the lookup permits shared by every request-path index closure.
pub(super) const LOOKUP_PERMITS: usize = 16;
/// ADR 0009 section 7: the deadline of a read or a lookup (permit wait plus lock wait).
pub(super) const READ_DEADLINE: Duration = Duration::from_secs(2);

/// The index behind its lock, with the permits, the clock and the sleeper of the request path.
pub(super) struct IndexCell {
    mutex: Mutex<Index>,
    permits: Arc<Semaphore>,
    clock: Arc<dyn MonotonicClock>,
    sleeper: Arc<dyn Sleeper>,
    /// Closures started and not yet returned (the instrumented count of ADR 0007 W1).
    #[cfg(test)]
    outstanding: Arc<super::tests::Gauge>,
}

impl IndexCell {
    pub(super) fn new(
        index: Index,
        clock: Arc<dyn MonotonicClock>,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        Self {
            mutex: Mutex::new(index),
            permits: Arc::new(Semaphore::new(LOOKUP_PERMITS)),
            clock,
            sleeper,
            #[cfg(test)]
            outstanding: Arc::default(),
        }
    }

    /// The bare lock, for the background tasks only (the recorders and the storage tick through
    /// `SegmentIndex`; the downloads' segment open has its own cap).
    ///
    /// Every call is one statement or transaction: a panic elsewhere cannot leave half a row
    /// behind, so a poisoned lock is still usable (the storage crate holds the same rule).
    pub(super) fn lock_background(&self) -> MutexGuard<'_, Index> {
        self.mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The one helper of every request-path index closure: a lookup permit inside the request's
    /// own deadline, the timed lock against the same absolute deadline, then `work`. The permit
    /// moves into the blocking closure and is released there, when the closure returns, never
    /// when this future is dropped, so closing a request leaves a closure that is still counted
    /// against the 16.
    ///
    /// # Errors
    /// [`RequestError::Unavailable`] when no permit or no lock was free by the deadline.
    pub(super) async fn read<R, F>(self: &Arc<Self>, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        // Absolute, taken before the permit wait: a closure that starts late gets no new budget.
        let deadline = self.clock.now().saturating_add(READ_DEADLINE);
        let permit = tokio::time::timeout(READ_DEADLINE, Arc::clone(&self.permits).acquire_owned())
            .await
            .map_err(|_| RequestError::Unavailable)?
            .map_err(|_| RequestError::Failed)?;
        let cell = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            // Declared first, dropped last: the count falls before the permit is released.
            let _permit = permit;
            #[cfg(test)]
            let _count = cell.outstanding.enter();
            let guard = lock_until(
                &cell.mutex,
                deadline,
                cell.clock.as_ref(),
                cell.sleeper.as_ref(),
            )
            .map_err(|_| RequestError::Unavailable)?;
            Ok(work(&guard))
        })
        .await
        .map_err(|_| RequestError::Failed)?
    }

    #[cfg(test)]
    pub(super) fn permits(&self) -> Arc<Semaphore> {
        Arc::clone(&self.permits)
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

/// Takes `mutex` or gives up when `clock` reaches `deadline` (`now >= deadline`, so a clock
/// exactly at the deadline is a timeout and one tick before it is another try). The last sleep
/// is cut to the time left, so the wait never overshoots by a sleep. A poisoned lock is still
/// usable (every index call is one statement or transaction), so the guard is returned.
pub(super) fn lock_until<'a, T>(
    mutex: &'a Mutex<T>,
    deadline: Duration,
    clock: &dyn MonotonicClock,
    sleeper: &dyn Sleeper,
) -> Result<MutexGuard<'a, T>, LockTimeout> {
    let mut backoff = MIN_BACKOFF;
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(p)) => return Ok(p.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        let now = clock.now();
        if now >= deadline {
            return Err(LockTimeout);
        }
        sleeper.sleep(backoff.min(deadline.saturating_sub(now)));
        backoff = backoff.saturating_mul(2).min(MAX_BACKOFF);
    }
}
