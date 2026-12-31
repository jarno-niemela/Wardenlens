//! The 32x24 cells of a picture and sets of them.

use super::constants::{ACTIVE_PIXELS, CELL_SIDE, CELLS, COLUMNS, FRAME_WIDTH, ROWS};

/// A value for each cell, row by row.
pub(super) type PerCell<T> = [[T; COLUMNS]; ROWS];

/// Folds the pixels of each cell of a plane with `add`, beginning with `start`.
pub(super) fn per_cell<P: Copy, T: Copy>(
    plane: &[P],
    start: T,
    add: impl Fn(T, P) -> T,
) -> PerCell<T> {
    let mut cells = [[start; COLUMNS]; ROWS];
    let (lines, _) = plane.as_chunks::<FRAME_WIDTH>();
    for (row, lines) in cells.iter_mut().zip(lines.chunks(CELL_SIDE)) {
        for line in lines {
            let (parts, _) = line.as_chunks::<CELL_SIDE>();
            for (cell, pixels) in row.iter_mut().zip(parts) {
                *cell = pixels.iter().fold(*cell, |sum, &pixel| add(sum, pixel));
            }
        }
    }
    cells
}

/// One cell of the grid. Column 0, row 0 is at the top left.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cell {
    row: u8,
    column: u8,
}

impl Cell {
    /// The cell at `column` (0 to 31) and `row` (0 to 23), or `None` outside
    /// the picture.
    pub fn new(column: u8, row: u8) -> Option<Self> {
        (usize::from(column) < COLUMNS && usize::from(row) < ROWS).then_some(Self { row, column })
    }

    /// All cells in reading order.
    pub(super) fn all() -> impl Iterator<Item = Self> {
        (0_u8..24).flat_map(|row| (0_u8..32).map(move |column| Self { row, column }))
    }

    /// The column, 0 to 31.
    pub const fn column(self) -> u8 {
        self.column
    }

    /// The row, 0 to 23.
    pub const fn row(self) -> u8 {
        self.row
    }
}

/// The bytes of a stored [`CellSet`]: 4 for each of the 24 rows.
pub(super) const CELL_SET_BYTES: usize = 96;

/// A set of cells. Small enough to copy, and it never allocates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct CellSet {
    /// One word per row; bit `n` is column `n`.
    rows: [u32; ROWS],
}

impl CellSet {
    /// The set without cells.
    pub(super) const EMPTY: Self = Self { rows: [0; ROWS] };

    /// The cells in which enough pixels changed, from the count of each.
    pub(super) fn active(changed: &PerCell<u8>) -> Self {
        let word = |row: &[u8; COLUMNS]| {
            row.iter().rev().fold(0, |word, &pixels| {
                (word << 1) | u32::from(pixels >= ACTIVE_PIXELS)
            })
        };
        Self {
            rows: changed.each_ref().map(word),
        }
    }

    /// All cells of the picture.
    pub(super) const FULL: Self = Self {
        rows: [u32::MAX; ROWS],
    };

