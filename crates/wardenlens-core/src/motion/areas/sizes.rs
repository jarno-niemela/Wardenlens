//! How large the usual motion in an added area is (ADR 0017 section 4, "added" and "The
//! user areas in detail").

use super::super::constants::{COLUMNS, ROWS};
use super::super::grid::{Cell, CellSet, PerCell};
use super::{at, put};

/// The least usual size of an added cell that was never hit. Section 4, "added".
const LEAST_SIZE: f32 = 3.0;

/// The size of what moved on a cell in one mode, in cells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::motion) enum Measured {
    /// Nothing hit the cell yet.
    Never,
    /// Something did, and something of at least half this size in the last 90 blocks.
    Lately(f32),
    /// Nothing as large did for 90 whole blocks. It may have been somebody who worked there
    /// once.
    LongAgo(f32),
}

/// The usual size of each added cell in one mode, worked out when the areas or the
/// measured sizes change and not for every frame.
#[derive(Debug, Clone)]
pub(in crate::motion) struct AddedSizes(Box<PerCell<f32>>);

impl AddedSizes {
    pub(in crate::motion) fn new() -> Self {
        Self(Box::new([[0.0; COLUMNS]; ROWS]))
    }

    /// A cell whose size was renewed lately has its own. The others of its connected area expect
    /// no more than the largest of these, or somebody who touches one of them could be as
    /// large as half the area.
    ///
    /// A cell with a size from long ago is one of these others, but keeps its size if that is
    /// less. If no size in the area is from lately, the smallest size counts instead of the
    /// largest: else a large one that small cloth had replaced would be back when the cloth
    /// rests. So **time alone never raises a size**.
    pub(in crate::motion) fn update(
        &mut self,
        added: &CellSet,
        measured: impl Fn(Cell) -> Measured,
    ) {
        *self.0 = [[0.0; COLUMNS]; ROWS];
        let mut left = *added;
        while let Some(area) = left.take_blob() {
            let half = f32::from(u16::try_from(area.len()).unwrap_or(u16::MAX)) / 2.0;
            let half = half.max(LEAST_SIZE);
            let (mut lately, mut long_ago) = (None, None);
            for cell in area.iter() {
                match measured(cell) {
                    Measured::Never => {}
                    Measured::Lately(own) => {
                        lately = Some(lately.map_or(own, |most: f32| most.max(own)));
                    }
                    Measured::LongAgo(own) => {
                        long_ago = Some(long_ago.map_or(own, |least: f32| least.min(own)));
                    }
                }
            }
            let expected = lately
                .or(long_ago)
                .map_or(half, |size| half.min(size.max(LEAST_SIZE)));
            for cell in area.iter() {
                let size = match measured(cell) {
                    Measured::Never => expected,
                    Measured::Lately(own) => own,
                    Measured::LongAgo(own) => own.min(expected),
                };
                put(&mut self.0, cell, size);
            }
        }
    }

    /// `None` for a cell that is not added.
    pub(in crate::motion) fn of(&self, cell: Cell) -> Option<f32> {
        Some(at(&self.0, cell)).filter(|size| *size > 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::scene::{block, union};
    use super::*;

    fn sizes(added: &CellSet, hit: &CellSet, size: f32) -> impl Fn(u8, u8) -> Option<f32> + use<> {
        let mut sizes = AddedSizes::new();
        sizes.update(&block(0, 0, 32, 24), |_| Measured::Lately(24.0)); // it forgets what was before
        sizes.update(added, |cell| {
            if hit.contains(cell) {
                Measured::Lately(size)
            } else {
                Measured::Never
            }
        });
        move |column, row| sizes.of(Cell::new(column, row).unwrap())
    }

    #[test]
    fn an_added_area_has_half_its_cells_as_size_until_it_was_hit() {
        let (wide, small) = (block(2, 2, 5, 3), block(20, 2, 2, 3));
        let (tiny, corner) = (block(20, 8, 2, 2), block(22, 10, 1, 1));
        let added = union(&[wide, small, tiny, corner]);
        let size = sizes(&added, &block(7, 4, 1, 1), 9.0);
        assert_eq!(size(6, 4), Some(7.5), "half of 15");
        assert_eq!(size(20, 2), Some(3.0), "half of 6");
        assert_eq!(size(21, 9), Some(3.0), "at least 3, not 2.5");
        assert_eq!(size(7, 4), None, "hit beside it, but not added");
        assert_eq!(size(30, 20), None);
    }

    #[test]
    fn after_a_hit_the_rest_of_the_area_expects_the_largest_measured_size() {
        let added = union(&[block(2, 2, 5, 4), block(20, 2, 5, 4)]);
        let hit = union(&[block(2, 2, 1, 1), block(7, 7, 1, 1)]);
        for (measured, expected) in [(0.5, 3.0), (4.5, 4.5), (10.0, 10.0), (19.0, 10.0)] {
            let size = sizes(&added, &hit, measured);
            assert_eq!(size(2, 2), Some(measured), "its own");
            assert_eq!(size(6, 5), Some(expected));
            assert_eq!(size(20, 2), Some(10.0), "another area");
        }
    }
}
