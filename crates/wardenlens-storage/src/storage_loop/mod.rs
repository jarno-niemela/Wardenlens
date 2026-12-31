//! `StorageLoop::tick`: probe, plan, execute, re-probe after each action, at most N actions.

mod action;
mod build;
mod execute;
#[cfg(test)]
mod hooks;
mod hot_state;
mod planning;
mod quarantine;
mod reconciling;
mod report;
mod row_cap;
mod rows;
mod run;
mod share;
mod snapshot;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use wardenlens_core::storage::{SegmentIndex, StorageSnapshot, Tier};
use wardenlens_core::time::Timestamp;

use self::row_cap::CapCursors;
use self::share::Share;
use crate::config::StorageConfig;
use crate::error::TickError;
use crate::evict::SizedQuarantine;
use crate::fs::Fs;
use crate::index::SharedIndex;
use crate::probe::{ArchiveProbe, Probe, ProbeResult, UnavailableCause, VolumeUsage};
use crate::status::{self, TierRows};
use crate::stuck::StuckFiles;

pub use self::build::{Built, Storage};
pub use self::report::TickReport;

/// The cap on segment rows (SEC-2; ADR 0005 section 6). It bounds the memory of one plan (about
/// 40 MB per tier) and is enforced as a retention bound, after the plan's actions and with its
/// own per-tick bound. With the archive available, rows of both tiers together above it are
/// evicted oldest first (archive first, then hot); with the archive unavailable only the hot
/// tier's own excess is (hot video is never deleted because of archive rows). In normal
/// operation no tier then exceeds it and the plan never sees a truncated prefix. If a tier still does (rows
/// added from outside, faster than evicted), the plan is made from the oldest-first prefix, the
/// unseen archive rows are accounted for by their true total, and the report says so.
pub const MAX_SEGMENTS: usize = 1_000_000;
/// Consecutive ticks with an index error after which the report carries a health error.
pub const INDEX_ERROR_TICKS: u32 = 3;
/// Unfinished "archive returned" passes in a row after which the pass is backed off.
pub const RETURNED_PASS_TRIES: u32 = 3;
/// Idle ticks between two attempts of a backed-off "archive returned" pass (it reruns after 16
/// idle ticks).
pub const RETURNED_PASS_BACKOFF_TICKS: u32 = 16;
/// Most times one tick re-plans because the archive state changed under it.
pub const MAX_REPLANS: u32 = 2;

/// Told when quarantined files were evicted: they are evidence of a corruption, and an operator
/// should hear about it.
pub trait Observer: Send {
    /// This tick deleted `files` quarantined files of `tier`. Called at most once a tick for each
    /// tier, and only when at least one went: a file may refuse, so the number is not known before.
    fn quarantine_eviction(&self, tier: Tier, files: usize);
    /// `files` segments that cannot be read were deleted from the main disk: it was below its
    /// emergency reserve, and they could not move.
    fn unreadable_deleted(&self, _files: usize) {}
}

struct NoObserver;
impl Observer for NoObserver {
    fn quarantine_eviction(&self, _tier: Tier, _files: usize) {}
}

/// Probes, plans and executes. One per process, on one task; it is the only writer of `tier`.
pub struct StorageLoop<I, F, U> {
    cfg: StorageConfig,
    index: SharedIndex<I>,
    fs: F,
    usage: U,
    probe: Probe,
    failures: u32,
    rolling_budget: Option<u64>,
    rolling_ceiling: Option<u64>,
    hot_after_last_tick: Option<u64>,
    index_error_ticks: u32,
    archive_was_available: Option<bool>,
    returned_pending: bool,
    /// Consecutive "archive returned" passes that could not finish (walk cap or index error).
    returned_unfinished: u32,
    /// Ticks since the last unfinished pass, while the pass is backed off.
    returned_wait: u32,
    max_segments: usize,
    max_rows: usize,
    /// Per tier the key of the last row the row cap attempted: the next pass
    /// resumes after it, so stuck rows cannot hold the cap back.
    cap_after: CapCursors,
    /// Ticks, and ticks with a failed cap delete, since the cursors were last cleared.
    cap_cycle_ticks: u32,
    cap_cycle_failures: u32,
    /// Files whose deletion failed: left out of the plan until a rare retry.
    stuck: StuckFiles,
    /// Bytes deleted from the archive for a move that has not succeeded yet.
    room_made: u64,
    writes: Writes,
    /// Hot segments this tick deleted for the emergency reserve because they cannot be read;
    /// `None` until it has looked for them.
    unreadable_deleted: Option<u32>,
    /// Quarantined files this tick deleted, for the observer.
    evicted: Evictions,
    /// Who may use the actions of this tick.
    share: Share,
    /// The quarantine of the main disk, listed once a tick, without what was deleted since.
    hot_quarantine: Option<SizedQuarantine>,
    observer: Box<dyn Observer>,
    /// What the API reads (ticket #63): rebuilt after every tick.
    snapshot: StorageSnapshot,
    /// Files moved into a quarantine since start (bumped by `RealFs::quarantine`).
    quarantine_count: Arc<AtomicU64>,
    /// The rows of both tiers as last read; kept when the index cannot be read.
    rows: (TierRows, TierRows),
}

