//! The archive's side of a plan: how much room a move needs, and which video makes it
//! (ADR 0005 section 6, "Order in one tick").

use std::collections::{HashMap, HashSet, VecDeque};

use super::types::{SegmentId, StoredSegment};

/// What earlier ticks left behind that changes the next plan. The adapter keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Carried {
    /// Bytes already deleted from the archive for a move that has not succeeded yet
    /// ([`ArchiveAccount::room_made`]).
    pub room_made: u64,
    /// Segments whose deletion failed: they are not chosen for deletion, and what they hold does
    /// not count as space that can be won back. They can still be moved.
    pub undeletable: HashSet<SegmentId>,
    /// Segments of the hot volume whose deletion failed, with a number that tells when it was last
    /// tried. When it is tried again (it is not in `undeletable`), it comes before the others, the
    /// lowest number (the longest ago) first.
    pub retried: HashMap<SegmentId, u32>,
    /// Segments of the hot volume that could not be moved for a reason of their own (the file
    /// cannot be read). The others move instead; when the archive cannot keep what has to leave,
    /// these are deleted from the hot volume, in their turn.
    pub unmovable: HashSet<SegmentId>,
}

/// The archive's space while a plan is made or carried out. The planner and the adapter both
/// step it, so they agree on what a move still needs: when a move fails, the room made for it
/// serves the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveAccount {
    /// Free space before the plan.
    start: u64,
    free: u64,
    floor: u64,
    /// Free space at which the archive's own deletions stop, when they can reach it.
    goal: Option<u64>,
    room_made: u64,
    /// Bytes moved in so far.
    moved: u64,
}

impl ArchiveAccount {
    pub(super) const fn new(free: u64, floor: u64, goal: Option<u64>, room_made: u64) -> Self {
        Self {
            start: free,
            free,
            floor,
            goal,
            room_made,
            moved: 0,
        }
    }

    /// Bytes still to delete before a segment of `bytes` may move in: until the archive keeps its
    /// floor with the segment in it, or, while it is below its floor, until it is no fuller than
    /// before. Room made earlier counts, unless other files have taken the space since.
    #[must_use]
    pub fn shortfall(&self, bytes: u64) -> u64 {
        let to_floor = self.floor.saturating_add(bytes).saturating_sub(self.free);
        to_floor
            .min(bytes.saturating_sub(self.room_made))
            .max(bytes.saturating_sub(self.free))
    }

    /// Whether the archive's own deletions go on: it was below its floor, or the moves that
    /// succeeded would have put it there, and the goal (the floor plus the headroom when that can
    /// be reached) is not met. `left` is what can still be deleted: files that refused may have put
    /// the goal out of reach, then it is the floor, and nothing goes for a floor out of reach.
    #[must_use]
    pub fn own_excess_due(&self, left: u64) -> bool {
        let reach = self.free.saturating_add(left);
        let goal = self.goal.map(|g| if g <= reach { g } else { self.floor });
        falls_below(self.start, self.moved, self.floor)
            && goal.is_some_and(|g| g <= reach && self.free < g)
    }

    /// `bytes` were deleted for a move.
    pub const fn deleted_for_move(&mut self, bytes: u64) {
        self.deleted(bytes);
        self.room_made = self.room_made.saturating_add(bytes);
    }

    /// `bytes` were deleted for the archive's own floor.
    pub const fn deleted(&mut self, bytes: u64) {
        self.free = self.free.saturating_add(bytes);
    }

    /// A segment of `bytes` moved in; it used the room made for it.
    pub const fn moved_in(&mut self, bytes: u64) {
        self.free = self.free.saturating_sub(bytes);
        self.moved = self.moved.saturating_add(bytes);
        self.room_made = 0;
    }

    /// Bytes deleted for a move that has not succeeded yet, to carry to the next tick.
    #[must_use]
    pub const fn room_made(&self) -> u64 {
        self.room_made
    }
}

/// Whether `free` is below `floor`, or would be with `moved` bytes more on the volume.
pub(super) fn falls_below(free: u64, moved: u64, floor: u64) -> bool {
    free.checked_sub(moved).is_none_or(|left| left < floor)
}

/// The archive's video that may be deleted, oldest first. It takes in what the plan moves when
/// the archive cannot keep all of it.
pub(super) struct Evictable<'a> {
    archived: VecDeque<&'a StoredSegment>,
    moved: VecDeque<&'a StoredSegment>,
}

impl<'a> Evictable<'a> {
    /// `archived` is sorted oldest first.
    pub(super) const fn new(archived: VecDeque<&'a StoredSegment>) -> Self {
        Self {
            archived,
            moved: VecDeque::new(),
        }
    }

    /// `seg` is now in the archive. Segments arrive oldest first.
    pub(super) fn arrived(&mut self, seg: &'a StoredSegment) {
        self.moved.push_back(seg);
    }

    /// Takes the oldest segment.
    pub(super) fn pop_oldest(&mut self) -> Option<&'a StoredSegment> {
        let age = |s: &&StoredSegment| (s.ended_at, s.id);
        match (self.archived.front(), self.moved.front()) {
            (Some(a), Some(m)) if age(m) < age(a) => self.moved.pop_front(),
            (Some(_), _) => self.archived.pop_front(),
            (None, _) => self.moved.pop_front(),
        }
    }
}
