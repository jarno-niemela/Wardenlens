//! What a user says about the mask: areas that are not watched, added, removed or locked
//! (ADR 0017 section 4, "Effective mask").
//!
//! | mark | effect |
//! |---|---|
//! | locked | never ignored, whatever is learned or added there |
//! | removed | what was learned is forgotten at once, and nothing is learned for 42 blocks (14 days), the one of the removal included. Then the mark is gone |
//! | added | ignored at once like a learned area, so only its usual motion |
//! | not watched | nothing that moves there counts, whoever or whatever it is: the judge and the learning do not see it |
//!
//! A cell has at most one mark, which holds by day and in infrared. The marks are kept
//! by the [`MotionMask`](super::MotionMask) they belong to, and its
//! [`area`](super::MotionMask::area) is always the effective one, so nobody can use what
//! is learned and forget a lock.
//!
//! * **From the API:** [`AreasEdit::new`], the only way to change marks, then
//!   [`MotionMask::edit_areas`](super::MotionMask::edit_areas).
//! * **Storage:** [`UserAreas::to_bytes`], [`UserAreas::from_bytes`] and
//!   [`MotionMask::restore_areas`](super::MotionMask::restore_areas).

mod bytes;
mod edit;
mod sizes;

#[cfg(test)]
mod bytes_tests;
#[cfg(test)]
mod edit_tests;

pub use bytes::{AREAS_BYTES, AREAS_BYTES_NOT_WATCHED, AreasBytesError};
pub use edit::{AreaMark, AreasEdit, AreasEditError};
pub(super) use sizes::{AddedSizes, Measured};

use super::constants::{COLUMNS, ROWS};
use super::grid::{Cell, CellSet, PerCell};
use super::picture::Mode;

/// Blocks in which nothing is learned in a removed cell, counted like those of the
/// hours with motion: the block of the removal is the first. ADR 0017 section 4,
/// "removed".
const REMOVED_BLOCKS: u32 = 42;

/// Whether events of the camera may be filtered at all (ADR 0017 section 8, `filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FilterSwitch {
    /// Usual motion is filtered.
    #[default]
    On,
    /// No event is filtered. Learning goes on.
    Off,
}

/// The areas of one camera, and what belongs to them. The default is a camera for which
/// nobody ever changed anything.
///
/// The [`filter`](Self::filter) switch is only kept here: **the mask does not look at it**,
/// the judge
/// does ([`MotionJudge::observe`](super::MotionJudge::observe)).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UserAreas {
    filter: FilterSwitch,
    /// Counts the edits of users.
    revision: u64,
    added: CellSet,
    locked: CellSet,
    removed: CellSet,
    not_watched: CellSet,
    /// The block in which a cell was removed; 0 for one that never was.
    removed_in: Box<PerCell<u32>>,
    /// The removals whose time ended since the last edit, with their blocks in
    /// `removed_in`. A page can still show them as removed.
    ended: CellSet,
    /// The learned cells no admin has seen yet.
    new_by_day: CellSet,
    new_in_infrared: CellSet,
}

impl UserAreas {
    /// The cells with this mark.
    #[must_use]
    pub const fn cells(&self, mark: AreaMark) -> &CellSet {
        match mark {
            AreaMark::Added => &self.added,
            AreaMark::Removed => &self.removed,
            AreaMark::Locked => &self.locked,
            AreaMark::NotWatched => &self.not_watched,
        }
    }

    /// Whether the user wants events to be filtered.
    #[must_use]
    pub const fn filter(&self) -> FilterSwitch {
        self.filter
    }

    /// The revision a user sees: how many edits there were. Only an edit changes it, not
    /// what the service notes here by itself, so an open page stays valid.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// `E = grow((learned - not watched) + added) - removed - locked - not watched`. What was
    /// learned in a cell before it was not watched says nothing about its neighbours.
    pub(super) fn effective(&self, learned: &CellSet) -> CellSet {
        let learned = learned.difference(&self.not_watched);
        let ignored = learned.union(&self.added).grown();
        let ignored = ignored.difference(&self.removed).difference(&self.locked);
        ignored.difference(&self.not_watched)
    }

