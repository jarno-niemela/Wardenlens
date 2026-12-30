//! What the plans of one tick, and the steps of one plan, share.

use std::collections::HashSet;

use wardenlens_core::storage::{ArchiveAccount, SegmentId};

use super::report::TickReport;
use crate::candidates::Candidates;
use crate::evict::Candidate;
use crate::probe::ProbeResult;
use crate::steps::Reason;

/// New plans per tick because something refused (each one loads all rows again).
const MAX_REFUSAL_REPLANS: u32 = 2;

/// While the main disk is below its emergency reserve: moves per tick that cost no action because
/// the file cannot be read. With few actions per tick they would else take them all.
pub(super) const MAX_FREE_TRIES: usize = 64;

/// How one plan treats the archive.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PlanMode {
    /// The archive counts as unavailable (its true total is unknown).
    pub(super) archive_unknown: bool,
    /// The "archive returned" hold has outlived an unfinished pass: plan the hot side as if the
    /// archive were unavailable, the emergency reserve acting as a floor.
    pub(super) held: bool,
    /// Plan with the hot video out of sight (only the archive's own floor).
    pub(super) archive_only: bool,
}

/// The archive's quarantine as one tick sees it; a file that was tried is `None`.
pub(super) type ArchiveQuarantine = Vec<Option<(Candidate, u64)>>;

/// What the plans of one tick share.
#[derive(Default)]
pub(super) struct TickState {
    /// Actions `(segment, is a move)` that did not succeed. They are never retried within the tick.
    /// A failed move does not forbid the delete that the floor then demands (a different action).
    pub(super) failed: HashSet<(SegmentId, bool)>,
    pub(super) replans: u32,
    /// The hot quarantine is evicted for a plan's deletes once per tick.
    pub(super) hot_quarantine_done: bool,
    /// Listed once per tick, when a plan first needs space on the archive.
    pub(super) archive_quarantine: Option<ArchiveQuarantine>,
    /// The observer has been told about the archive's quarantine.
    pub(super) announced: bool,
    pub(super) refusal_replans: u32,
    /// Segments that could not be moved in this tick for a reason of their own.
    pub(super) unmovable: Vec<SegmentId>,
    /// While the archive is frozen: deletions there that may still fail in this tick.
    pub(super) probes_left: usize,
    /// A deletion on the archive was skipped (it went away, or the index failed): nothing newer
    /// goes there in this tick.
    pub(super) archive_closed: bool,
    /// Moves of files that cannot be read which still cost no action ([`MAX_FREE_TRIES`]).
    pub(super) free_tries: usize,
}

/// One plan while it is carried out.
pub(super) struct Run<'a> {
    pub(super) account: Option<ArchiveAccount>,
    /// What can be deleted on the archive.
    pub(super) candidates: Candidates,
    /// Bytes of hot video left.
    pub(super) hot_left: u64,
    /// Bytes that should have left the main disk by a deletion, but refused.
    pub(super) hot_short: u64,
    /// The deletion on the main disk that comes before the next try while writes fail.
    pub(super) owed: Option<SegmentId>,
    /// Something refused, and only a new plan finds what goes instead.
    pub(super) refused: bool,
    pub(super) planned_available: bool,
    pub(super) max_actions: usize,
    /// The hot volume's emergency reserve; its percentage floor when all its video would not
    /// reach the reserve.
    pub(super) reserve: u64,
    pub(super) tick: &'a mut TickState,
    pub(super) current: &'a mut ProbeResult,
    /// Actions of this tick.
    pub(super) executed: &'a mut usize,
    pub(super) report: &'a mut TickReport,
}

impl Run<'_> {
    pub(super) fn shortfall(&self, bytes: u64) -> u64 {
        self.account.map_or(0, |a| a.shortfall(bytes))
    }

    /// Whether a deletion on the archive is due for `reason`, after what the steps before it did.
    pub(super) fn still_due(&self, reason: Reason) -> bool {
        !self.tick.archive_closed
            && match reason {
                Reason::Move(id, bytes) => {
                    // Without enough to delete there will be no room: then nothing goes for it.
                    let room = self.shortfall(bytes);
                    let failed = self.tick.failed.contains(&(id, true));
                    !failed && room > 0 && room <= self.candidates.bytes()
                }
                Reason::WaitingMoves => true,
                Reason::OwnFloor => {
                    let left = self.candidates.bytes();
                    self.account.is_some_and(|a| a.own_excess_due(left))
                }
            }
    }

    /// Whether what nothing speaks against is not enough for `reason`. Then a file that may refuse
    /// goes first: when it does refuse, nothing else was deleted in vain.
    pub(super) fn relies_on_doubtful(&self, reason: Reason) -> bool {
        let sure = self.candidates.sure_bytes();
        match reason {
            Reason::Move(_, bytes) => self.shortfall(bytes) > sure,
            Reason::WaitingMoves => false,
            Reason::OwnFloor => self.account.is_some_and(|a| !a.own_excess_due(sure)),
        }
    }

    /// Whether the archive cannot take a segment of `bytes`, whatever is deleted there.
    pub(super) fn archive_cannot_take(&self, bytes: u64) -> bool {
        self.account
            .is_none_or(|a| a.shortfall(bytes) > 0 && self.candidates.is_empty())
    }

    /// Whether the hot volume is below its emergency reserve now.
    pub(super) fn below_reserve(&self) -> bool {
        self.current
            .hot
            .is_ok_and(|space| space.free_bytes < self.reserve)
    }

    /// Whether to plan again because something refused: a few times per tick.
    pub(super) fn may_replan(&mut self) -> bool {
        let may = self.tick.refusal_replans < MAX_REFUSAL_REPLANS;
        self.tick.refusal_replans = self.tick.refusal_replans.saturating_add(u32::from(may));
        may
    }
}

/// How the steps of a plan ended early.
pub(super) enum Ended {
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
pub(super) enum Effect {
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