    /// The cells that are in this set, in `other` or in both.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mut all = *self;
        all.add(other);
        all
    }

    /// The cells of this set that are not in `other`.
    #[must_use]
    pub fn difference(&self, other: &Self) -> Self {
        let mut left = *self;
        for (row, taken) in left.rows.iter_mut().zip(&other.rows) {
            *row &= !taken;
        }
        left
    }

    /// The cells that are in both sets.
    pub(super) fn intersection(&self, other: &Self) -> Self {
        let mut common = *self;
        for (row, own) in common.rows.iter_mut().zip(&other.rows) {
            *row &= own;
        }
        common
    }

    /// Row by row, little endian; bit `n` of a row is column `n`.
    pub(super) fn to_bytes(self) -> [u8; CELL_SET_BYTES] {
        let mut bytes = [0; CELL_SET_BYTES];
        let (places, _) = bytes.as_chunks_mut();
        for (place, row) in places.iter_mut().zip(self.rows) {
            *place = row.to_le_bytes();
        }
        bytes
    }

    /// The set with this [form](Self::to_bytes). All bytes are one.
    pub(super) fn from_bytes(bytes: &[u8; CELL_SET_BYTES]) -> Self {
        let mut set = Self::EMPTY;
        let (rows, _) = bytes.as_chunks();
        for (row, bytes) in set.rows.iter_mut().zip(rows) {
            *row = u32::from_le_bytes(*bytes);
        }
        set
    }

    /// The number of cells, at most 768.
    pub fn len(&self) -> u32 {
        self.rows.iter().map(|row| row.count_ones()).sum()
    }

    /// Whether no cell is in the set.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The share of the picture the cells cover, 0 to 1.
    pub fn share(&self) -> f64 {
        f64::from(self.len()) / f64::from(CELLS)
    }

    /// Whether `cell` is in the set.
    pub fn contains(&self, cell: Cell) -> bool {
        let row = self.rows.get(usize::from(cell.row));
        row.is_some_and(|row| row & bit(cell.column) != 0)
    }

    /// The cells in reading order.
    pub fn iter(&self) -> impl Iterator<Item = Cell> + '_ {
        (0_u8..).zip(&self.rows).flat_map(|(row, &word)| {
            (0_u8..32)
                .filter(move |&column| word & bit(column) != 0)
                .map(move |column| Cell { row, column })
        })
    }

    /// The set with the up to 8 neighbours of each cell that are inside the
    /// picture.
    #[must_use]
    pub fn grown(&self) -> Self {
        let wide = self.rows.map(|row| row | (row << 1) | (row >> 1));
        let mut rows = wide;
        for (row, above) in rows.iter_mut().skip(1).zip(&wide) {
            *row |= above;
        }
        for (row, below) in rows.iter_mut().zip(wide.iter().skip(1)) {
            *row |= below;
        }
        Self { rows }
    }

    /// Adds the cells of `other`.
    pub(super) fn add(&mut self, other: &Self) {
        for (row, more) in self.rows.iter_mut().zip(&other.rows) {
            *row |= more;
        }
    }

    /// Whether the sets share a cell.
    pub(super) fn intersects(&self, other: &Self) -> bool {
        self.rows.iter().zip(&other.rows).any(|(a, b)| a & b != 0)
    }

    /// The number of cells that are in `other` as well.
    pub(super) fn count_in(&self, other: &Self) -> u32 {
        let rows = self.rows.iter().zip(&other.rows);
        rows.map(|(a, b)| (a & b).count_ones()).sum()
    }

    /// Takes one blob out of the set: the cells connected with the first one,
    /// diagonals included. `None` when the set is empty.
    pub(super) fn take_blob(&mut self) -> Option<Self> {
        self.take_connected(Self::grown)
    }

    /// The same, but cells with one empty cell between them are connected too.
    pub(super) fn take_loose_blob(&mut self) -> Option<Self> {
        self.take_connected(|blob| blob.grown().grown())
    }

    /// Takes the first cell out of the set and all that can be reached from it,
    /// each step within what `reach` makes of the cells so far.
    fn take_connected(&mut self, reach: impl Fn(&Self) -> Self) -> Option<Self> {
        let mut blob = Self::from_iter([self.iter().next()?]);
        loop {
            let mut next = reach(&blob);
            next = next.intersection(self);
            if next == blob {
                break;
            }
            blob = next;
        }
        *self = self.difference(&blob);
        Some(blob)
    }
}

/// The bit of a column in the word of its row.
fn bit(column: u8) -> u32 {
    1_u32.checked_shl(u32::from(column)).unwrap_or(0)
}

