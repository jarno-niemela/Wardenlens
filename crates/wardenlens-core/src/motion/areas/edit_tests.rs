//! What a user may send, and what an edit does to the marks.

use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::super::scene::{block, union};
use super::AreaMark::{Added, Locked, NotWatched, Removed};
use super::*;

fn cell(column: u8, row: u8) -> CellSet {
    CellSet::from_iter(Cell::new(column, row))
}

/// An edit with these marks.
fn edit(marks: &[(AreaMark, CellSet)]) -> AreasEdit {
    let marks = marks.iter().flat_map(|(mark, cells)| {
        let places = cells.iter().map(|c| (c.column().into(), c.row().into()));
        places
            .map(|(column, row)| (*mark, column, row))
            .collect::<Vec<_>>()
    });
    AreasEdit::new(marks, FilterSwitch::On).unwrap()
}

#[test]
fn cells_are_accepted_up_to_the_edges_and_each_mark_goes_to_its_own() {
    let marks = [
        (Added, 0, 0),
        (Removed, 31, 0),
        (Locked, 31, 23),
        (NotWatched, 0, 23),
    ];
    let edit = AreasEdit::new(marks, FilterSwitch::Off).unwrap();
    let expected = AreasEdit {
        added: cell(0, 0),
        removed: cell(31, 0),
        locked: cell(31, 23),
        not_watched: cell(0, 23),
        filter: FilterSwitch::Off,
        read_in: None,
    };
    assert_eq!(edit, expected);
    let none = AreasEdit::new([], FilterSwitch::On).unwrap();
    assert!(none.added.is_empty() && none.removed.is_empty() && none.locked.is_empty());
}

#[test]
fn a_cell_outside_the_grid_is_refused_by_its_numbers() {
    for (column, row) in [(32, 0), (0, 24), (256, 0), (0, 256), (u32::MAX, u32::MAX)] {
        for mark in [Added, Removed, Locked, NotWatched] {
            let refused = AreasEdit::new([(Added, 1, 1), (mark, column, row)], FilterSwitch::On);
            let error = AreasEditError::OutsideGrid { column, row };
            assert_eq!(refused, Err(error));
            let text = format!("the cell in column {column}, row {row} is outside the grid");
            assert_eq!(error.to_string(), text);
        }
    }
}

#[test]
fn a_cell_that_comes_again_is_refused_and_told_apart() {
    let (column, row) = (31, 23);
    let all = [Added, Removed, Locked, NotWatched];
    for first in all {
        for second in all {
            let marks = [(first, column, row), (first, 30, 23), (second, column, row)];
            let error = AreasEdit::new(marks, FilterSwitch::On).unwrap_err();
            let (expected, text) = if first == second {
                (AreasEditError::ListedTwice { column, row }, "listed twice")
            } else {
                (AreasEditError::TwoMarks { column, row }, "two different")
            };
            assert_eq!(error, expected, "{first:?}, {second:?}");
            assert!(error.to_string().contains(text));
        }
    }
}

/// The input may be much longer.
#[test]
fn at_most_769_marks_are_read() {
    let mut read = 0;
    let marks = (0_u32..5000).map(|n| {
        read = n;
        (Locked, n % 32, n / 32 % 24)
    });
    let refused = AreasEdit::new(marks, FilterSwitch::On);
    assert_eq!(
        refused,
        Err(AreasEditError::ListedTwice { column: 0, row: 0 })
    );
    assert_eq!(read, 768);
}

