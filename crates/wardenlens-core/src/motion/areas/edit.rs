//! Marks as a user sends them, checked once.

use thiserror::Error;

use super::super::grid::{Cell, CellSet};
use super::FilterSwitch;

/// What a user can say about a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AreaMark {
    /// The usual motion there is ignored without waiting until it is learned.
    Added,
    /// It is forgotten, and learned again after 14 days at the earliest.
    Removed,
    /// It is never ignored.
    Locked,
}

/// Why marks are refused. Rows and columns count from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum AreasEditError {
    /// The grid has no such cell.
    #[error("the cell in column {column}, row {row} is outside the grid")]
    OutsideGrid {
        /// The column that was given.
        column: u32,
        /// The row that was given.
        row: u32,
    },
    /// The same mark was given to a cell twice.
    #[error("the cell in column {column}, row {row} is listed twice")]
    ListedTwice {
        /// Its column.
        column: u32,
        /// Its row.
        row: u32,
    },
    /// Two different marks were given to a cell.
    #[error("the cell in column {column}, row {row} has two different marks")]
    TwoMarks {
        /// Its column.
        column: u32,
        /// Its row.
        row: u32,
    },
}

/// The marks and the switch that replace those of a camera. A cell has at most one mark.
///
/// ```
/// use wardenlens_core::motion::{
///     AreaMark, AreasEdit, AreasEditError, Cell, FilterSwitch, Mode, MotionMask,
/// };
///
/// let mut mask = MotionMask::new();
/// let edit = AreasEdit::new([(AreaMark::Added, 4, 7)], FilterSwitch::On)?;
/// mask.edit_areas(&edit);
/// assert!(Cell::new(5, 8).is_some_and(|cell| mask.area(Mode::Day).contains(cell)));
///
/// let twice = [(AreaMark::Added, 4, 7), (AreaMark::Locked, 4, 7)];
/// let refused = AreasEdit::new(twice, FilterSwitch::On);
/// assert_eq!(refused, Err(AreasEditError::TwoMarks { column: 4, row: 7 }));
/// # Ok::<(), AreasEditError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AreasEdit {
    pub(super) added: CellSet,
    pub(super) removed: CellSet,
    pub(super) locked: CellSet,
    pub(super) filter: FilterSwitch,
    /// See [`read_in`](Self::read_in).
    pub(super) read_in: Option<u32>,
}

impl AreasEdit {
    /// Checks the marks of all cells that have one, each with column and row. However
    /// many there are, at most 769 are read.
    ///
    /// # Errors
    ///
    /// [`AreasEditError`] for the first cell that is outside the grid or was there before.
    pub fn new(
        marks: impl IntoIterator<Item = (AreaMark, u32, u32)>,
        filter: FilterSwitch,
    ) -> Result<Self, AreasEditError> {
        let mut edit = Self {
            added: CellSet::EMPTY,
            removed: CellSet::EMPTY,
            locked: CellSet::EMPTY,
            filter,
            read_in: None,
        };
        for (mark, column, row) in marks {
            let cell = u8::try_from(column).ok().zip(u8::try_from(row).ok());
            let cell = cell
                .and_then(|(column, row)| Cell::new(column, row))
                .ok_or(AreasEditError::OutsideGrid { column, row })?;
            let own = match mark {
                AreaMark::Added => &mut edit.added,
                AreaMark::Removed => &mut edit.removed,
                AreaMark::Locked => &mut edit.locked,
            };
            if own.contains(cell) {
                return Err(AreasEditError::ListedTwice { column, row });
            }
            own.add(&CellSet::from_iter([cell]));
            if has_two_marks([&edit.added, &edit.removed, &edit.locked]) {
                return Err(AreasEditError::TwoMarks { column, row });
            }
        }
        Ok(edit)
    }

    /// The user saw the areas in this block of analysed time
    /// ([`LearningProgress::blocks`](super::super::LearningProgress::blocks)). A removal
    /// that ended since then is dropped from the edit: it is there because the page was
    /// left open, not because the user wants another 14 days.
    #[must_use]
    pub fn read_in(mut self, block: u32) -> Self {
        self.read_in = Some(block);
        self
    }
}

/// Whether a cell is in more than one of the sets. Stored marks are checked with it too.
pub(super) fn has_two_marks([a, b, c]: [&CellSet; 3]) -> bool {
    a.intersects(b) || a.intersects(c) || b.intersects(c)
}