impl FromIterator<Cell> for CellSet {
    fn from_iter<I: IntoIterator<Item = Cell>>(cells: I) -> Self {
        let mut set = Self::default();
        for cell in cells {
            if let Some(row) = set.rows.get_mut(usize::from(cell.row)) {
                *row |= bit(cell.column);
            }
        }
        set
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn cell(column: u8, row: u8) -> Cell {
        Cell::new(column, row).unwrap()
    }

    #[test]
    fn a_cell_lies_inside_the_picture() {
        assert!(Cell::new(31, 23).is_some());
        assert_eq!(Cell::new(32, 23), None);
        assert_eq!(Cell::new(31, 24), None);
        assert_eq!((cell(31, 2).column(), cell(31, 2).row()), (31, 2));
    }

    #[test]
    fn a_cell_is_active_from_20_changed_pixels() {
        let mut changed = [[0; COLUMNS]; ROWS];
        changed[0][0] = 19;
        changed[0][31] = 20;
        changed[23][0] = 21;
        changed[23][31] = 100;
        let active: Vec<Cell> = CellSet::active(&changed).iter().collect();
        assert_eq!(active, [cell(31, 0), cell(0, 23), cell(31, 23)]);
    }

    #[test]
    fn growing_adds_the_neighbours_inside_the_picture() {
        for (column, row, expected) in [(0, 0, 4), (31, 23, 4), (31, 5, 6), (7, 0, 6), (7, 7, 9)] {
            let grown = CellSet::from_iter([cell(column, row)]).grown();
            assert_eq!(grown.len(), expected, "{column},{row}");
            assert!(
                grown
                    .iter()
                    .all(|c| c.column.abs_diff(column) <= 1 && c.row.abs_diff(row) <= 1)
            );
        }
    }

    #[test]
    fn share_is_the_part_of_768_cells() {
        assert!(CellSet::default().is_empty());
        assert!(CellSet::default().share().abs() < 1e-12);
        let half = (0..32).flat_map(|column| (0..12).map(move |row| cell(column, row)));
        assert!((CellSet::from_iter(half).share() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn blobs_connect_over_corners_but_not_over_a_free_cell() {
        let mut cells = CellSet::from_iter([cell(3, 3), cell(4, 4), cell(5, 3), cell(7, 3)]);
        let first = cells.take_blob().unwrap();
        assert_eq!(
            first,
            CellSet::from_iter([cell(3, 3), cell(4, 4), cell(5, 3)])
        );
        assert_eq!(cells.take_blob(), Some(CellSet::from_iter([cell(7, 3)])));
        assert_eq!(cells.take_blob(), None);
    }

    #[test]
    fn loose_blobs_connect_over_one_free_cell_but_not_over_two() {
        let first = [cell(3, 3), cell(5, 3), cell(7, 5), cell(6, 7)];
        let second = [cell(3, 10), cell(3, 12)];
        let mut cells = CellSet::from_iter(first.into_iter().chain(second));
        assert_eq!(cells.take_loose_blob(), Some(CellSet::from_iter(first)));
        assert_eq!(cells.take_loose_blob(), Some(CellSet::from_iter(second)));
        assert_eq!(cells.take_loose_blob(), None);
        // Nor from the end of a row to the start of the next.
        let mut cells = CellSet::from_iter([cell(31, 3), cell(0, 4)]);
        assert_eq!(cells.take_loose_blob().unwrap().len(), 1);
    }

    #[test]
    fn union_difference_and_intersection_in_the_corners_of_the_picture() {
        let set =
            |cells: &[(u8, u8)]| -> CellSet { cells.iter().map(|&(c, r)| cell(c, r)).collect() };
        let (a, b) = (set(&[(0, 0), (31, 23)]), set(&[(31, 23), (31, 0)]));
        assert_eq!(a.union(&b), set(&[(0, 0), (31, 23), (31, 0)]));
        assert_eq!(a.difference(&b), set(&[(0, 0)]));
        assert_eq!(b.difference(&a), set(&[(31, 0)]));
        assert_eq!(a.intersection(&b), set(&[(31, 23)]));
        assert_eq!(CellSet::FULL.len(), CELLS);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn a_set_holds_exactly_the_cells_it_was_made_of(
            places in proptest::collection::btree_set((0_u8..24, 0_u8..32), 0..200)
        ) {
            let set: CellSet = places.iter().map(|&(row, column)| cell(column, row)).collect();
            let back: Vec<(u8, u8)> = set.iter().map(|c| (c.row(), c.column())).collect();
            prop_assert_eq!(back, places.iter().copied().collect::<Vec<_>>());
            prop_assert_eq!(usize::try_from(set.len()).unwrap(), places.len());
            for row in 0..24 {
                for column in 0..32 {
                    prop_assert_eq!(set.contains(cell(column, row)), places.contains(&(row, column)));
                }
            }
        }
    }
}
