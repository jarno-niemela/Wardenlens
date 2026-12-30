//! The numbers of the mask page, and what a page that was left open can do.

use super::super::areas::AreaMark::{Added, Locked, Removed};
use super::super::areas::FilterSwitch;
use super::super::scene::{block, union};
use super::areas_tests::{edit, end_block, slot, teach};
use super::scenes::{QUIET, mask_of};
use super::*;

/// An hour in which these cells moved.
fn hour(mask: &mut MotionMask, mode: Mode, cells: &CellSet) {
    for _ in 0..3 {
        let _ = slot(mask, mode, cells);
    }
    mask.history.slot = 11;
    let _ = slot(mask, mode, &QUIET);
}

fn numbers(of: ModeProgress) -> (u32, u32, u16) {
    (of.learned_cells, of.moved_cells, of.most_hours)
}

#[test]
fn progress_counts_the_time_of_both_modes_together() {
    let mut mask = MotionMask::new();
    let time = |mask: &MotionMask| {
        let p = mask.progress();
        (p.blocks, p.hours, p.slots)
    };
    assert_eq!(time(&mask), (0, 0, 0));
    let _ = slot(&mut mask, Mode::Day, &QUIET);
    let _ = slot(&mut mask, Mode::Infrared, &QUIET);
    assert_eq!(time(&mask), (0, 0, 2));
    hour(&mut mask, Mode::Day, &QUIET);
    assert_eq!(time(&mask), (0, 1, 0));
    let _ = end_block(&mut mask);
    let _ = slot(&mut mask, Mode::Day, &QUIET);
    assert_eq!(time(&mask), (1, 0, 1));
}

#[test]
fn progress_tells_what_has_moved_and_how_often_in_each_mode() {
    let mut mask = MotionMask::new();
    let (often, once) = (block(3, 3, 2, 1), block(10, 3, 1, 1));
    // Two slots are not an hour with motion.
    for _ in 0..2 {
        let _ = slot(&mut mask, Mode::Day, &often);
    }
    mask.history.slot = 11;
    let _ = slot(&mut mask, Mode::Day, &QUIET);
    assert_eq!(numbers(mask.progress().day), (0, 0, 0));
    for _ in 0..3 {
        hour(&mut mask, Mode::Day, &often);
    }
    hour(&mut mask, Mode::Day, &once);
    let _ = end_block(&mut mask);
    hour(&mut mask, Mode::Day, &often);
    assert_eq!(numbers(mask.progress().day), (0, 3, 4));
    assert_eq!(numbers(mask.progress().infrared), (0, 0, 0));
}

/// The example of ADR 0017 section 12: enough hours, but the first one too lately.
#[test]
fn six_hours_and_more_are_told_until_the_place_is_learned() {
    let mut mask = MotionMask::new();
    let place = block(3, 3, 1, 1);
    for _ in 0..6 {
        hour(&mut mask, Mode::Day, &place);
    }
    assert_eq!(numbers(mask.progress().day), (0, 1, 6));
    for _ in 0..3 {
        let _ = end_block(&mut mask);
    }
    assert_eq!(numbers(mask.progress().day), (0, 1, 6), "not by waiting");
    hour(&mut mask, Mode::Day, &place);
    assert_eq!(numbers(mask.progress().day), (1, 0, 0));
}

#[test]
fn hours_expire_after_42_blocks_and_more_than_a_byte_of_them_is_counted() {
    let mut mask = MotionMask::new();
    let place = block(3, 3, 1, 1);
    hour(&mut mask, Mode::Day, &place);
    for _ in 0..41 {
        let _ = end_block(&mut mask);
    }
    assert_eq!(numbers(mask.progress().day), (0, 1, 1));
    let _ = end_block(&mut mask);
    assert_eq!(numbers(mask.progress().day), (0, 0, 0));

    let cell = &mut mask.history.day.cells[0];
    cell.hours = [8; 42];
    assert_eq!(numbers(mask.progress().day), (0, 1, 336));
}

#[test]
fn removed_and_locked_cells_are_not_expected_to_be_learned() {
    let (removed, locked, added) = (block(3, 3, 1, 1), block(9, 3, 1, 1), block(15, 3, 1, 1));
    let mut mask = MotionMask::new();
    let all = union(&[removed, locked, added]);
    hour(&mut mask, Mode::Day, &all);
    mask.edit_areas(&edit(&[
        (Removed, removed),
        (Locked, locked),
        (Added, added),
    ]));
    hour(&mut mask, Mode::Day, &all);
    assert_eq!(numbers(mask.progress().day), (0, 1, 2));
}

