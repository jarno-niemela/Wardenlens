//! What the API reads (ticket #63).

use std::sync::atomic::Ordering;

use wardenlens_core::storage::{SegmentIndex, StorageSnapshot, TickErrorKind, Tier};
use wardenlens_core::time::Timestamp;

use super::StorageLoop;
use super::report::TickReport;
use crate::fs::Fs;
use crate::probe::{ArchiveProbe, ProbeResult, VolumeUsage};
use crate::status;

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The snapshot of the latest tick (or of the start, before the first): the volumes of its last
    /// probe, the rows, the archive condition, the counts since start and the floor breaches.
    /// Publish it after every tick.
    #[must_use]
    pub const fn snapshot(&self) -> StorageSnapshot {
        self.snapshot
    }

    /// Files quarantined since the counter read `before`.
    pub(super) fn quarantined_since(&self, before: u64) -> u32 {
        let now = self.quarantine_count.load(Ordering::Relaxed);
        u32::try_from(now.saturating_sub(before)).unwrap_or(u32::MAX)
    }

    /// The hot video bytes the index totals report; 0 when they cannot be read. The one source
    /// of the hot figure for the status, the breach counter and the truncated-index alert.
    pub(super) fn hot_video_bytes(&self) -> u64 {
        self.index.totals().map_or(0, |t| t.hot.bytes)
    }

    /// One more breach per volume the first probe of a tick found under its floor (saturating).
    pub(super) fn count_breaches(&mut self, first: &ProbeResult) {
        // Without the index totals the hot video counts as 0: the reserve then counts only when
        // free space already meets it, so an index failure cannot invent a breach.
        let hot_video = self.hot_video_bytes();
        let n = status::breaches(
            first.hot.ok().map(|s| (s, hot_video)),
            &self.cfg.policy,
            &first.archive,
        );
        self.snapshot.floor_breaches_total = self.snapshot.floor_breaches_total.saturating_add(n);
    }

    /// Rebuild the snapshot after a tick. The hot floor is measured against the hot bytes of the
    /// index totals (0 when they cannot be read, as in the breach counter). `report` is `None` when the tick failed before it had
    /// one. The index is read again here; when that fails the rows of the last good read stay and
    /// the error kind is `index` unless the tick had its own.
    pub(super) fn record_tick(
        &mut self,
        now: Timestamp,
        probe: &ProbeResult,
        report: Option<&TickReport>,
        error: Option<TickErrorKind>,
    ) {
        let mut error = error;
        // A hot probe that failed after an action leaves the volume unmeasured, and the tick
        // itself completed: say why the hot volume is missing rather than show a clean tick.
        if report.is_some_and(|r| r.hot_probe_failed) {
            error = error.or(Some(TickErrorKind::HotVolume));
        }
        // The hot floor needs the hot bytes; when the rows cannot be read they count as 0 (as in
        // `count_breaches`), never the bytes of an older read.
        if let Some(rows) = status::read_rows(&self.index) {
            self.rows = rows;
        } else {
            error = error.or(Some(TickErrorKind::Index));
        }
        let policy = self.cfg.policy;
        let full = report.is_some_and(|r| r.archive_full);
        let archive_space = match probe.archive {
            ArchiveProbe::Available(space) => Some(space),
            _ => None,
        };
        if let Some(r) = report {
            let unverified = r
                .unverified
                .saturating_add(r.returned.as_ref().map_or(0, |p| p.unverified));
            self.add_unverified(unverified);
        }
        self.snapshot.quarantined_total = self.quarantine_count.load(Ordering::Relaxed);
        let hot_video = self.hot_video_bytes();
        let s = &mut self.snapshot;
        // The hot bytes come from the index totals, the same figure as `count_breaches`.
        let mut hot_rows = self.rows.0;
        hot_rows.bytes = hot_video;
        s.hot = status::tier_status(Tier::Hot, probe.hot.ok(), &policy, &hot_rows);
        s.archive = status::tier_status(Tier::Archive, archive_space, &policy, &self.rows.1);
        s.archive_condition = status::archive_condition(&probe.archive, full);
        s.last_tick = Some(now);
        s.last_error = error;
    }

    pub(super) fn add_unverified(&mut self, unverified: u32) {
        let s = &mut self.snapshot;
        s.unverified_total = s.unverified_total.saturating_add(u64::from(unverified));
    }
}
