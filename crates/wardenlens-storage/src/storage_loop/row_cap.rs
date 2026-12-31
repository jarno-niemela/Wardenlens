//! The cap on segment rows (retention; ADR 0005 section 6).

use wardenlens_core::storage::{MAX_OLDEST, SegmentId, SegmentIndex, Tier};
use wardenlens_core::time::Timestamp;

use super::StorageLoop;
use super::report::TickReport;
use crate::fs::Fs;
use crate::mover::{Outcome, Skip};
use crate::probe::{ProbeResult, VolumeUsage};

/// Ticks, per failed cap tick of the cycle, after which the row cap's cursors go back to the
/// oldest rows so that rows that could not be deleted are tried again.
const CAP_RETRY_TICKS: u32 = 16;

/// The row cap's paging cursor per tier: the key of the last row attempted.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct CapCursors {
    pub(super) archive: Option<(Timestamp, SegmentId)>,
    pub(super) hot: Option<(Timestamp, SegmentId)>,
}

impl CapCursors {
    const fn is_clear(&self) -> bool {
        self.archive.is_none() && self.hot.is_none()
    }

    const fn get(&self, tier: Tier) -> Option<(Timestamp, SegmentId)> {
        match tier {
            Tier::Hot => self.hot,
            _ => self.archive,
        }
    }

    const fn set(&mut self, tier: Tier, key: Option<(Timestamp, SegmentId)>) {
        match tier {
            Tier::Hot => self.hot = key,
            _ => self.archive = key,
        }
    }
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The retention bound on rows, run after the plan's actions with a bound of its own (the
    /// same `max_actions_per_tick`).
    ///
    /// With the archive available the rows of both tiers together may not exceed `max_rows`: the
    /// oldest deletable archive rows go first, and the hot tier gives only what is left above the
    /// archive's row count (`excess - archive_rows`). With the archive unavailable only the hot
    /// tier's own excess goes. Archive rows that cannot be deleted never cost hot video: the
    /// shortfall stays over the cap and is reported (`cap_delete_failed`, `cap_truncated`).
    /// Deletes use the normal protocol.
    ///
    /// Each tier pass has a bound of its own and a paging cursor carried across ticks (see
    /// `evict_oldest`). The cursors are cleared when the cap has nothing to do, when a pass wraps
    /// at the end of a tier, and, so that stuck rows are retried while new rows keep arriving
    /// behind the cursor, after `CAP_RETRY_TICKS` ticks for each failure of the cycle (a rare
    /// retry, so the stuck rows never take the bound from the deletable rows for long).
    pub(super) fn enforce_row_cap(&mut self, current: &mut ProbeResult, report: &mut TickReport) {
        self.row_cap_passes(current, report);
        self.cap_cycle_ticks = self.cap_cycle_ticks.saturating_add(1);
        if report.cap_delete_failed {
            self.cap_cycle_failures = self.cap_cycle_failures.saturating_add(1);
        }
        let due =
            self.cap_cycle_ticks >= CAP_RETRY_TICKS.saturating_mul(self.cap_cycle_failures.max(1));
        if due || self.cap_after.is_clear() {
            self.cap_after = CapCursors::default();
            self.cap_cycle_ticks = 0;
            self.cap_cycle_failures = 0;
        }
    }

    fn row_cap_passes(&mut self, current: &mut ProbeResult, report: &mut TickReport) {
        let Ok(totals) = self.index.totals() else {
            report.index_errors = report.index_errors.saturating_add(1);
            return;
        };
        let rows = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        let (hot_rows, archive_rows) = (rows(totals.hot.segments), rows(totals.archive.segments));
        let (from_archive, from_hot) = if current.archive.is_available() {
            let excess = hot_rows
                .saturating_add(archive_rows)
                .saturating_sub(self.max_rows);
            let a = excess.min(archive_rows);
            (a, excess.saturating_sub(a))
        } else {
            (0, hot_rows.saturating_sub(self.max_rows))
        };
        if from_archive > 0
            && self
                .evict_oldest(Tier::Archive, from_archive, current, report)
                .is_none()
        {
            return;
        }
        if from_hot > 0 {
            self.evict_oldest(Tier::Hot, from_hot, current, report);
        }
    }

    /// Delete up to `count` of `tier`'s oldest rows, attempting each row at most once per cycle.
    ///
    /// The tier has a paging cursor (`cap_after`) carried across ticks: the pass starts after the
    /// last row attempted, attempts rows oldest first until it has evicted `count` or spent the
    /// pass's own bound, and wraps to the oldest row at the end of the tier (once, up to where it
    /// started). A row whose delete fails (`DeleteFailed`) is skipped and counted, so any number
    /// of stuck rows cannot hold the cap back. Rows keyed behind the cursor (older than the last
    /// attempt) are not looked at again until the cursor wraps or is cleared (see
    /// `enforce_row_cap`), so the cap may evict newer rows before an older stuck one. Other
    /// outcomes (a stale row, an index error) are skipped without a flag; an archive that went
    /// away stops the archive pass without moving the cursor past the row.
    ///
    /// Returns the rows evicted, or `None` when the cap must stop for the tick: a failed read,
    /// the archive gone or a failed hot probe.
    fn evict_oldest(
        &mut self,
        tier: Tier,
        count: usize,
        current: &mut ProbeResult,
        report: &mut TickReport,
    ) -> Option<usize> {
        let mut used = 0_usize;
        let start = self.cap_after.get(tier);
        let mut after = start;
        let mut wrapped = false;
        let mut left = count;
        while left > 0 {
            let want = left.min(MAX_OLDEST);
            let Ok(page) = self.index.oldest(tier, after, want) else {
                report.index_errors = report.index_errors.saturating_add(1);
                return None;
            };
            let short = page.len() < want;
            for seg in &page {
                let key = (seg.ended_at, seg.id);
                if wrapped && start.is_some_and(|s| key > s) {
                    // A full cycle: everything up to where this pass started was attempted.
                    self.cap_after.set(tier, None);
                    return Some(count.saturating_sub(left));
                }
                if used >= self.cfg.max_actions_per_tick {
                    // Out of bound: what is left waits (the caller still takes the rest from the
                    // hot tier, which has its own bound).
                    report.cap_truncated = true;
                    return Some(count.saturating_sub(left));
                }
                used = used.saturating_add(1);
                let outcome = self.execute(seg.id, false, current.archive.is_available());
                self.account(outcome, report);
                if outcome == Outcome::Skipped(Skip::ArchiveUnavailable) {
                    // Not a failure and not attempted: the cursor stays before this row.
                    return None;
                }
                self.cap_after.set(tier, Some(key));
                after = Some(key);
                if outcome == Outcome::DeleteFailed {
                    report.cap_delete_failed = true;
                }
                if !outcome.succeeded() {
                    continue;
                }
                report.rows_evicted_over_cap = report.rows_evicted_over_cap.saturating_add(1);
                if tier == Tier::Hot {
                    self.hot_after_last_tick = self
                        .hot_after_last_tick
                        .map(|h| h.saturating_sub(seg.bytes));
                }
                *current = self.probe_now(false);
                if current.hot.is_err() {
                    report.hot_probe_failed = true;
                    return None;
                }
                left = left.saturating_sub(1);
                if left == 0 {
                    break;
                }
            }
            if left > 0 && short {
                // The end of the tier: the next pass starts at the oldest row.
                self.cap_after.set(tier, None);
                if wrapped || start.is_none() {
                    break;
                }
                wrapped = true;
                after = None;
            }
        }
        Some(count.saturating_sub(left))
    }
}
