//! The limit per hour: how many starts are left.

use super::constants::{MOST_STARTS, START_EVERY_MS};
use crate::time::{DurationMs, MonoMs};

/// Up to 10 starts, and one more every 120 s.
#[derive(Debug, Clone)]
pub(super) struct Bucket {
    starts: u64,
    /// When the last one came back, or when the bucket was last seen full.
    since: MonoMs,
}

impl Bucket {
    pub(super) const FULL: Self = Self {
        starts: MOST_STARTS,
        since: MonoMs::from_millis(0),
    };

    fn refill(&mut self, now: MonoMs) {
        let waited = now.saturating_duration_since(self.since).as_millis();
        let more = waited / START_EVERY_MS;
        if self.starts.saturating_add(more) >= MOST_STARTS {
            *self = Self {
                starts: MOST_STARTS,
                since: now, // a full bucket earns nothing
            };
        } else {
            self.starts = self.starts.saturating_add(more);
            let earned = DurationMs::from_millis(more.saturating_mul(START_EVERY_MS));
            self.since = self.since.saturating_add(earned);
        }
    }

    /// Whether a start is left at `now`, which is not before any earlier one.
    pub(super) fn has_start(&mut self, now: MonoMs) -> bool {
        self.refill(now);
        self.starts > 0
    }

    /// Takes a start. One that finds none left is not refused: a start never
    /// waits.
    pub(super) fn take(&mut self, now: MonoMs) {
        self.refill(now);
        self.starts = self.starts.saturating_sub(1);
    }
}
