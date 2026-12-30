//! `StorageLoop::tick`: probe, plan, execute, re-probe after each action, at most N actions.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use wardenlens_core::storage::{
    ArchiveAccount, ArchiveState, ArchiveStatus, Carried, HotState, MAX_OLDEST, Plan, PlanInput,
    SegmentId, SegmentIndex, StorageSnapshot, StoredSegment, TickErrorKind, Tier,
    effective_reserve_bytes, hot_floor, plan_carried,
};
use wardenlens_core::time::Timestamp;
use wardenlens_fsutil::RootDir;

use crate::candidates::{Candidates, hot_spares};
use crate::config::StorageConfig;
use crate::error::{StorageError, TickError};
use crate::evict::{self, Candidate, SizedQuarantine};
use crate::files::{RequestFiles, SegmentLookup, StorageFiles};
use crate::fs::{ArchiveSlot, Fs, RealFs};
use crate::index::SharedIndex;
use crate::mover::{Mover, Outcome, Skip};
use crate::probe::{ArchiveProbe, Probe, ProbeResult, UnavailableCause, VolumeUsage};
use crate::reconcile::{Mode, ReconcileReport, Reconciled, Reconciler};
use crate::status::{self, TierRows};
use crate::steps::{
    Kind, Limits, Place, Reason, Step, Subjects, delete_before_moves, given_up_bytes, steps,
};
use crate::stuck::StuckFiles;

/// The cap on segment rows (SEC-2; ADR 0005 section 6). It bounds the memory of one plan (about
/// 40 MB per tier) and is enforced as a retention bound, after the plan's actions and with its
/// own per-tick bound. With the archive available, rows of both tiers together above it are
/// evicted oldest first (archive first, then hot); with the archive unavailable only the hot
/// tier's own excess is (hot video is never deleted because of archive rows). In normal
/// operation no tier then exceeds it and the plan never sees a truncated prefix. If a tier still does (rows
/// added from outside, faster than evicted), the plan is made from the oldest-first prefix, the
/// unseen archive rows are accounted for by their true total, and the report says so.
pub const MAX_SEGMENTS: usize = 1_000_000;
/// Ticks, per failed cap tick of the cycle, after which the row cap's cursors go back to the
/// oldest rows so that rows that could not be deleted are tried again.
const CAP_RETRY_TICKS: u32 = 16;
/// Consecutive ticks with an index error after which the report carries a health error.
pub const INDEX_ERROR_TICKS: u32 = 3;
/// Unfinished "archive returned" passes in a row after which the pass is backed off.
pub const RETURNED_PASS_TRIES: u32 = 3;
/// Idle ticks between two attempts of a backed-off "archive returned" pass (it reruns after 16
/// idle ticks).
pub const RETURNED_PASS_BACKOFF_TICKS: u32 = 16;
/// Most times one tick re-plans because the archive state changed under it.
pub const MAX_REPLANS: u32 = 2;

/// New plans per tick because something refused (each one loads all rows again).
const MAX_REFUSAL_REPLANS: u32 = 2;
/// While the main disk is below its emergency reserve: moves per tick that cost no action because
/// the file cannot be read. With few actions per tick they would else take them all.
const MAX_FREE_TRIES: usize = 64;

/// Told before quarantined files are evicted (the files are evidence of a corruption: an
/// operator should hear about it first).
pub trait Observer: Send {
    /// `files` quarantined files of `tier` are about to be deleted, oldest first.
    fn quarantine_eviction(&self, tier: Tier, files: usize);
    /// `files` segments that cannot be read were deleted from the main disk: it was below its
    /// emergency reserve, and they could not move.
    fn unreadable_deleted(&self, _files: usize) {}
}

struct NoObserver;
impl Observer for NoObserver {
    fn quarantine_eviction(&self, _tier: Tier, _files: usize) {}
}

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
    /// The index failed (an error on a segment, or a failed read) on [`INDEX_ERROR_TICKS`]
    /// consecutive ticks. A tick that returns [`TickError::Index`] has no report: read
    /// [`StorageLoop::index_health_error`] then.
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
    /// Segments evicted (oldest first) because the rows of both tiers exceeded [`MAX_SEGMENTS`].
    /// They are counted in `deleted` too.
    pub rows_evicted_over_cap: u32,
    /// The hot volume could not be probed after an action; the tick stopped.
    pub hot_probe_failed: bool,
    /// The "archive returned" pass has been unfinished [`RETURNED_PASS_TRIES`] times in a row and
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
    /// With one action per tick every second tick is a probe of a frozen archive.
    probe_turn: bool,
    observer: Box<dyn Observer>,
    /// What the API reads (ticket #63): rebuilt after every tick.
    snapshot: StorageSnapshot,
    /// Files moved into a quarantine since start (bumped by `RealFs::quarantine`).
    quarantine_count: Arc<AtomicU64>,
    /// The rows of both tiers as last read; kept when the index cannot be read.
    rows: (TierRows, TierRows),
}

/// How one plan treats the archive.
#[derive(Debug, Clone, Copy, Default)]
struct PlanMode {
    /// The archive counts as unavailable (its true total is unknown).
    archive_unknown: bool,
    /// The "archive returned" hold has outlived an unfinished pass: plan the hot side as if the
    /// archive were unavailable, the emergency reserve acting as a floor.
    held: bool,
    /// Plan with the hot video out of sight (only the archive's own floor).
    archive_only: bool,
}

/// The archive's quarantine as one tick sees it; a file that was tried is `None`.
type ArchiveQuarantine = Vec<Option<(Candidate, u64)>>;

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

/// What the plans of one tick share.
#[derive(Default)]
struct TickState {
    /// Actions `(segment, is a move)` that did not succeed. They are never retried within the tick.
    /// A failed move does not forbid the delete that the floor then demands (a different action).
    failed: HashSet<(SegmentId, bool)>,
    replans: u32,
    /// The hot quarantine is evicted for a plan's deletes once per tick.
    hot_quarantine_done: bool,
    /// Listed once per tick, when a plan first needs space on the archive.
    archive_quarantine: Option<ArchiveQuarantine>,
    /// The observer has been told about the archive's quarantine.
    announced: bool,
    refusal_replans: u32,
    /// Segments that could not be moved in this tick for a reason of their own.
    unmovable: Vec<SegmentId>,
    /// While the archive is frozen: deletions there that may still fail in this tick.
    probes_left: usize,
    /// A deletion on the archive was skipped (it went away, or the index failed): nothing newer
    /// goes there in this tick.
    archive_closed: bool,
    /// Moves of files that cannot be read which still cost no action ([`MAX_FREE_TRIES`]).
    free_tries: usize,
}

/// One plan while it is carried out.
struct Run<'a> {
    account: Option<ArchiveAccount>,
    /// What can be deleted on the archive.
    candidates: Candidates,
    /// Bytes of hot video left.
    hot_left: u64,
    /// Bytes that should have left the main disk by a deletion, but refused.
    hot_short: u64,
    /// The deletion on the main disk that comes before the next try while writes fail.
    owed: Option<SegmentId>,
    /// Something refused, and only a new plan finds what goes instead.
    refused: bool,
    planned_available: bool,
    max_actions: usize,
    /// The hot volume's emergency reserve; its percentage floor when all its video would not
    /// reach the reserve.
    reserve: u64,
    tick: &'a mut TickState,
    current: &'a mut ProbeResult,
    /// Actions of this tick.
    executed: &'a mut usize,
    report: &'a mut TickReport,
}

