//! The timed lock (ADR 0009 section 5.2): `std` has no timed `Mutex::lock`, so the wait is a
//! `try_lock` loop with a short backoff, against an **absolute** deadline (follow-up #418: a
//! closure that starts late, after a long permit wait, gets no fresh budget). The clock and the
//! sleeper are injected, so the timeout branch is tested without real waiting (TEST-5).

use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

/// The first sleep of the backoff.
const MIN_BACKOFF: Duration = Duration::from_millis(1);
/// The backoff doubles up to this cap: 1, 2, 4, 8, 10, 10, ... ms.
const MAX_BACKOFF: Duration = Duration::from_millis(10);

/// A monotonic clock, as a duration since an origin of its own. Never the wall clock.
pub(crate) trait MonotonicClock: Send + Sync {
    fn now(&self) -> Duration;
}

/// Sleeps the calling (blocking-pool) thread.
pub(crate) trait Sleeper: Send + Sync {
    fn sleep(&self, d: Duration);
}

/// Production clock: time since it was made, from [`Instant`].
#[derive(Debug)]
pub(crate) struct RealClock(Instant);

impl RealClock {
    pub(crate) fn new() -> Self {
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
pub(crate) struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// The lock was still held when the deadline was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LockTimeout;

/// Takes `mutex` or gives up when `clock` reaches `deadline` (`now >= deadline`, so a clock
/// exactly at the deadline is a timeout and one tick before it is another try). The last sleep
/// is cut to the time left, so the wait never overshoots by a sleep. A poisoned lock is still
/// usable (every index call is one statement or transaction), so the guard is returned.
pub(crate) fn lock_until<'a, T>(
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