#[test]
fn learned_areas_are_the_connected_ones_and_say_whether_they_are_new() {
    let (left, right) = (block(3, 3, 2, 2), block(20, 3, 1, 1));
    let mut mask = MotionMask::new();
    assert_eq!(mask.learned_areas(Mode::Day), []);
    let _ = teach(&mut mask, Mode::Day, &union(&[left, right]));
    let area = |cells, is_new| LearnedArea { cells, is_new };
    assert_eq!(
        mask.learned_areas(Mode::Day),
        [area(left, true), area(right, true)]
    );
    assert_eq!(mask.learned_areas(Mode::Infrared), []);
    assert!(mask.see(Mode::Day, &block(3, 3, 2, 1)));
    assert!(mask.learned_areas(Mode::Day)[0].is_new, "one cell is left");
    assert!(mask.see(Mode::Day, &left));
    assert_eq!(
        mask.learned_areas(Mode::Day),
        [area(left, false), area(right, true)]
    );
}

// ---- a page that was left open ----

const PLACE: fn() -> CellSet = || block(10, 10, 2, 1);

/// A mask with a removal of block 0, in block `blocks`.
fn removed_since(blocks: u32) -> MotionMask {
    let mut mask = mask_of(&PLACE(), 9);
    mask.edit_areas(&edit(&[(Removed, PLACE())]));
    for _ in 0..blocks {
        let _ = end_block(&mut mask);
    }
    mask
}

fn removed(mask: &MotionMask) -> CellSet {
    *mask.areas().cells(Removed)
}

/// As the service keeps it over a restart.
fn restarted(mask: &MotionMask) -> MotionMask {
    let mut back = MotionMask::from_bytes(&mask.to_bytes()).unwrap();
    let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
    assert_eq!(&areas, mask.areas());
    assert!(!back.restore_areas(areas));
    back
}

#[test]
fn a_page_left_open_does_not_renew_a_removal_that_has_ended() {
    let base = mask_of(&PLACE(), 9).progress().blocks;
    let more = block(20, 10, 1, 1);
    let page = |read| edit(&[(Removed, union(&[PLACE(), more]))]).read_in(read);
    // The block in which the page was read, and whether the removal begins again.
    for (read, is_wanted) in [(0, false), (41, false), (42, true), (45, true)] {
        for restarts in [false, true] {
            let mut mask = removed_since(45);
            if restarts {
                mask = restarted(&mask);
            }
            assert_eq!(removed(&mask), QUIET, "it ended after 42 blocks");
            assert_eq!(mask.areas().revision(), 1, "which is no edit");
            mask.edit_areas(&page(base + read));
            let expected = if is_wanted {
                union(&[PLACE(), more])
            } else {
                more
            };
            assert_eq!(removed(&mask), expected, "read in block {read}");
            assert_eq!(mask.areas().revision(), 2);
        }
    }
}

#[test]
fn a_page_left_open_keeps_a_removal_that_goes_on_with_its_date() {
    let mut mask = removed_since(41);
    let base = mask.progress().blocks - 41;
    mask.edit_areas(&edit(&[(Removed, PLACE())]).read_in(base));
    assert_eq!(removed(&mask), PLACE());
    let _ = end_block(&mut mask);
    assert_eq!(removed(&mask), QUIET, "not renewed");
}

/// The revision of the page is another one after an edit, so what ended before it plays no part.
#[test]
fn what_ended_before_the_last_edit_is_forgotten() {
    let mut mask = removed_since(45);
    mask.edit_areas(&edit(&[]));
    mask.edit_areas(&edit(&[(Removed, PLACE())]).read_in(0));
    assert_eq!(removed(&mask), PLACE());
}

/// The learned mask was lost, so its blocks begin again and say nothing about the page.
#[test]
fn an_ended_removal_does_not_come_back_with_a_new_count_of_blocks() {
    let mask = removed_since(45);
    let mut new = MotionMask::new();
    assert!(new.restore_areas(mask.areas().clone()));
    assert_eq!(removed(&new), QUIET);
    assert_eq!(new.areas().to_bytes()[404..], [0; 96 + 4 * 768]);
}

#[test]
fn an_edit_with_the_switch_off_keeps_the_marks() {
    let marks = [(Added, 3, 3), (Locked, 9, 3)];
    let mut mask = MotionMask::new();
    mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::Off).unwrap());
    assert_eq!(mask.areas().filter(), FilterSwitch::Off);
    assert_eq!(*mask.areas().cells(Locked), block(9, 3, 1, 1));
}