impl Run<'_> {
    fn shortfall(&self, bytes: u64) -> u64 {
        self.account.map_or(0, |a| a.shortfall(bytes))
    }

    /// Whether a deletion on the archive is due for `reason`, after what the steps before it did.
    fn still_due(&self, reason: Reason) -> bool {
        !self.tick.archive_closed
            && match reason {
                Reason::Move(id, bytes) => {
                    !self.tick.failed.contains(&(id, true)) && self.shortfall(bytes) > 0
                }
                Reason::WaitingMoves => true,
                Reason::OwnFloor => {
                    let left = self.candidates.bytes();
                    self.account.is_some_and(|a| a.own_excess_due(left))
                }
            }
    }

    /// Whether the archive cannot take a segment of `bytes`, whatever is deleted there.
    fn archive_cannot_take(&self, bytes: u64) -> bool {
        self.account
            .is_none_or(|a| a.shortfall(bytes) > 0 && self.candidates.is_empty())
    }

    /// Whether the hot volume is below its emergency reserve now.
    fn below_reserve(&self) -> bool {
        self.current
            .hot
            .is_ok_and(|space| space.free_bytes < self.reserve)
    }

    /// Whether to plan again because something refused: a few times per tick.
    fn may_replan(&mut self) -> bool {
        let may = self.tick.refusal_replans < MAX_REFUSAL_REPLANS;
        self.tick.refusal_replans = self.tick.refusal_replans.saturating_add(u32::from(may));
        may
    }
}

/// How the steps of a plan ended early.
enum Ended {
    /// No action is left.
    OutOfActions,
    /// The archive came or went, or something the plan counted on did not happen (a file could not
    /// be deleted, a move failed): plan again.
    Replan,
    /// The hot volume cannot be probed: the tick stops.
    HotProbeFailed,
}

/// What one step did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    /// Nothing, and nothing is known about the file (or it is a move the archive failed).
    None,
    /// The file could not be moved for a reason of its own: others move instead.
    Unmovable,
    /// As `Unmovable`, and the reason is that the file cannot be read.
    Unreadable,
    /// The file could not be deleted: it is left out of the next plans.
    Undeletable,
    /// The file or row is gone from where it was.
    Done,
    /// The segment is in the archive and takes up space there.
    MovedIn,
}

/// Which tiers were cut to their oldest-first prefix by the segment cap.
#[derive(Debug, Clone, Copy, Default)]
struct Truncated {
    hot: bool,
    archive: bool,
}

impl Truncated {
    const fn any(self) -> bool {
        self.hot || self.archive
    }
}

/// The loop and the `SegmentFiles` implementation that share one index and one archive handle.
pub type Built<I, F, U> = (StorageLoop<I, F, U>, StorageFiles<I>);

/// Builds the loop and the `SegmentFiles` implementation.
pub struct Storage;

impl Storage {
    /// Open the hot root (refusing to start when it is unusable) and build the loop on the real
    /// file system.
    ///
    /// Not available to a production build (`test-support` only): its [`StorageFiles`] reads rows
    /// through the loop's own bare lock, which the request path must never use (#420). The
    /// service builds with [`open_on`](Self::open_on), which requires a lookup.
    ///
    /// # Errors
    /// [`StorageError::HotRoot`], [`StorageError::NoActions`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn open<I, U>(
        cfg: StorageConfig,
        index: I,
        usage: U,
    ) -> Result<Built<I, RealFs, U>, StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
    {
        Self::open_with(cfg, index, usage, |fs| fs)
    }

    /// As [`open`](Self::open), with `wrap` applied to the real file system (tests wrap it in a
    /// fault injector).
    ///
    /// # Errors
    /// As [`open`](Self::open).
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_with<I, U, F>(
        cfg: StorageConfig,
        index: I,
        usage: U,
        wrap: impl FnOnce(RealFs) -> F,
    ) -> Result<Built<I, F, U>, StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
        F: Fs,
    {
        let hot = RootDir::open(&cfg.hot_root).map_err(StorageError::HotRoot)?;
        let index = SharedIndex::new(index);
        let (looper, hot, slot) = Self::build(hot, cfg, index.clone(), usage, wrap)?;
        let files = StorageFiles::new(index, hot, slot);
        Ok((looper, files))
    }

    /// Builds the loop on a hot root that the caller has already opened, so that the
    /// caller (the service) opens the hot root once and shares it with its recorders.
    /// `cfg.hot_root` is then not read.
    ///
    /// # Errors
    /// [`StorageError::NoActions`].
    pub fn open_on<I, U>(
        hot: RootDir,
        cfg: StorageConfig,
        index: I,
        usage: U,
        lookup: Arc<dyn SegmentLookup>,
    ) -> Result<(StorageLoop<I, RealFs, U>, RequestFiles), StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
    {
        let (looper, hot, slot) = Self::build(hot, cfg, SharedIndex::new(index), usage, |fs| fs)?;
        Ok((looper, RequestFiles::new(lookup, hot, slot)))
    }

    /// The loop and the two handles that the file ports share, with `wrap` applied to the real
    /// file system.
    #[expect(
        clippy::type_complexity,
        reason = "private: the loop and the two shared handles, split by the two public callers"
    )]
    fn build<I, U, F>(
        hot: RootDir,
        cfg: StorageConfig,
        index: SharedIndex<I>,
        usage: U,
        wrap: impl FnOnce(RealFs) -> F,
    ) -> Result<(StorageLoop<I, F, U>, Arc<RootDir>, Arc<ArchiveSlot>), StorageError>
    where
        I: SegmentIndex,
        U: VolumeUsage,
        F: Fs,
    {
        if cfg.max_actions_per_tick == 0 {
            return Err(StorageError::NoActions);
        }
        let hot = Arc::new(hot);
        let slot = Arc::new(ArchiveSlot::default());
        let shared_hot = Arc::clone(&hot);
        let shared_slot = Arc::clone(&slot);
        let probe = Probe::new(
            Arc::clone(&hot),
            &cfg.archive_root,
            Arc::clone(&slot),
            allow_same(&cfg),
        );
        let quarantine_count = Arc::new(AtomicU64::new(0));
        let fs = wrap(RealFs::new(hot, slot, Arc::clone(&quarantine_count)));
        let looper = StorageLoop {
            cfg,
            index,
            fs,
            usage,
            probe,
            failures: 0,
            rolling_budget: None,
            rolling_ceiling: None,
            hot_after_last_tick: None,
            index_error_ticks: 0,
            archive_was_available: None,
            returned_pending: false,
            returned_unfinished: 0,
            returned_wait: 0,
            max_segments: MAX_SEGMENTS,
            max_rows: MAX_SEGMENTS,
            cap_after: CapCursors::default(),
            cap_cycle_ticks: 0,
            cap_cycle_failures: 0,
            stuck: StuckFiles::default(),
            room_made: 0,
            writes: Writes::Work,
            unreadable_deleted: None,
            probe_turn: false,
            observer: Box::new(NoObserver),
            snapshot: StorageSnapshot::initial(),
            quarantine_count,
            rows: (TierRows::default(), TierRows::default()),
        };
        Ok((looper, shared_hot, shared_slot))
    }
}

