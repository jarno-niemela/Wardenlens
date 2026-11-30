//! One sliding-window counter: failure instants plus a count of attempts in flight.

use super::{
    MAX_OVERSHOOT, MAX_RETRY_AFTER_SECS, MIN_RETRY_AFTER_SECS, PENDING_RETRY_AFTER_SECS, WINDOW_MS,
};

/// Failures in the window and attempts reserved but not yet resolved. Both count toward every
/// limit.
#[derive(Debug, Default, Clone)]
pub(super) struct Counter {
    /// Failure instants in Unix ms, unordered (the clock can step back).
    failures: Vec<i64>,
    pub(super) pending: u32,
}

/// True while a failure at `t` still counts at `now`: it ages out at exactly `t + WINDOW_MS`.
fn in_window(t: i64, now: i64) -> bool {
    now.saturating_sub(t) < WINDOW_MS
}

/// Whole seconds up to `ms`, clamped to the `Retry-After` range.
pub(super) fn retry_secs(ms: i64) -> u32 {
    let secs = ms.saturating_add(999).div_euclid(1000);
    let clamped = secs.clamp(
        i64::from(MIN_RETRY_AFTER_SECS),
        i64::from(MAX_RETRY_AFTER_SECS),
    );
    u32::try_from(clamped).unwrap_or(MAX_RETRY_AFTER_SECS)
}

impl Counter {
    pub(super) fn failures_in_window(&self, now: i64) -> usize {
        self.failures.iter().filter(|t| in_window(**t, now)).count()
    }

    /// Failures in the window plus attempts in flight.
    pub(super) fn count(&self, now: i64) -> usize {
        self.failures_in_window(now)
            .saturating_add(usize::try_from(self.pending).unwrap_or(usize::MAX))
    }

    /// Adds a failure at `now`, keeping at most `limit + MAX_OVERSHOOT` instants (the oldest go
    /// first), so memory stays bounded whatever a caller does.
    pub(super) fn push_failure(&mut self, now: i64, limit: usize) {
        self.failures.retain(|t| in_window(*t, now));
        self.failures.push(now);
        let cap = limit.saturating_add(MAX_OVERSHOOT);
        while self.failures.len() > cap {
            let Some((oldest, _)) = self.failures.iter().enumerate().min_by_key(|(_, t)| **t)
            else {
                break;
            };
            self.failures.swap_remove(oldest);
        }
    }

    pub(super) fn clear_failures(&mut self) {
        self.failures.clear();
    }

    /// Drops the failures that aged out.
    pub(super) fn prune(&mut self, now: i64) {
        self.failures.retain(|t| in_window(*t, now));
    }

    pub(super) fn is_empty(&self) -> bool {
        self.failures.is_empty() && self.pending == 0
    }

    /// The newest failure instant, for the eviction order; `i64::MIN` with none.
    pub(super) fn newest(&self) -> i64 {
        self.failures.iter().copied().max().unwrap_or(i64::MIN)
    }

    /// Seconds until the count drops below `limit` as failures age out; the pending-only case
    /// (not enough failures to age out) is [`PENDING_RETRY_AFTER_SECS`].
    pub(super) fn secs_until_below(&self, now: i64, limit: usize) -> u32 {
        let mut live: Vec<i64> = self
            .failures
            .iter()
            .copied()
            .filter(|t| in_window(*t, now))
            .collect();
        live.sort_unstable();
        // Counts at or above `limit`: this many must leave for the count to be `limit - 1`.
        let need = self.count(now).saturating_add(1).saturating_sub(limit);
        match need.checked_sub(1).and_then(|i| live.get(i)) {
            Some(t) => retry_secs(t.saturating_add(WINDOW_MS).saturating_sub(now)),
            None => PENDING_RETRY_AFTER_SECS,
        }
    }

    /// Seconds until the newest failure ages out (the key has no failure left), or
    /// [`PENDING_RETRY_AFTER_SECS`] while an attempt is in flight (when it ends is unknown).
    pub(super) fn secs_until_clean(&self, now: i64) -> u32 {
        if self.pending > 0 {
            return PENDING_RETRY_AFTER_SECS;
        }
        let newest = self
            .failures
            .iter()
            .copied()
            .filter(|t| in_window(*t, now))
            .max();
        newest.map_or(MIN_RETRY_AFTER_SECS, |t| {
            retry_secs(t.saturating_add(WINDOW_MS).saturating_sub(now))
        })
    }
}