/// Quarantined files deleted, by tier.
#[derive(Debug, Default)]
struct Evictions {
    hot: usize,
    archive: usize,
}

impl Evictions {
    const fn of(&mut self, tier: Tier) -> &mut usize {
        match tier {
            Tier::Hot => &mut self.hot,
            _ => &mut self.archive,
        }
    }

    fn count(&mut self, tier: Tier) {
        let n = self.of(tier);
        *n = n.saturating_add(1);
    }

    /// How many of `tier`, and begin again.
    fn take(&mut self, tier: Tier) -> usize {
        std::mem::take(self.of(tier))
    }
}

/// Whether the archive takes what is written to it. With few actions per tick, moves that fail
/// would take them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Writes {
    Work,
    /// They failed until the archive counted as unavailable, or again since: one deletion on the
    /// main disk goes before the next move.
    FailedLast,
    /// As `FailedLast`, and that deletion is done.
    TryAgain,
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// Install the observer told of quarantined files that were evicted.
    pub fn set_observer(&mut self, observer: Box<dyn Observer>) {
        self.observer = observer;
    }

    /// Consecutive archive-side move failures (three make the archive unavailable).
    #[must_use]
    pub const fn move_failures(&self) -> u32 {
        self.failures
    }

    /// Seed the "was the archive available" state from the start-up probe (ADR 0005 section 9:
    /// start-up probe, then reconciliation, then the loop). Without it the first probe of the
    /// loop is never a return; with `false` the first available probe is, and the "archive
    /// returned" pass is due before any move.
    pub const fn set_initial_archive_state(&mut self, available: bool) {
        self.archive_was_available = Some(available);
    }

    /// Probe, plan and execute at most `max_actions_per_tick` actions, probing again after each.
    /// What has to leave the hot volume goes first, each move right after the archive deletions it
    /// needs; the archive's own deletions get the actions that are left (section 6).
    /// Quarantine evictions count toward that bound. After the plan the row cap (retention, see
    /// [`MAX_SEGMENTS`]) runs, each of its two tier passes on a bound of its own (the same
    /// `max_actions_per_tick` again), so a tick executes at most three times the bound and the cap
    /// never takes the plan's actions. A segment whose action did not succeed is never retried within the tick;
    /// the rest of the plan still runs, planned again when a file could not be deleted, and that file
    /// is left out of the next ticks until a rare retry.
    ///
    /// **Archive returned.** When any probe sees the archive change from unavailable to
    /// available, [`TickReport::archive_returned`] is reported and no move runs until the
    /// "archive returned" pass (section 9) has run: the loop keeps a *pending* flag that survives
    /// `Err` ticks. A tick that completes `Ok` with the archive available runs the pass itself,
    /// after its plan (the result is [`TickReport::returned`]), and clears the flag unless the
    /// pass hit the walk cap or an index error, in which case it runs again next tick. After
    /// [`RETURNED_PASS_TRIES`] unfinished passes in a row it runs only after
    /// [`RETURNED_PASS_BACKOFF_TICKS`] idle ticks and [`TickReport::returned_pass_unfinished`]
    /// is raised. While the flag is pending a tick plans no moves and evicts no archive video
    /// on behalf of one; once a pass has been unfinished, the hot side is also planned as if the
    /// archive were unavailable (the floor and the emergency reserve deletes run).
    ///
    /// # Errors
    /// [`TickError`]: the hot volume or the index cannot be read, or the planner refused its
    /// input. The next tick starts afresh.
    pub fn tick(&mut self, now: Timestamp) -> Result<TickReport, TickError> {
        // Only the first probe of a tick may clear the move failures.
        let quarantined_before = self.quarantine_count.load(Ordering::Relaxed);
        let first = self.probe_now(true);
        self.count_breaches(&first);
        if let Err(e) = first.hot {
            let e = TickError::HotVolume(e);
            self.record_tick(now, &first, None, Some(status::error_kind(&e)));
            return Err(e);
        }
        let mut report = TickReport {
            archive: first.archive,
            archive_full: false,
            hot: None,
            moved: 0,
            hot_unlink_left: 0,
            rolled_forward: 0,
            rows_dropped: 0,
            source_quarantined: 0,
            quarantined: 0,
            unverified: 0,
            archive_failures: 0,
            index_errors: 0,
            deleted: 0,
            delete_failed: 0,
            twins_left: 0,
            quarantine_evicted: 0,
            skipped: 0,
            truncated: false,
            replans: 0,
            archive_returned: false,
            index_health_error: false,
            segments_truncated: false,
            rows_evicted_over_cap: 0,
            cap_delete_failed: false,
            cap_truncated: false,
            quarantine_incomplete: false,
            rolling_deletes_refused: false,
            hot_alert: false,
            hot_probe_failed: false,
            returned: None,
            returned_pass_unfinished: false,
        };
        let mut executed = 0_usize;
        let mut current = first;

        // Quarantined files of the hot volume go first, when it is below its floor.
        self.begin_actions(&mut current, &mut executed, &mut report);

        let result = self.run_plan(now, &mut current, &mut executed, &mut report);
        report.archive = current.archive;
        // The hold survives an `Err` tick; it ends only when the pass has run to completion.
        report.archive_returned = self.returned_pending;
        // The pass runs on this task, after the plan's actions, so no move is in flight. With the
        // archive away again it cannot run, and the next tick that sees it available runs it. A
        // pass that hit the walk cap or an index error did not finish its work: the hold stays
        // and the pass runs again, but after [`RETURNED_PASS_TRIES`] unfinished passes in a row
        // only after [`RETURNED_PASS_BACKOFF_TICKS`] idle ticks (the walk is not repeated every
        // tick), with a persistent health error until one finishes. A new return runs the pass at
        // once but does not clear that unfinished state; only a finished pass does.
        let mut pass_index_errors = false;
        if result.is_ok() && self.returned_pending && current.archive.is_available() {
            let due = self.returned_unfinished < RETURNED_PASS_TRIES
                || self.returned_wait >= RETURNED_PASS_BACKOFF_TICKS;
            if due {
                let pass = self.run_returned_pass();
                pass_index_errors = pass.index_errors > 0;
                if pass.health_error() || pass.walk_cap_exceeded {
                    self.returned_unfinished = self.returned_unfinished.saturating_add(1);
                    self.returned_wait = 0;
                } else {
                    self.returned_pending = false;
                    self.returned_unfinished = 0;
                    self.returned_wait = 0;
                }
                report.returned = Some(pass);
            } else {
                self.returned_wait = self.returned_wait.saturating_add(1);
            }
        }
        report.returned_pass_unfinished = self.returned_pass_unfinished();
        // Only index failures count toward the index health (not a planner or probe error), the
        // returned pass's included.
        let index_failed =
            report.index_errors > 0 || pass_index_errors || matches!(result, Err(TickError::Index));
        self.index_error_ticks = if index_failed {
            self.index_error_ticks.saturating_add(1)
        } else {
            0
        };
        report.index_health_error = self.index_health_error();
        report.quarantined = self.quarantined_since(quarantined_before);
        let kind = result.as_ref().err().map(status::error_kind);
        self.record_tick(now, &current, Some(&report), kind);
        result.map(|()| report)
    }

    /// The index failed on [`INDEX_ERROR_TICKS`] consecutive ticks (a health error: the index is
    /// the problem, not the archive).
    #[must_use]
    pub const fn index_health_error(&self) -> bool {
        self.index_error_ticks >= INDEX_ERROR_TICKS
    }

    /// Probe both volumes and record what the probe saw, whichever probe it is (the first of the
    /// tick or one after an action): the failure count and every unavailable to available
    /// transition, which makes the "archive returned" pass (ticket #59) due.
    fn probe_now(&mut self, may_clear: bool) -> ProbeResult {
        let p = self.probe.run(&self.usage, self.failures, may_clear);
        if p.failures_cleared {
            self.failures = 0;
            self.writes = Writes::FailedLast;
        }
        let available = p.archive.is_available();
        // Failing writes make the archive come and go by themselves: nothing has changed then.
        let by_writes = p.failures_cleared
            || p.archive == ArchiveProbe::Unavailable(UnavailableCause::MoveFailures);
        if self.archive_was_available == Some(!available) && !by_writes {
            self.stuck.archive_changed();
        }
        if self.archive_was_available == Some(false) && available {
            self.returned_pending = true;
            // A new return runs the pass at once: only the wait is reset (made due). The count of
            // unfinished passes is sticky (it drives the health error and the degraded hot plan)
            // and only a finished pass clears it.
            self.returned_wait = RETURNED_PASS_BACKOFF_TICKS;
        }
        self.archive_was_available = Some(available);
        p
    }
}