#[cfg(feature = "test-support")]
const fn allow_same(cfg: &StorageConfig) -> bool {
    cfg.allow_same_filesystem
}

#[cfg(not(feature = "test-support"))]
const fn allow_same(_cfg: &StorageConfig) -> bool {
    false
}

fn archive_state(p: &ArchiveProbe) -> ArchiveState {
    match p {
        ArchiveProbe::Available(space) => ArchiveState::Available(*space),
        _ => ArchiveState::Unavailable,
    }
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// Install the observer told before quarantined files are evicted.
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
        self.evict_hot_quarantine(&mut current, &mut executed, &mut report);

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

    /// The snapshot of the latest tick (or of the start, before the first): the volumes of its last
    /// probe, the rows, the archive condition, the counts since start and the floor breaches.
    /// Publish it after every tick.
    #[must_use]
    pub const fn snapshot(&self) -> StorageSnapshot {
        self.snapshot
    }

    /// Files quarantined since the counter read `before`.
    fn quarantined_since(&self, before: u64) -> u32 {
        let now = self.quarantine_count.load(Ordering::Relaxed);
        u32::try_from(now.saturating_sub(before)).unwrap_or(u32::MAX)
    }

    /// The hot video bytes the index totals report; 0 when they cannot be read. The one source
    /// of the hot figure for the status, the breach counter and the truncated-index alert.
    fn hot_video_bytes(&self) -> u64 {
        self.index.totals().map_or(0, |t| t.hot.bytes)
    }

    /// One more breach per volume the first probe of a tick found under its floor (saturating).
    fn count_breaches(&mut self, first: &ProbeResult) {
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
    fn record_tick(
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

    fn add_unverified(&mut self, unverified: u32) {
        let s = &mut self.snapshot;
        s.unverified_total = s.unverified_total.saturating_add(u64::from(unverified));
    }

    /// The "archive returned" pass of section 9 (see [`crate::reconcile`]): only keys with an
    /// archive file, a `tier = archive` row or a `tier = hot` row whose hot file is missing;
    /// only the archive `.part` rule; never a hot `.part`, never a hot-only key, and for a key
    /// without a row never the hot file.
    fn run_returned_pass(&self) -> ReconcileReport {
        Reconciler::new(
            &self.fs,
            &self.index,
            Mode::Returned,
            true,
            self.cfg.walk_max_entries,
            self.cfg.walk_max_dir_rows,
        )
        .run()
        .report
    }

    /// The start-up reconciliation of section 9: probe both volumes, then walk the roots and
    /// apply the per-key decision table. Run it once, after the index is open and before the
    /// recorders and [`tick`](Self::tick) start. With the archive unavailable it concludes nothing
    /// from an absent archive file: every archive row and file stays, and the report says so
    /// (the "archive returned" pass resolves them when the archive comes back; this call seeds the
    /// loop so that the first available probe counts as that return).
    ///
    /// The result holds counts (never a name) and the newest key seen per camera, for the
    /// recorder's seed. An entry cap that was exceeded is reported (`walk_cap_exceeded`), not an
    /// error: the service starts anyway.
    ///
    /// # Errors
    /// [`TickError::HotVolume`] when the hot volume cannot be probed.
    pub fn reconcile_startup(&mut self) -> Result<Reconciled, TickError> {
        let p = self.probe_now(true);
        p.hot.map_err(TickError::HotVolume)?;
        let done = Reconciler::new(
            &self.fs,
            &self.index,
            Mode::Startup,
            p.archive.is_available(),
            self.cfg.walk_max_entries,
            self.cfg.walk_max_dir_rows,
        )
        .run();
        self.add_unverified(done.report.unverified);
        // Its quarantines went through `Fs::quarantine` like every other. The archive condition
        // of this probe seeds the snapshot until the first tick.
        self.snapshot.quarantined_total = self.quarantine_count.load(Ordering::Relaxed);
        self.snapshot.archive_condition = status::archive_condition(&p.archive, false);
        Ok(done)
    }

    /// The "archive returned" pass could not finish [`RETURNED_PASS_TRIES`] times in a row (the
    /// walk cap or the index): it is backed off, the hold on moves stays, and the hot tier is
    /// planned as if the archive were unavailable. A health error until a pass finishes.
    #[must_use]
    pub const fn returned_pass_unfinished(&self) -> bool {
        self.returned_pending && self.returned_unfinished >= RETURNED_PASS_TRIES
    }

    /// The index failed on [`INDEX_ERROR_TICKS`] consecutive ticks (a health error: the index is
    /// the problem, not the archive).
    #[must_use]
    pub const fn index_health_error(&self) -> bool {
        self.index_error_ticks >= INDEX_ERROR_TICKS
    }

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

    fn make_plan(
        &self,
        current: &ProbeResult,
        segments: &[StoredSegment],
        now: Timestamp,
        hot_total: u64,
        mode: PlanMode,
        carried: &Carried,
    ) -> Result<Plan, TickError> {
        let PlanMode {
            archive_unknown,
            held,
            archive_only,
        } = mode;
        let hot_space = current.hot.map_err(TickError::HotVolume)?;
        // No cap on `ingested`: it only seeds the rolling budget (`hot_total - ingested`), which
        // matters only when the floor is unreachable, i.e. `free + hot_total < floor <= capacity`.
        // An ingest above the used space (`capacity - free`) would give `hot_total >= ingested >
        // capacity - free`, so `free + hot_total > capacity`: the floor is reachable and the
        // seed is never used. A cap could therefore never change a plan.
        let ingested = self
            .hot_after_last_tick
            .map_or(0, |after| hot_total.saturating_sub(after));
        // `archive_only` plans with the hot video out of sight: the planner then plans no move and
        // no eviction on behalf of one, only what the archive's own floor needs.
        let visible: Vec<StoredSegment>;
        let used: &[StoredSegment] = if archive_only {
            visible = segments
                .iter()
                .filter(|s| s.tier != Tier::Hot)
                .copied()
                .collect();
            &visible
        } else {
            segments
        };
        // Held ticks plan with the archive unavailable: the planner's reserve floor and, when the
        // floor is unreachable, the rolling buffer apply.
        let policy = self.cfg.policy;
        let input = PlanInput {
            hot: hot_space,
            archive: if archive_unknown || held {
                ArchiveState::Unavailable
            } else {
                archive_state(&current.archive)
            },
            segments: used,
            now,
            policy,
            ingested_bytes: ingested,
            rolling_budget: self.rolling_budget,
            rolling_ceiling: self.rolling_ceiling,
        };
        plan_carried(&input, carried).map_err(TickError::Plan)
    }

    /// What earlier ticks left for the next plan of the loaded rows. While the archive is frozen
    /// all its video counts as undeletable, except in the part of the tick that probes it. So does
    /// `standin` (the rows not loaded) when none of the loaded ones can go.
    fn carried(
        &mut self,
        rows: &[StoredSegment],
        truncated: Truncated,
        standin: Option<SegmentId>,
        tick: &TickState,
    ) -> Carried {
        let of = |tier| rows.iter().filter(move |s| s.tier == tier).map(|s| &s.id);
        let hot_complete = !truncated.hot;
        let mut undeletable = self.stuck.hot.held_back(of(Tier::Hot), hot_complete);
        let archive = of(Tier::Archive);
        undeletable.extend(self.stuck.archive.held_back(archive, !truncated.archive));
        // A retry lets in everything, but nothing twice in a tick.
        let refused =
            |id: &SegmentId| self.stuck.hot.tries(id) > 0 || self.stuck.archive.tries(id) > 0;
        let failed = tick.failed.iter().filter(|(_, is_move)| !is_move);
        undeletable.extend(failed.map(|(id, _)| *id).filter(refused));
        let probing = tick.probes_left > 0;
        let left = of(Tier::Archive).any(|id| Some(*id) != standin && !undeletable.contains(id));
        if !left || (self.stuck.archive.frozen() && !probing) {
            undeletable.extend(of(Tier::Archive).copied().chain(standin));
        }
        Carried {
            room_made: self.room_made,
            undeletable,
            retried: of(Tier::Hot)
                .map(|id| (*id, self.stuck.hot.tries(id)))
                .filter(|(_, n)| *n > 0)
                .collect(),
            unmovable: self.stuck.unmovable(of(Tier::Hot), hot_complete),
        }
    }

    /// How many deletions on a frozen archive may fail in this tick: half of the actions go to
    /// files that were never tried, so that the first one that can be deleted is found soon.
    fn probes(&mut self) -> usize {
        if !self.stuck.archive.frozen() {
            return 0;
        }
        let half = self.cfg.max_actions_per_tick / 2;
        if half > 0 {
            return half;
        }
        self.probe_turn = !self.probe_turn;
        usize::from(self.probe_turn)
    }

    /// `segments` plus the archive's quarantined files as its oldest segments, so that the plan
    /// deletes them before video and counts the space they give back. Returns what every id stands
    /// for; `standin` is not in it.
    fn with_quarantine(
        mut segments: Vec<StoredSegment>,
        standin: Option<SegmentId>,
        quarantine: Option<&ArchiveQuarantine>,
    ) -> (Vec<StoredSegment>, Subjects) {
        let mut subjects: Subjects = segments
            .iter()
            .filter(|s| Some(s.id) != standin)
            .map(|s| {
                let place = match s.tier {
                    Tier::Hot => Place::Hot,
                    _ => Place::Archive,
                };
                (s.id, (place, s.bytes))
            })
            .collect();
        let mut last_id = segments.iter().map(|s| s.id.as_u64()).max().unwrap_or(0);
        for (at, file) in quarantine.into_iter().flatten().enumerate() {
            let (Some((_, bytes)), Some(id)) = (file, last_id.checked_add(1)) else {
                continue;
            };
            last_id = id;
            let id = SegmentId::new(id);
            segments.push(StoredSegment {
                id,
                tier: Tier::Archive,
                bytes: *bytes,
                ended_at: Timestamp::from_unix_millis(i64::MIN),
            });
            subjects.insert(id, (Place::Quarantine(at), *bytes));
        }
        (segments, subjects)
    }

    /// The plan and its actions, then the row cap (retention, never a safety action: it runs
    /// last and has a bound of its own, so it cannot consume the plan's actions).
    fn run_plan(
        &mut self,
        now: Timestamp,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> Result<(), TickError> {
        let planned = self.plan_and_execute(now, current, executed, report);
        let files = usize::try_from(self.unreadable_deleted.take().unwrap_or(0));
        let files = files.unwrap_or(usize::MAX);
        if files > 0 {
            self.observer.unreadable_deleted(files);
        }
        self.stuck.end_tick();
        planned?;
        if !report.hot_probe_failed {
            self.enforce_row_cap(current, report);
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one loop: plan, quarantine first, execute, replan"
    )]
    fn plan_and_execute(
        &mut self,
        now: Timestamp,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> Result<(), TickError> {
        let mut tick = TickState {
            probes_left: self.probes(),
            free_tries: MAX_FREE_TRIES,
            ..TickState::default()
        };
        loop {
            current.hot.map_err(TickError::HotVolume)?;
            let (segments, truncated) = self.load_segments()?;
            report.segments_truncated |= truncated.any();
            let hot_total = segments
                .iter()
                .filter(|s| s.tier == Tier::Hot)
                .try_fold(0_u64, |a, s| a.checked_add(s.bytes))
                .unwrap_or(u64::MAX);
            let planned_available = current.archive.is_available();
            // An archive cut to its prefix would understate its total, and with it the room the
            // planner computes (free plus archive video): see `with_unseen_archive`.
            // If the true total cannot be read, the archive counts as unavailable for this tick's
            // archive-driven decisions (no moves, no archive evictions).
            let (loaded, standin, degraded) = if truncated.archive && planned_available {
                if let Ok((all, id)) = self.with_unseen_archive(&segments) {
                    (all, id, false)
                } else {
                    report.index_errors = report.index_errors.saturating_add(1);
                    (segments, None, true)
                }
            } else {
                (segments, None, false)
            };
            let mut carried = self.carried(&loaded, truncated, standin, &tick);
            carried.unmovable.extend(&tick.unmovable);
            // The loaded rows and the quarantined files: every executed id must be one of them (the
            // `with_unseen_archive` stand-in, or any unloaded id, is never executed).
            let (plan_segments, subjects) =
                Self::with_quarantine(loaded, standin, tick.archive_quarantine.as_ref());
            // While the "archive returned" pass is pending no move runs and no archive video is
            // evicted on behalf of one (only the archive's own floor evictions stay). The hot side
            // keeps its plain plan until a pass has been unfinished; then it is planned as if the
            // archive were unavailable (below), so a pass that never finishes cannot starve the
            // hot volume (never ENOSPC).
            let hold = self.returned_pending && planned_available;
            // A hold that has outlived a pass that could not finish no longer waits: the hot side
            // is planned as if the archive were unavailable (the floor and reserve deletes run, so
            // the recorder cannot fill the volume), still with no move. The first held tick of a
            // healthy return keeps the plain hold: its pass finishes that very tick.
            let hold_degraded = hold && self.returned_unfinished > 0;
            let mode = PlanMode {
                archive_unknown: degraded,
                held: hold_degraded,
                archive_only: false,
            };
            let planned =
                self.make_plan(current, &plan_segments, now, hot_total, mode, &carried)?;
            // From a truncated hot prefix the rolling buffer's budget is understated: refuse the
            // hot video it gives up (and say so) rather than lose video on a wrong number. An
            // archive-only truncation does not touch the hot numbers.
            // Degraded (the archive's true total unknown): the plan treated the archive as
            // unavailable, so its floor and reserve hot deletes run (ENOSPC safety outranks a
            // possible move); they are not refused.
            let refuse_hot = truncated.hot && planned.hot == HotState::RollingBuffer;
            let mut todo = steps(&planned, &subjects, Limits { hold, refuse_hot });
            let mut account = planned.archive_account;
            let mut archive_status = planned.archive;
            if hold {
                // The archive's own-floor evictions stay while held (they are not on behalf of a
                // move): the same plan with the hot video out of sight and the archive trusted as
                // the probe saw it. They come after what the hot volume needs.
                let mode = PlanMode {
                    archive_unknown: degraded,
                    held: false,
                    archive_only: true,
                };
                let own =
                    self.make_plan(current, &plan_segments, now, hot_total, mode, &carried)?;
                todo.extend(steps(&own, &subjects, Limits::default()));
                account = own.archive_account;
                archive_status = own.archive;
            }
            report.rolling_deletes_refused |= refuse_hot;
            // Quarantine before video. The archive's is part of the plan once it is listed, which a
            // plan that needs space there causes. Of the hot volume, evict as much as the plan would
            // give up of its video, then plan again. A plan is discarded then: nothing of it
            // (budget, state) is kept, and the replan sees the freed space through the re-probe.
            let needs_space = todo
                .iter()
                .any(|s| matches!(s.kind, Kind::DeleteArchived { .. }))
                || matches!(
                    archive_status,
                    ArchiveStatus::Full | ArchiveStatus::BelowFloor
                );
            if tick.archive_quarantine.is_none() && needs_space {
                let files = self.quarantine(Tier::Archive, report).files;
                let found = !files.is_empty();
                tick.archive_quarantine = Some(files.into_iter().map(Some).collect());
                if found {
                    continue;
                }
            }
            let given_up = given_up_bytes(&todo);
            if given_up > 0 && !tick.hot_quarantine_done {
                tick.hot_quarantine_done = true;
                if self.evict_hot_for_deletes(given_up, current, executed, report) {
                    continue;
                }
            }
            let moves = todo.iter().any(|s| matches!(s.kind, Kind::Move { .. }));
            let mut owed = None;
            if (moves || hold) && self.writes == Writes::FailedLast {
                self.writes = Writes::TryAgain;
                let mode = PlanMode {
                    held: true,
                    ..PlanMode::default()
                };
                let alone =
                    self.make_plan(current, &plan_segments, now, hot_total, mode, &carried)?;
                let refuse_hot = truncated.hot && alone.hot == HotState::RollingBuffer;
                let limits = Limits {
                    hold: false,
                    refuse_hot,
                };
                if let Some(first) = steps(&alone, &subjects, limits).into_iter().next() {
                    owed = Some(first.id);
                    delete_before_moves(&mut todo, first);
                }
            }
            // The plan that is executed: only now are its rolling budget and states kept.
            // Only the budget is withheld when the hot deletes were refused (it was computed from
            // an understated total); the states are always reported.
            if !refuse_hot {
                (self.rolling_budget, self.rolling_ceiling) =
                    capped_budget(planned.rolling_budget, planned.rolling_ceiling);
            }
            report.hot = Some(planned.hot);
            // From a truncated hot prefix the plan's hot total understates the video, so the
            // reserve's reachability is judged by the true totals from the index instead.
            let reserve_unreachable = if truncated.hot {
                current.hot.is_ok_and(|space| {
                    hot_floor(
                        space.capacity_bytes,
                        space.free_bytes,
                        self.hot_video_bytes(),
                        &self.cfg.policy,
                    )
                    .reserve_unreachable
                })
            } else {
                planned.reserve_floor_unreachable
            };
            report.hot_alert = needs_hot_alert(planned.hot, planned.archive, reserve_unreachable);
            report.archive_full = planned.archive == ArchiveStatus::Full;
            let failed = &tick.failed;
            let excluded = |id| carried.undeletable.contains(&id) || failed.contains(&(id, false));
            let tries = |id| self.stuck.archive.tries(&id);
            let candidates = Candidates::new(&todo, &plan_segments, &subjects, excluded, tries);
            let mut run = Run {
                account,
                candidates,
                hot_left: hot_total,
                hot_short: 0,
                owed,
                refused: false,
                planned_available,
                max_actions: self.cfg.max_actions_per_tick,
                reserve: self.reserve(current, hot_total),
                tick: &mut tick,
                current,
                executed,
                report,
            };
            let done = self.execute_steps(&todo, &plan_segments, &carried, &mut run);
            self.hot_after_last_tick = Some(run.hot_left);
            match done {
                Err(Ended::Replan) => {}
                Ok(()) | Err(Ended::OutOfActions) => return Ok(()),
                Err(Ended::HotProbeFailed) => {
                    report.hot_probe_failed = true;
                    return Ok(());
                }
            }
        }
    }

    /// Carry out `todo`, probing again after every action. The account of `run` is stepped with what
    /// really happened. A deletion on the archive only says why space is needed there: whether it
    /// still is, and which file goes, is judged by the account and the candidates of `run`. A move
    /// for which the room could not be made is left out.
    fn execute_steps(
        &mut self,
        todo: &[Step],
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        for (at, step) in todo.iter().enumerate() {
            match step.kind {
                Kind::Move { .. } => {
                    // The archive just came back: the pass of section 9 runs before any move.
                    if run.tick.failed.contains(&(step.id, true)) || self.returned_pending {
                        continue;
                    }
                    if run.tick.free_tries == 0 {
                        self.free_the_reserve(segments, carried, run)?;
                    }
                    if self.writes == Writes::FailedLast && *run.executed < run.max_actions {
                        // The new plan puts a deletion on the main disk before this try.
                        return Err(Ended::Replan);
                    }
                    if run.shortfall(step.bytes) > 0 {
                        // Something this move counted on did not happen: a new plan has other room
                        // for it, or gives it up.
                        if run.may_replan() {
                            return Err(Ended::Replan);
                        }
                        run.report.skipped = run.report.skipped.saturating_add(1);
                        continue;
                    }
                }
                Kind::DeleteHot => {
                    if run.tick.failed.contains(&(step.id, false)) {
                        continue;
                    }
                    if run.hot_short > 0
                        && self.stuck.hot.retrying()
                        && self.stuck.hot.tries(&step.id) == 0
                        && run.may_replan()
                    {
                        // The files that refused before came first: without them the floor may be
                        // out of reach, and good video would go for nothing.
                        return Err(Ended::Replan);
                    }
                }
                Kind::DeleteArchived { .. } | Kind::DeleteQuarantined(_) => {
                    if step.reason == Reason::OwnFloor {
                        self.free_the_reserve(segments, carried, run)?;
                    }
                    self.delete_on_archive(todo.get(at..).unwrap_or_default(), step.reason, run)?;
                    continue;
                }
            }
            match self.take_step(step, run)? {
                Effect::Undeletable if run.owed == Some(step.id) => {
                    self.delete_next(segments, carried, run)?;
                }
                Effect::Undeletable => run.hot_short = run.hot_short.saturating_add(step.bytes),
                effect @ (Effect::Unmovable | Effect::Unreadable) => {
                    if effect == Effect::Unmovable {
                        // It may be chance: at the earliest a later tick deletes it.
                        run.tick.failed.insert((step.id, false));
                    }
                    run.tick.unmovable.push(step.id);
                    run.refused = true;
                }
                Effect::None | Effect::Done | Effect::MovedIn => {}
            }
        }
        self.delete_spares(todo, segments, carried, run)?;
        self.free_the_reserve(segments, carried, run)?;
        if run.refused && run.may_replan() {
            return Err(Ended::Replan);
        }
        Ok(())
    }

    /// Delete the oldest files of the archive while `reason` holds. One that refuses is passed over.
    fn delete_on_archive(
        &mut self,
        rest: &[Step],
        reason: Reason,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        while run.still_due(reason)
            && let Some(oldest) = run.candidates.take_oldest()
        {
            self.announce(rest, &oldest, run);
            let effect = self.take_step(&Step { reason, ..oldest }, run)?;
            if effect == Effect::Undeletable && run.tick.probes_left > 0 {
                run.tick.probes_left = run.tick.probes_left.saturating_sub(1);
                if run.tick.probes_left == 0 {
                    // The other half of the actions is for the main disk, with a plan that expects
                    // nothing from the archive.
                    run.tick.refusal_replans = run.tick.refusal_replans.saturating_add(1);
                    return Err(Ended::Replan);
                }
            }
            if effect == Effect::Done && reason == Reason::WaitingMoves {
                break;
            }
        }
        Ok(())
    }

    /// The deletion owed before the next move while writes fail refused: delete the oldest
    /// row of the main disk that can go. When none can, the move is tried all the same.
    fn delete_next(
        &mut self,
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        // Still owed when the actions run out here.
        self.writes = Writes::FailedLast;
        let failed = &run.tick.failed;
        let excluded = |id| carried.undeletable.contains(&id) || failed.contains(&(id, false));
        for next in hot_spares(&[], segments, excluded) {
            if self.take_step(&next, run)? != Effect::Undeletable {
                // It may be in the plan too. It is gone, or the index refused: either way this
                // plan neither moves nor deletes it.
                run.tick.failed.extend([(next.id, true), (next.id, false)]);
                break;
            }
        }
        self.writes = Writes::TryAgain;
        Ok(())
    }

    /// Delete the next rows of the main disk in place of those that refused. If the archive could
    /// take them, a new plan is needed instead.
    fn delete_spares(
        &mut self,
        todo: &[Step],
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        if run.hot_short == 0 {
            return Ok(());
        }
        let failed = &run.tick.failed;
        let excluded = |id| carried.undeletable.contains(&id) || failed.contains(&(id, false));
        for spare in hot_spares(todo, segments, excluded) {
            if run.hot_short == 0 {
                break;
            }
            if !run.archive_cannot_take(spare.bytes) {
                run.refused = true;
                break;
            }
            if self.take_step(&spare, run)? == Effect::Done {
                run.hot_short = run.hot_short.saturating_sub(spare.bytes);
            }
        }
        Ok(())
    }

    /// What the moves could not do: while the hot volume is below its emergency reserve, delete
    /// its oldest segments whose moves failed twice because the file cannot be read. Never in
    /// place of a move that is still possible: a plan that can find one comes first, and a file
    /// that can be read by now moves. Deletes in one go, once a tick.
    fn free_the_reserve(
        &mut self,
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        // Before the pass of section 9 no move was tried.
        if !run.below_reserve() || self.returned_pending {
            return Ok(());
        }
        if run.refused && run.may_replan() {
            return Err(Ended::Replan);
        }
        if self.unreadable_deleted.is_some() {
            return Ok(());
        }
        let failed = &run.tick.failed;
        let excluded = |id| {
            !self.stuck.often_unread(id)
                || carried.undeletable.contains(&id)
                || failed.contains(&(id, false))
        };
        let mut oldest = hot_spares(&[], segments, excluded);
        oldest.truncate(MAX_FREE_TRIES);
        let mover = Mover {
            fs: &self.fs,
            index: &self.index,
        };
        let readable: Vec<SegmentId> = oldest
            .iter()
            .map(|s| s.id)
            .filter(|id| !mover.unreadable(*id))
            .collect();
        if !readable.is_empty() {
            for id in readable {
                self.stuck.read_again(id);
            }
            run.refused = true;
            return Ok(());
        }
        self.unreadable_deleted = Some(0);
        // Space may come back late: what was deleted counts, seen or not.
        let free = run.current.hot.map_or(0, |space| space.free_bytes);
        let mut gap = run.reserve.saturating_sub(free);
        for step in oldest {
            if gap == 0 || !run.below_reserve() {
                break;
            }
            // Counted first: the tick may end with this very action.
            let before = run.report.deleted;
            let done = self.take_step(&step, run);
            let gone = run.report.deleted.saturating_sub(before);
            self.unreadable_deleted = self.unreadable_deleted.map(|n| n.saturating_add(gone));
            if done? == Effect::Done {
                gap = gap.saturating_sub(step.bytes);
            }
        }
        Ok(())
    }

    /// The emergency reserve in force (ADR 0005 section 6), for `hot_video` bytes of hot video.
    fn reserve(&self, current: &ProbeResult, hot_video: u64) -> u64 {
        let policy = &self.cfg.policy;
        current.hot.map_or(0, |space| {
            let capacity = space.capacity_bytes;
            let floor = hot_floor(capacity, space.free_bytes, hot_video, policy).floor_bytes;
            effective_reserve_bytes(capacity, policy.emergency_reserve_bytes).min(floor)
        })
    }

    /// Tell the observer once a tick, before the first file of the archive's quarantine goes.
    fn announce(&self, rest: &[Step], first: &Step, run: &mut Run<'_>) {
        let left = run.max_actions.saturating_sub(*run.executed);
        if run.tick.announced || left == 0 || !matches!(first.kind, Kind::DeleteQuarantined(_)) {
            return;
        }
        run.tick.announced = true;
        let files = rest.iter().take(left);
        let files = files.filter(|s| matches!(s.kind, Kind::DeleteQuarantined(_)));
        self.observer
            .quarantine_eviction(Tier::Archive, files.count());
    }

    /// Carry out one step, if an action is left, and probe again.
    fn take_step(&mut self, step: &Step, run: &mut Run<'_>) -> Result<Effect, Ended> {
        if *run.executed >= run.max_actions {
            run.report.truncated = true;
            return Err(Ended::OutOfActions);
        }
        *run.executed = run.executed.saturating_add(1);
        let effect = self.execute_step(step, run.tick, run.current, run.report);
        if effect == Effect::Unreadable && run.tick.free_tries > 0 && run.below_reserve() {
            run.tick.free_tries = run.tick.free_tries.saturating_sub(1);
            *run.executed = run.executed.saturating_sub(1);
        }
        let worked = matches!(effect, Effect::Done | Effect::MovedIn);
        let on_archive = matches!(
            step.kind,
            Kind::DeleteArchived { .. } | Kind::DeleteQuarantined(_)
        );
        if on_archive && effect == Effect::None {
            run.tick.archive_closed = true;
        }
        match step.kind {
            // Its id is only good for this plan; the file itself is not tried again.
            Kind::DeleteQuarantined(_) => {}
            kind if !worked => {
                let is_move = matches!(kind, Kind::Move { .. });
                run.tick.failed.insert((step.id, is_move));
            }
            Kind::Move { .. } | Kind::DeleteHot => {
                run.hot_left = run.hot_left.saturating_sub(step.bytes);
            }
            Kind::DeleteArchived { .. } => {}
        }
        if let Some(account) = &mut run.account {
            if effect == Effect::MovedIn {
                account.moved_in(step.bytes);
                run.candidates.arrived(step.id, step.bytes);
            } else if on_archive && worked {
                match step.reason {
                    Reason::OwnFloor => account.deleted(step.bytes),
                    Reason::Move(..) | Reason::WaitingMoves => account.deleted_for_move(step.bytes),
                }
            }
            self.room_made = account.room_made();
        }
        // Re-probe after every action.
        *run.current = self.probe_now(false);
        if run.current.hot.is_err() {
            return Err(Ended::HotProbeFailed);
        }
        if run.current.archive.is_available() != run.planned_available
            && run.tick.replans < MAX_REPLANS
        {
            run.tick.replans = run.tick.replans.saturating_add(1);
            run.report.replans = run.tick.replans;
            return Err(Ended::Replan);
        }
        Ok(effect)
    }

    /// One action. A file that refuses is remembered.
    fn execute_step(
        &mut self,
        step: &Step,
        tick: &mut TickState,
        current: &ProbeResult,
        report: &mut TickReport,
    ) -> Effect {
        let available = current.archive.is_available();
        match step.kind {
            Kind::DeleteQuarantined(at) => {
                let files = tick.archive_quarantine.as_mut();
                let Some((file, _)) = files.and_then(|f| f.get_mut(at)).and_then(Option::take)
                else {
                    return Effect::None;
                };
                if !available {
                    report.skipped = report.skipped.saturating_add(1);
                    Effect::None
                } else if self.evict_one(Tier::Archive, &file, report) {
                    Effect::Done
                } else {
                    Effect::Undeletable
                }
            }
            Kind::Move { given_up } => {
                let outcome = self.execute(step.id, true, available);
                self.account(outcome, report);
                match outcome {
                    Outcome::Moved | Outcome::MovedHotLeft => Effect::MovedIn,
                    Outcome::Unreadable if given_up => {
                        // The archive could not keep it anyway: the main disk gets its space in
                        // this very action.
                        self.delete_row(step, available, report)
                    }
                    // The cause may be the archive or the index. When the move of a given-up
                    // segment fails so in two ticks, the next plan deletes it.
                    Outcome::Unverified | Outcome::IndexError
                        if given_up || outcome == Outcome::Unverified =>
                    {
                        self.stuck.not_moved(step.id, false);
                        Effect::Unmovable
                    }
                    Outcome::Unreadable => {
                        self.stuck.not_moved(step.id, true);
                        Effect::Unreadable
                    }
                    _ if outcome.succeeded() => Effect::Done,
                    _ => Effect::None,
                }
            }
            Kind::DeleteHot | Kind::DeleteArchived { .. } => {
                self.delete_row(step, available, report)
            }
        }
    }

    /// Delete the segment of `step` from its tier.
    fn delete_row(&mut self, step: &Step, available: bool, report: &mut TickReport) -> Effect {
        let on_archive = matches!(step.kind, Kind::DeleteArchived { .. });
        let outcome = if on_archive {
            self.execute(step.id, false, available)
        } else {
            // A copy on the archive goes too, but an archive that refuses never keeps the main disk
            // from getting free: then only the main disk's file goes, as if it were unavailable.
            let both = available && !self.stuck.archive.refusing();
            match self.execute(step.id, false, both) {
                Outcome::DeleteFailed if both => self.execute(step.id, false, false),
                outcome => outcome,
            }
        };
        self.account(outcome, report);
        let worked = outcome.succeeded();
        if matches!(
            outcome,
            Outcome::IndexError | Outcome::Skipped(Skip::ArchiveUnavailable | Skip::NoRow)
        ) {
            // This says nothing about the file.
            return Effect::None;
        }
        let stuck = if on_archive {
            &mut self.stuck.archive
        } else {
            &mut self.stuck.hot
        };
        stuck.record(&step.id, worked);
        if worked {
            Effect::Done
        } else {
            Effect::Undeletable
        }
    }

    fn execute(&self, id: SegmentId, is_move: bool, archive_available: bool) -> Outcome {
        let mover = Mover {
            fs: &self.fs,
            index: &self.index,
        };
        if is_move {
            mover.move_segment(id, archive_available)
        } else {
            mover.delete_segment(id, archive_available)
        }
    }

    fn account(&mut self, outcome: Outcome, report: &mut TickReport) {
        let bump = |c: &mut u32| *c = c.saturating_add(1);
        match outcome {
            Outcome::Moved => {
                bump(&mut report.moved);
                self.failures = 0;
                self.writes = Writes::Work;
            }
            Outcome::MovedHotLeft => {
                bump(&mut report.moved);
                bump(&mut report.hot_unlink_left);
                self.failures = 0;
                self.writes = Writes::Work;
            }
            Outcome::RolledForward => bump(&mut report.rolled_forward),
            Outcome::RowDropped(_) => bump(&mut report.rows_dropped),
            Outcome::SourceQuarantined => bump(&mut report.source_quarantined),
            Outcome::Unverified | Outcome::Unreadable => bump(&mut report.unverified),
            Outcome::ArchiveFailure(_) => {
                bump(&mut report.archive_failures);
                self.failures = self.failures.saturating_add(1);
                if self.writes == Writes::TryAgain {
                    self.writes = Writes::FailedLast;
                }
            }
            Outcome::IndexError => bump(&mut report.index_errors),
            Outcome::Deleted => bump(&mut report.deleted),
            Outcome::DeletedTwinLeft => {
                bump(&mut report.deleted);
                bump(&mut report.twins_left);
            }
            Outcome::DeleteFailed => bump(&mut report.delete_failed),
            Outcome::Skipped(_) => bump(&mut report.skipped),
        }
    }

    /// `segments` plus one stand-in archive segment that carries the bytes of the archive rows the
    /// cap cut off (the true archive total from the index, minus the loaded bytes), so the plan's
    /// archive `room` is computed from the true total. The stand-in is newer than every loaded
    /// row, so the planner takes it last, and it is never executed (its id is in no row). Hot
    /// deletes are decided from the hot rows only, so a truncated archive no longer deletes hot
    /// video the archive could take, and the archive's floor is restored from the visible oldest
    /// rows tick after tick.
    ///
    /// Chosen over refusing hot deletes while truncated: that would leave the archive below its
    /// floor for good (no eviction would ever be planned from a wrong `room`).
    fn with_unseen_archive(
        &self,
        segments: &[StoredSegment],
    ) -> Result<(Vec<StoredSegment>, Option<SegmentId>), TickError> {
        let totals = self.index.totals().map_err(|_| TickError::Index)?;
        let mut visible = 0_u64;
        let mut newest = None;
        let mut max_id = 0_u64;
        for s in segments {
            max_id = max_id.max(s.id.as_u64());
            if s.tier == Tier::Archive {
                visible = visible.saturating_add(s.bytes);
                newest = newest.max(Some(s.ended_at));
            }
        }
        let mut all = segments.to_vec();
        let mut standin = None;
        let unseen = totals.archive.bytes.saturating_sub(visible);
        if let (true, Some(ended_at), Some(id)) = (unseen > 0, newest, max_id.checked_add(1)) {
            standin = Some(SegmentId::new(id));
            all.push(StoredSegment {
                id: SegmentId::new(id),
                tier: Tier::Archive,
                bytes: unseen,
                ended_at,
            });
        }
        Ok((all, standin))
    }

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
    fn enforce_row_cap(&mut self, current: &mut ProbeResult, report: &mut TickReport) {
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

    /// Page through both tiers (`oldest` is bounded per call, SEC-2). A tier above the cap
    /// yields its oldest `cap` segments and `true`: the planner consumes oldest first anyway.
    fn load_segments(&self) -> Result<(Vec<StoredSegment>, Truncated), TickError> {
        self.load_segments_with(MAX_OLDEST, self.max_segments)
    }

    fn load_segments_with(
        &self,
        page: usize,
        cap: usize,
    ) -> Result<(Vec<StoredSegment>, Truncated), TickError> {
        let mut all = Vec::new();
        let mut truncated = Truncated::default();
        for tier in [Tier::Hot, Tier::Archive] {
            let start = all.len();
            let mut after = None;
            loop {
                let rows = self
                    .index
                    .oldest(tier, after, page)
                    .map_err(|_| TickError::Index)?;
                let full = rows.len() == page;
                after = rows.last().map(|s| (s.ended_at, s.id));
                all.extend(rows);
                if all.len().saturating_sub(start) > cap {
                    all.truncate(start.saturating_add(cap));
                    match tier {
                        Tier::Hot => truncated.hot = true,
                        _ => truncated.archive = true,
                    }
                    break;
                }
                if !full {
                    break;
                }
            }
        }
        Ok((all, truncated))
    }

    /// The quarantine of `tier` without what cannot be deleted.
    fn quarantine(&mut self, tier: Tier, report: &mut TickReport) -> SizedQuarantine {
        let sized = evict::scan_sized(&self.fs, tier);
        report.quarantine_incomplete |= sized.incomplete;
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        let excluded = stuck.excluded(sized.files.iter().map(|(c, _)| c), !sized.incomplete);
        let mut sized = sized.without(&excluded);
        // Only a retry finds any that failed before.
        sized.files.sort_by_key(|(c, _)| stuck.tries(c));
        sized
    }

    /// Before the plan: delete quarantined files of the hot volume when it is below its floor,
    /// oldest first, when reaching the floor is possible at all (section 6 eviction order; the plan
    /// may then need to move or delete less video, or none). They never move, so they do not wait
    /// for the archive. Counts toward the per-tick bound, failed attempts included.
    fn evict_hot_quarantine(
        &mut self,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) {
        let Ok(totals) = self.index.totals() else {
            // Without the true totals the reachability cannot be judged: skip, and count the
            // index error.
            report.index_errors = report.index_errors.saturating_add(1);
            return;
        };
        let (Ok(space), policy, video) = (current.hot, self.cfg.policy, totals.hot.bytes) else {
            return;
        };
        if !evict::below_floor(Tier::Hot, &space, &policy, video) {
            return;
        }
        let sized = self.quarantine(Tier::Hot, report);
        if let Some(sel) = evict::select(&sized, &space, &policy, video) {
            self.evict_files(&sel.files, Some(sel.goal), current, executed, report);
        }
    }

    /// After a plan that gives up `need` bytes of hot video: delete the hot quarantine
    /// first, oldest first, up to `need` bytes (all of it when that is less). No reachability
    /// gate: the plan gives up video anyway, so the evidence goes first. Returns whether anything
    /// was deleted (the caller plans again).
    fn evict_hot_for_deletes(
        &mut self,
        need: u64,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> bool {
        let files = evict::prefix(&self.quarantine(Tier::Hot, report).files, need);
        self.evict_files(&files, None, current, executed, report) > 0
    }

    /// Delete `files` of the hot quarantine oldest first, stopping early at `goal` free bytes. The
    /// observer is told before the first deletion, with the number that can actually be attempted within the
    /// per-tick bound.
    fn evict_files(
        &mut self,
        files: &[Candidate],
        goal: Option<u64>,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> usize {
        if files.is_empty() {
            return 0;
        }
        let room = self.cfg.max_actions_per_tick.saturating_sub(*executed);
        if room == 0 {
            report.truncated = true;
            return 0;
        }
        self.observer
            .quarantine_eviction(Tier::Hot, files.len().min(room));
        let mut evicted = 0_usize;
        for c in files {
            if *executed >= self.cfg.max_actions_per_tick {
                report.truncated = true;
                break;
            }
            *executed = executed.saturating_add(1);
            if !self.evict_one(Tier::Hot, c, report) {
                continue;
            }
            evicted = evicted.saturating_add(1);
            *current = self.probe_now(false);
            if let Some(goal) = goal {
                match current.hot {
                    Ok(s) if s.free_bytes < goal => {}
                    _ => break,
                }
            }
        }
        evicted
    }

    fn evict_one(&mut self, tier: Tier, c: &Candidate, report: &mut TickReport) -> bool {
        let dir = c.dir();
        let worked = self.fs.unlink(tier, &dir, &c.name).is_ok();
        if worked {
            // Best effort: a file that comes back after a power cut is evicted again.
            let _ = self.fs.sync_dir(tier, &dir);
            report.quarantine_evicted = report.quarantine_evicted.saturating_add(1);
        }
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        stuck.record(c, worked);
        worked
    }
}

/// The row cap's paging cursor per tier: the key of the last row attempted.
#[derive(Debug, Clone, Copy, Default)]
struct CapCursors {
    archive: Option<(Timestamp, SegmentId)>,
    hot: Option<(Timestamp, SegmentId)>,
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

/// Whether the plan's hot state calls for an operator alert: `RollingBuffer`, and `Unsatisfiable`
/// while the archive is not `Available` (the buffer is rolling but this tick deleted nothing),
/// and `Unsatisfiable` whenever the floor raised by the emergency reserve is unreachable,
/// whatever the archive state.
const fn needs_hot_alert(
    hot: HotState,
    archive: ArchiveStatus,
    reserve_floor_unreachable: bool,
) -> bool {
    match hot {
        HotState::RollingBuffer => true,
        HotState::Unsatisfiable => {
            reserve_floor_unreachable || !matches!(archive, ArchiveStatus::Available)
        }
        _ => false,
    }
}

/// The budget and ceiling to feed back: both or neither, and the budget never above the ceiling,
/// whatever the planner returned. The ceiling is the seed captured when the buffer was entered
/// (the hot video held before that tick's ingest); the budget may ratchet below it and recover
/// up to it.
fn capped_budget(budget: Option<u64>, ceiling: Option<u64>) -> (Option<u64>, Option<u64>) {
    match (budget, ceiling) {
        (Some(b), Some(c)) => (Some(b.min(c)), Some(c)),
        _ => (None, None),
    }
}

#[cfg(test)]
mod reserve_tests {
    use super::*;

    #[test]
    fn hot_alert_covers_the_rolling_buffer_and_an_unsatisfiable_floor_without_an_archive() {
        use ArchiveStatus as A;
        for hot in [
            HotState::Ok,
            HotState::Unsatisfiable,
            HotState::RollingBuffer,
        ] {
            for archive in [
                A::Available,
                A::Unavailable,
                A::Unusable,
                A::Full,
                A::BelowFloor,
            ] {
                for raised in [false, true] {
                    let want = match hot {
                        HotState::RollingBuffer => true,
                        HotState::Unsatisfiable => raised || archive != A::Available,
                        _ => false,
                    };
                    assert_eq!(
                        needs_hot_alert(hot, archive, raised),
                        want,
                        "{hot:?} {archive:?} {raised}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_fed_back_budget_is_capped_at_the_ceiling_and_travels_with_it() {
        assert_eq!(capped_budget(Some(5), Some(9)), (Some(5), Some(9)));
        assert_eq!(capped_budget(Some(20), Some(9)), (Some(9), Some(9)));
        assert_eq!(capped_budget(Some(0), Some(0)), (Some(0), Some(0)));
        assert_eq!(capped_budget(None, None), (None, None));
        assert_eq!(capped_budget(Some(5), None), (None, None));
        assert_eq!(capped_budget(None, Some(5)), (None, None));
    }
}
