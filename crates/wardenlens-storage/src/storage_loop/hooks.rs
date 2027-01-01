//! Test hooks.

use wardenlens_core::storage::{SegmentId, SegmentIndex, StoredSegment};

use super::StorageLoop;
use crate::error::TickError;
use crate::fs::Fs;
use crate::mover::{Mover, Outcome};
use crate::probe::VolumeUsage;

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// Set the most segments per tier one plan is made from.
    #[cfg(test)]
    pub(crate) const fn set_max_segments(&mut self, n: usize) {
        self.max_segments = n;
    }

    /// Test hook: how many tiers have a row-cap paging cursor set (0 to 2).
    #[cfg(test)]
    pub(crate) fn cap_cursor_count(&self) -> usize {
        [self.cap_after.archive, self.cap_after.hot]
            .iter()
            .flatten()
            .count()
    }

    /// Set the most rows (both tiers together) kept before the oldest are evicted.
    #[cfg(test)]
    pub(crate) const fn set_max_rows(&mut self, n: usize) {
        self.max_rows = n;
    }

    #[cfg(test)]
    pub(crate) fn load_for_test(
        &self,
        page: usize,
        cap: usize,
    ) -> Result<(Vec<StoredSegment>, bool), TickError> {
        self.load_segments_with(page, cap)
            .map(|(v, t)| (v, t.any()))
    }

    /// Test hook: start the breach counter at `n`.
    #[cfg(test)]
    pub(crate) const fn set_breaches_for_test(&mut self, n: u64) {
        self.snapshot.floor_breaches_total = n;
    }

    /// Test hook: hot video bytes left after the last tick's actions.
    #[cfg(test)]
    pub(crate) const fn hot_after_last_tick(&self) -> Option<u64> {
        self.hot_after_last_tick
    }

    /// Test hook: the rolling ceiling carried to the next tick.
    #[cfg(test)]
    pub(crate) const fn rolling_ceiling(&self) -> Option<u64> {
        self.rolling_ceiling
    }

    /// Test hook: the rolling budget carried to the next tick.
    #[cfg(test)]
    pub(crate) const fn rolling_budget(&self) -> Option<u64> {
        self.rolling_budget
    }

    /// Test hook: one move, bypassing the plan.
    #[cfg(test)]
    pub(crate) fn move_now(&self, id: SegmentId, archive_available: bool) -> Outcome {
        let _ = self.probe.run(&self.usage, self.failures, false);
        let mover = Mover {
            fs: &self.fs,
            index: &self.index,
        };
        // Both leave files and row as they are; only the plan tells them apart.
        match mover.move_segment(id, archive_available) {
            Outcome::Unreadable => Outcome::Unverified,
            outcome => outcome,
        }
    }

    /// Test hook: one delete, bypassing the plan.
    #[cfg(test)]
    pub(crate) fn delete_now(&self, id: SegmentId, archive_available: bool) -> Outcome {
        let _ = self.probe.run(&self.usage, self.failures, false);
        Mover {
            fs: &self.fs,
            index: &self.index,
        }
        .delete_segment(id, archive_available)
    }
}
