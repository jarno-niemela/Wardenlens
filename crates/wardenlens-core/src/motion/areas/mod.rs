//! What a user says about the mask: areas that are added, removed or locked (ADR 0017
//! section 4, "Effective mask").
//!
//! | mark | effect |
//! |---|---|
//! | locked | never ignored, whatever is learned or added there |
//! | removed | what was learned is forgotten at once, and nothing is learned for 42 blocks (14 days), the one of the removal included. Then the mark is gone |
//! | added | ignored at once like a learned area, so only its usual motion |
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

#[cfg(test)]
mod bytes_tests;
#[cfg(test)]
mod edit_tests;

pub use bytes::{AREAS_BYTES, AreasBytesError};
pub use edit::{AreaMark, AreasEdit, AreasEditError};

use super::constants::{COLUMNS, ROWS};
use super::grid::{Cell, CellSet, PerCell};
use super::picture::Mode;

/// Blocks in which nothing is learned in a removed cell, counted like those of the
/// hours with motion: the block of the removal is the first. ADR 0017 section 4,
/// "removed".
const REMOVED_BLOCKS: u32 = 42;
/// The least usual size of an added cell that was never hit. Section 4, "added".
const LEAST_ADDED_SIZE: f32 = 3.0;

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
/// The [`filter`](Self::filter) switch is only kept here: **the mask and the judge do not
/// look at it**, so whoever feeds the judge has to obey it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UserAreas {
    filter: FilterSwitch,
    /// Counts the edits of users.
    revision: u64,
    added: CellSet,
    locked: CellSet,
    removed: CellSet,
    /// The block in which a cell was removed; 0 for one that is not.
    removed_in: Box<PerCell<u32>>,
    /// The cells of the connected added area a cell is in; 0 for one that is not added.
    added_sizes: Box<PerCell<u16>>,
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

    /// `E = grow(learned + added) - removed - locked`.
    pub(super) fn effective(&self, learned: &CellSet) -> CellSet {
        let ignored = learned.union(&self.added).grown();
        ignored.difference(&self.removed).difference(&self.locked)
    }

    /// The usual size of what moves on a cell, or `None` if no motion is usual there.
    /// `measured` is what was seen, 0 before the first hit.
    pub(super) fn usual_size(&self, cell: Cell, is_learned: bool, measured: f32) -> Option<f32> {
        if self.locked.contains(cell) {
            return None; // else it would excuse somebody large beside it
        }
        let added = at(&self.added_sizes, cell);
        if is_learned || (added > 0 && measured > 0.0) {
            return Some(measured);
        }
        (added > 0).then(|| (f32::from(added) / 2.0).max(LEAST_ADDED_SIZE))
    }

    /// Replaces all marks and the switch in block `block`. A cell that stays removed
    /// keeps its date, or each edit elsewhere would prolong it.
    pub(super) fn edit(&mut self, edit: &AreasEdit, block: u32) {
        let (before, dates) = (self.removed, self.removed_in.clone());
        self.set_removed(edit.removed.iter().map(|cell| {
            let date = before.contains(cell).then(|| at(&dates, cell));
            (cell, date.unwrap_or(block))
        }));
        self.set_added(edit.added);
        self.locked = edit.locked;
        self.filter = edit.filter;
        self.revision = self.revision.saturating_add(1);
    }

    /// Takes marks that are over away in block `block`. A date that is still to come is
    /// from before the learned mask was lost and its blocks began anew. It counts as
    /// `block`, or the mark would stay for as long as the old mask had lived.
    pub(super) fn pass_to(&mut self, block: u32) {
        let (before, dates) = (self.removed, self.removed_in.clone());
        let removed = before.iter();
        let removed = removed.map(|cell| (cell, at(&dates, cell).min(block)));
        self.set_removed(removed.filter(|(_, date)| block.saturating_sub(*date) < REMOVED_BLOCKS));
    }

    /// Notes cells that were just learned.
    pub(super) fn add_new(&mut self, mode: Mode, cells: &CellSet) {
        self.new_mut(mode).add(cells);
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
        let open = CellSet::FULL.difference(&self.removed);
        new.intersection(&open.difference(&self.locked).grown())
    }

    const fn new_mut(&mut self, mode: Mode) -> &mut CellSet {
        match mode {
            Mode::Day => &mut self.new_by_day,
            Mode::Infrared => &mut self.new_in_infrared,
        }
    }

    fn set_added(&mut self, added: CellSet) {
        self.added = added;
        *self.added_sizes = [[0; COLUMNS]; ROWS];
        let mut left = added;
        while let Some(area) = left.take_blob() {
            let size = u16::try_from(area.len()).unwrap_or(u16::MAX);
            for cell in area.iter() {
                put(&mut self.added_sizes, cell, size);
            }
        }
    }

    fn set_removed(&mut self, dated: impl Iterator<Item = (Cell, u32)>) {
        self.removed = CellSet::EMPTY;
        *self.removed_in = [[0; COLUMNS]; ROWS];
        for (cell, block) in dated {
            self.removed.add(&CellSet::from_iter([cell]));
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
