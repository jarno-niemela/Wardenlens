//! What makes a track pass, at each limit, and long or joined ways.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use proptest::prelude::*;

use super::super::grid::CellSet;
use super::super::scene::block;
use super::scenes::area;
use super::way::{Sample, Way};

fn way(frames: &[CellSet]) -> Way {
    let mut way = Way::new();
    for (at, cells) in (0..).zip(frames) {
        add(&mut way, at, cells);
    }
    way
}

fn add(way: &mut Way, at: u32, cells: &CellSet) {
    if cells.is_empty() {
        return;
    }
    let mut sample = Sample::default();
    sample.add(cells);
    way.add(at, sample);
    way.note_blob(u8::try_from(cells.len()).unwrap());
}

fn passes(frames: &[CellSet]) -> bool {
    way(frames).passing().is_some()
}

#[test]
fn a_centre_that_moves_4_cells_passes() {
    let start = block(5, 5, 1, 10);
    let moved = block(9, 5, 1, 10);
    assert!(passes(&[start, moved]));
    // One of the ten cells stays a column behind.
    let short = CellSet::from_iter(block(9, 5, 1, 9).iter().chain(block(8, 14, 1, 1).iter()));
    assert!(!passes(&[start, short]), "3.9 cells");
    assert!(passes(&[block(5, 5, 4, 1), block(5, 9, 4, 1)]), "down");
    assert!(passes(&[block(5, 9, 4, 1), block(5, 5, 4, 1)]), "up");
    assert!(!passes(&[block(5, 5, 1, 1), block(8, 8, 1, 1)]), "3 and 3");
    // Coming back does not undo it.
    assert!(passes(&[start, moved, start]));
}

#[test]
fn a_blob_of_more_than_24_cells_passes() {
    assert!(!passes(&[block(5, 5, 6, 4)]));
    assert!(passes(&[block(5, 5, 5, 5)]));
}

/// 9 or more frames, the first third with `first` and the last with `last` cells.
fn grown(frames: usize, first: i32, last: i32, moved: f64) -> Vec<CellSet> {
    let third = frames / 3;
    (0..frames)
        .map(|at| {
            let is_last = at >= frames - third;
            let height = if is_last { last } else { first };
            // The centre stays in the middle of the column.
            let row = 10.0 - f64::from(height) / 2.0;
            area(
                if is_last { 5.0 + moved } else { 5.0 },
                row.round(),
                1,
                height,
            )
        })
        .collect()
}

#[test]
fn a_size_that_changes_3_times_passes() {
    assert!(passes(&grown(9, 2, 6, 0.0)));
    assert!(passes(&grown(9, 6, 2, 0.0)), "somebody who goes away");
    assert!(!passes(&grown(8, 2, 6, 0.0)), "8 frames");
    assert!(!passes(&grown(9, 1, 5, 0.0)), "5 cells");
    assert!(!passes(&grown(9, 7, 20, 0.0)), "2.9 times");
}

#[test]
fn a_size_that_changes_1_7_times_passes_with_2_cells_of_way() {
    assert!(passes(&grown(9, 4, 7, 2.0)));
    assert!(!passes(&grown(9, 4, 7, 1.0)), "1 cell of way");
    assert!(!passes(&grown(9, 4, 6, 2.0)), "1.5 times");
}

#[test]
fn one_odd_frame_is_no_change_of_size() {
    let mut frames = grown(9, 2, 2, 0.0);
    frames[0] = block(5, 6, 1, 8);
    assert!(!passes(&frames));
}

#[test]
fn a_long_way_keeps_its_extent_and_its_change_of_size() {
    // An hour in one place, with one step aside for a single frame.
    let mut frames = vec![block(10, 10, 2, 2); 18_000];
    assert!(!passes(&frames));
    for at in [1, 63, 64, 65, 9_001, 17_999] {
        frames[at] = block(14, 10, 2, 2);
        assert!(passes(&frames), "{at}");
        frames[at] = block(10, 10, 2, 2);
    }
    for frames in [64, 65, 130, 5_000] {
        assert!(passes(&grown(frames, 2, 6, 0.0)), "{frames}");
        assert!(!passes(&grown(frames, 2, 5, 0.0)), "{frames}");
        assert!(way(&grown(frames, 2, 2, 0.0)).frames() >= 21);
    }
}

#[test]
fn a_joined_way_brings_its_extent_and_its_large_blob() {
    let here = || way(&vec![block(10, 10, 2, 2); 200]);
    let mut other = vec![block(10, 10, 2, 2); 200];
    let mut joined = here();
    joined.join(&way(&other), 0);
    assert!(joined.passing().is_none());
    other[101] = block(14, 10, 2, 2);
    let mut joined = here();
    joined.join(&way(&other), 0);
    assert!(joined.passing().is_some(), "from a frame without a sample");
    let mut joined = here();
    joined.join(&way(&[block(8, 8, 5, 5)]), 0);
    assert!(joined.passing().is_some(), "a large blob");
}

#[test]
fn a_far_frame_number_is_no_endless_loop() {
    let mut far = way(&[block(10, 10, 2, 2)]);
    add(&mut far, u32::MAX, &block(14, 10, 2, 2));
    add(&mut far, u32::MAX, &block(18, 10, 2, 2));
    assert!(far.passing().is_some());
}

proptest! {
    #[test]
    fn joined_ways_are_as_if_they_had_been_one(
        first in proptest::collection::vec(0_i32..4, 1..64),
        second in proptest::collection::vec(0_i32..4, 1..64),
        later in 0_usize..40,
    ) {
        let frame = |column: f64, wide: i32| area(column, 10.0, wide, 1);
        let one: Vec<_> = first.iter().map(|w| frame(5.0, (*w).max(1))).collect();
        let two: Vec<_> = second.iter().map(|w| frame(12.0, *w)).collect();
        let last = (two.len() + later).max(one.len());
        prop_assume!(last <= 64 && !two[0].is_empty());
        let both: Vec<CellSet> = (0..last)
            .map(|at| {
                let b = at.checked_sub(later).and_then(|at| two.get(at));
                one.get(at).into_iter().chain(b).flat_map(CellSet::iter).collect()
            })
            .collect();
        let mut joined = way(&one);
        joined.join(&way(&two), u32::try_from(later).unwrap());
        let whole = way(&both);
        prop_assert_eq!(joined.extent(), whole.extent());
        prop_assert_eq!(joined.passing().is_some(), whole.passing().is_some());
        prop_assert_eq!(joined.frames(), whole.frames());
        prop_assert_eq!(joined.first_centre(), whole.first_centre());
    }
}