#[test]
fn an_edit_replaces_all_marks_and_counts() {
    let mut areas = UserAreas::default();
    assert_eq!((areas.revision(), areas.filter()), (0, FilterSwitch::On));
    areas.edit(
        &edit(&[
            (Added, cell(1, 1)),
            (Removed, cell(2, 2)),
            (Locked, cell(3, 3)),
            (NotWatched, cell(4, 4)),
        ]),
        0,
    );
    let mut second = edit(&[
        (Added, cell(3, 3)),
        (Removed, cell(1, 1)),
        (Locked, cell(2, 2)),
        (NotWatched, cell(5, 5)),
    ]);
    second.filter = FilterSwitch::Off;
    areas.edit(&second, 0);
    assert_eq!(*areas.cells(Added), cell(3, 3));
    assert_eq!(*areas.cells(Removed), cell(1, 1));
    assert_eq!(*areas.cells(Locked), cell(2, 2));
    assert_eq!(*areas.cells(NotWatched), cell(5, 5));
    assert_eq!((areas.revision(), areas.filter()), (2, FilterSwitch::Off));
}

#[test]
fn a_cell_stays_removed_for_42_blocks_from_its_own_removal() {
    let (first, second) = (cell(5, 5), cell(6, 5));
    let mut areas = UserAreas::default();
    areas.edit(&edit(&[(Removed, first)]), 7);
    // The first one is still in the list, as the page shows it.
    areas.edit(&edit(&[(Removed, union(&[first, second]))]), 10);
    for (block, expected) in [
        (48, union(&[first, second])),
        (49, second),
        (51, second),
        (52, CellSet::EMPTY),
    ] {
        areas.pass_to(block);
        assert_eq!(*areas.cells(Removed), expected, "block {block}");
    }
    assert_eq!(areas.revision(), 2, "the time is no edit");
}

/// The learned mask was damaged and its blocks count from 0 again.
#[test]
fn a_removal_later_than_now_counts_from_now() {
    let mut areas = UserAreas::default();
    areas.edit(&edit(&[(Removed, cell(5, 5))]), 5000);
    areas.pass_to(3);
    areas.pass_to(44);
    assert_eq!(*areas.cells(Removed), cell(5, 5));
    areas.pass_to(45);
    assert!(areas.cells(Removed).is_empty());
}

/// A tenth of the 768 cells, rounded up, has to stay.
#[test]
fn at_least_77_cells_stay_watched() {
    let first = |cells: u32| (0..cells).map(|n| (NotWatched, n % 32, n / 32));
    let edit = AreasEdit::new(first(691), FilterSwitch::On).unwrap();
    assert_eq!(edit.not_watched.len(), 691);
    for (cells, watched) in [(692, 76), (768, 0)] {
        let refused = AreasEdit::new(first(cells), FilterSwitch::On);
        let error = AreasEditError::TooFewWatched { watched };
        assert_eq!(refused, Err(error));
        let text = format!("only {watched} cells are watched, and at least 77 have to be");
        assert_eq!(error.to_string(), text);
    }
}

/// `E = grow((learned - not watched) + added) - removed - locked - not watched`.
#[test]
fn what_was_learned_where_nobody_watches_ignores_nothing() {
    let mut areas = UserAreas::default();
    let learned = block(10, 10, 2, 1);
    areas.add_new(Mode::Day, &learned);
    assert_eq!(areas.effective(&learned), block(9, 9, 4, 3));
    areas.edit(&edit(&[(NotWatched, block(11, 8, 9, 9))]), 0);
    assert_eq!(
        areas.effective(&learned),
        block(9, 9, 2, 3),
        "only of 10, 10"
    );
    assert_eq!(areas.new_cells(Mode::Day), cell(10, 10));
    areas.edit(&edit(&[(NotWatched, learned)]), 0);
    assert!(areas.effective(&learned).is_empty());
    assert!(areas.new_cells(Mode::Day).is_empty());
    areas.edit(&edit(&[(NotWatched, learned), (Added, cell(12, 10))]), 0);
    let beside = block(11, 9, 3, 3).difference(&cell(11, 10));
    assert_eq!(
        areas.effective(&learned),
        beside,
        "an added area still grows"
    );
    areas.edit(&edit(&[]), 0);
    assert_eq!(areas.effective(&learned), block(9, 9, 4, 3), "as before");
}
