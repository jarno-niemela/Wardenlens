//! What one tick did.

use wardenlens_core::storage::HotState;

use crate::probe::ArchiveProbe;
use crate::reconcile::ReconcileReport;

/// What one tick did. Counts only: never a path, a camera or a time.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a flat report of independent facts; callers read each flag on its own"
)]
pub struct TickReport {
    /// The archive state of the last probe of the tick.
    pub archive: ArchiveProbe,
    /// The archive is available but cannot absorb the moves even after evicting everything
    /// (`archive_full`); it behaves like unavailable.
    pub archive_full: bool,
    /// The planner's state of the hot volume.
    pub hot: Option<HotState>,
    /// The operator must be alerted about the hot volume, in three cases: the plan is in
    /// `RollingBuffer`; or in `Unsatisfiable` while the archive is not `Available` (the buffer is
    /// then rolling but this tick happened to delete nothing); or in `Unsatisfiable` because the
    /// floor raised by the emergency reserve is unreachable, whatever the archive state. See
    /// [`HotState::RollingBuffer`].
    pub hot_alert: bool,
    /// Moves completed (M1-M9).
    pub moved: u32,
    /// Moves whose row committed but whose hot file could not be unlinked.
    pub hot_unlink_left: u32,
    /// Bad hot files resolved to an archive copy (the M1 cell).
    pub rolled_forward: u32,
    /// Rows dropped by the M1 cells (`missing`, `size_mismatch`).
    pub rows_dropped: u32,
    /// Hot segments quarantined after a read error.
    pub source_quarantined: u32,
    /// Files moved into a quarantine this tick, whatever the reason (source, move cells, stale
    /// twin, delete twin, the "archive returned" pass). Counted at `Fs::quarantine`.
    pub quarantined: u32,
    /// Segments left alone because nothing could be concluded.
    pub unverified: u32,
    /// Archive-side move failures this tick.
    pub archive_failures: u32,
    /// Index failures this tick (a segment skipped).
    pub index_errors: u32,
    /// Segments deleted.
    pub deleted: u32,
    /// Deletes that left a non-regular twin (a symlink, FIFO, ...) on the other tier alone: it is
    /// not a segment, so the row went anyway; counted so it is never silent.
    pub twins_left: u32,
    /// Deletes that could not unlink or fsync.
    pub delete_failed: u32,
    /// Quarantined files deleted: before the video of their volume.
    pub quarantine_evicted: u32,
    /// Actions skipped for a stale plan or an unavailable archive, and moves for which no room
    /// could be made (a deletion failed).
    pub skipped: u32,
    /// The plan held more actions than the per-tick bound; the rest waits for the next tick.
    pub truncated: bool,
    /// Times the plan was recomputed because the archive state changed mid-tick.
    pub replans: u32,
    /// The "archive returned" pass of section 9 (ticket #59) is pending: some probe (this tick's
    /// or an earlier tick's, including one whose tick failed) saw the archive change from
    /// unavailable to available and no tick has completed `Ok` since. This tick planned no move.
    /// It is a pending flag, not an edge: it is reported once, by the first tick that completes.
    pub archive_returned: bool,
    /// The index failed (an error on a segment, or a failed read) on [`INDEX_ERROR_TICKS`](super::INDEX_ERROR_TICKS)
    /// consecutive ticks. A tick that returns [`TickError::Index`](crate::TickError::Index) has no report: read
    /// [`StorageLoop::index_health_error`](super::StorageLoop::index_health_error) then.
    pub index_health_error: bool,
    /// A quarantine listing hit the entry bound or failed: some quarantined files were not seen
    /// (health flag; what was seen was still evicted in order).
    pub quarantine_incomplete: bool,
    /// The plan was made from a truncated prefix of the index, so its rolling-buffer deletes of
    /// hot video were refused (the budget would be computed from an understated total).
    pub rolling_deletes_refused: bool,
    /// A tier (either) holds more segments than the loop plans from: the plan used the oldest-first
    /// prefix (health warning; moves and floor deletes still run).
    pub segments_truncated: bool,
    /// A row-cap delete failed this tick (`DeleteFailed`): a row that cannot be deleted (health
    /// warning). The cap continues past it with its paging cursor and retries it when the
    /// cursor wraps. A row skipped because the archive went away is not a failure.
    pub cap_delete_failed: bool,
    /// The row cap ran out of its own per-tick bound with rows still over the cap.
    pub cap_truncated: bool,
    /// Segments evicted (oldest first) because the rows of both tiers exceeded [`MAX_SEGMENTS`](super::MAX_SEGMENTS).
    /// They are counted in `deleted` too.
    pub rows_evicted_over_cap: u32,
    /// The hot volume could not be probed after an action; the tick stopped.
    pub hot_probe_failed: bool,
    /// The "archive returned" pass has been unfinished [`RETURNED_PASS_TRIES`](super::RETURNED_PASS_TRIES) times in a row and
    /// is backed off (a persistent health error until a pass finishes).
    pub returned_pass_unfinished: bool,
    /// The "archive returned" pass of section 9 ran at the end of this tick (it is due on the
    /// tick that reports `archive_returned`, and clears the hold on moves). Its scope is strictly
    /// limited because the recorders are running: only keys with an archive file, a
    /// `tier = archive` row or a `tier = hot` row whose hot file is missing; only the archive
    /// `.part` rule; never a hot `.part`, never a hot-only key, and for a key without a row never
    /// the hot file. `None` on every other
    /// tick, and on the returning tick when the archive was away again at its end (the hold
    /// stays until a tick that can run the pass).
    pub returned: Option<ReconcileReport>,
}