    /// Replaces all marks and the switch in block `block`. A cell that stays removed
    /// keeps its date, or each edit elsewhere would prolong it. For the same reason a
    /// removal that has ended while the page of the user was open does not begin again.
    pub(super) fn edit(&mut self, edit: &AreasEdit, block: u32) {
        let (before, ended, dates) = (self.removed, self.ended, self.removed_in.clone());
        let is_left_over = |cell: &Cell| {
            let end = at(&dates, *cell).saturating_add(REMOVED_BLOCKS);
            ended.contains(*cell) && edit.read_in.is_some_and(|read| read < end)
        };
        let removed = edit.removed.iter().filter(|cell| !is_left_over(cell));
        self.set_removed(removed.map(|cell| {
            let date = before.contains(cell).then(|| at(&dates, cell));
            (cell, date.unwrap_or(block))
        }));
        self.added = edit.added;
        self.locked = edit.locked;
        self.not_watched = edit.not_watched;
        self.filter = edit.filter;
        self.revision = self.revision.saturating_add(1);
    }

    /// Takes marks that are over away in block `block`. A date that is still to come is
    /// from before the learned mask was lost and its blocks began anew. It counts as
    /// `block`, or the mark would stay for as long as the old mask had lived.
    pub(super) fn pass_to(&mut self, block: u32) {
        let (before, ended, dates) = (self.removed, self.ended, self.removed_in.clone());
        let removed = before.iter();
        let removed = removed.map(|cell| (cell, at(&dates, cell).min(block)));
        let is_over = |date: u32| block.saturating_sub(date) >= REMOVED_BLOCKS;
        let (over, removed): (Vec<_>, Vec<_>) = removed.partition(|(_, date)| is_over(*date));
        self.set_removed(removed.into_iter());
        // The areas are stored before the learned value, so after a crash in between it is the block
        // before the end again. Any earlier one means that the blocks began anew.
        let is_kept = |date: u32| {
            is_over(date) || block.saturating_add(1) == date.saturating_add(REMOVED_BLOCKS)
        };
        let ended = ended.iter().map(|cell| (cell, at(&dates, cell)));
        self.set_ended(ended.filter(|(_, date)| is_kept(*date)).chain(over));
    }

    /// Notes cells that were just learned.
    pub(super) fn add_new(&mut self, mode: Mode, cells: &CellSet) {
        self.new_mut(mode).add(cells);
    }

    /// Takes over the new cells of `before`.
    pub(super) fn keep_new_of(&mut self, before: &Self) {
        self.new_by_day.add(&before.new_by_day);
        self.new_in_infrared.add(&before.new_in_infrared);
    }

    /// Forgets those new cells that are not learned any more.
    pub(super) fn keep_new(&mut self, mode: Mode, learned: &CellSet) {
        let new = self.new_mut(mode);
        *new = new.intersection(learned);
    }

    /// An admin has seen these cells.
    pub(super) fn see(&mut self, mode: Mode, cells: &CellSet) {
        let new = self.new_mut(mode);
        *new = new.difference(cells);
    }

    /// The new cells that make a part of the picture ignored: they or a neighbour are
    /// in the effective mask.
    pub(super) fn new_cells(&self, mode: Mode) -> CellSet {
        let new = match mode {
            Mode::Day => &self.new_by_day,
            Mode::Infrared => &self.new_in_infrared,
        };
        let open = CellSet::FULL.difference(&self.not_watched);
        let new = new.intersection(&open);
        let open = open.difference(&self.removed).difference(&self.locked);
        new.intersection(&open.grown())
    }

    const fn new_mut(&mut self, mode: Mode) -> &mut CellSet {
        match mode {
            Mode::Day => &mut self.new_by_day,
            Mode::Infrared => &mut self.new_in_infrared,
        }
    }

    fn set_removed(&mut self, dated: impl Iterator<Item = (Cell, u32)>) {
        (self.removed, self.ended) = (CellSet::EMPTY, CellSet::EMPTY);
        *self.removed_in = [[0; COLUMNS]; ROWS];
        for (cell, block) in dated {
            self.removed.add(&CellSet::from_iter([cell]));
            put(&mut self.removed_in, cell, block);
        }
    }

    /// Call it after [`set_removed`](Self::set_removed), which forgets them.
    fn set_ended(&mut self, dated: impl Iterator<Item = (Cell, u32)>) {
        for (cell, block) in dated {
            self.ended.add(&CellSet::from_iter([cell]));
            put(&mut self.removed_in, cell, block);
        }
    }
}

fn at<T: Copy + Default>(values: &PerCell<T>, cell: Cell) -> T {
    let row = values.get(usize::from(cell.row()));
    let value = row.and_then(|row| row.get(usize::from(cell.column())));
    value.copied().unwrap_or_default()
}

fn put<T>(values: &mut PerCell<T>, cell: Cell, value: T) {
    let row = values.get_mut(usize::from(cell.row()));
    if let Some(place) = row.and_then(|row| row.get_mut(usize::from(cell.column()))) {
        *place = value;
    }
}
