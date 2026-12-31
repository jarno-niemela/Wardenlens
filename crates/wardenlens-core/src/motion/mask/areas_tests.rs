//! What is learned together with what a user says about it (ADR 0017 section 4,
//! "Effective mask").
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use proptest::test_runner::TestRunner;

use super::super::areas::AreaMark::{Added, Locked, Removed};
use super::super::areas::FilterSwitch;
use super::super::scene::{Dice, block, union};
use super::history::CellHistory;
use super::scenes::{
    Player, QUIET, SEVEN_HOURS, all_hit, cloth, hits, mask_from, mask_of, play, random, windy,
};
use super::slot::Hits;
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

pub(super) fn hit(cells: &CellSet, size: u8) -> Hits {
    let mut hits = all_hit(0);
    for (cell, peak) in Cell::all().zip(hits.as_flattened_mut()) {
        *peak = if cells.contains(cell) { size } else { 0 };
    }
    hits
}

pub(super) fn edit(marks: &[(AreaMark, CellSet)]) -> AreasEdit {
    let all = marks.iter().flat_map(|(mark, cells)| {
        let places: Vec<_> = cells.iter().collect();
        places
            .into_iter()
            .map(|cell| (*mark, cell.column().into(), cell.row().into()))
    });
    AreasEdit::new(all, FilterSwitch::On).unwrap()
}

/// One slot in which these cells were hit.
pub(super) fn slot(mask: &mut MotionMask, mode: Mode, cells: &CellSet) -> SlotEnd {
    let finished = Finished {
        hits: hit(cells, 9),
        is_crowded: false,
        blocked: None,
    };
    mask.learn(mode, &finished, false)
}

/// Goes to the last slot of the block and ends it.
pub(super) fn end_block(mask: &mut MotionMask) -> SlotEnd {
    (mask.history.hour, mask.history.slot) = (7, 11);
    slot(mask, Mode::Day, &QUIET)
}

/// What a place needs to be learned: 2 hours in each of 4 blocks. Returns the ends of
/// the slots with hits.
pub(super) fn teach(mask: &mut MotionMask, mode: Mode, cells: &CellSet) -> Vec<SlotEnd> {
    let mut ends = Vec::new();
    for _ in 0..4 {
        for _ in 0..2 {
            ends.extend([(); 3].map(|()| slot(mask, mode, cells)));
            mask.history.slot = 11;
            let _ = slot(mask, mode, &QUIET);
        }
        let _ = end_block(mask);
    }
    ends
}

/// The formula of the ADR, cell by cell.
fn expected_area(ignored: &CellSet, never: &CellSet) -> CellSet {
    let is_near =
        |a: Cell, b: Cell| a.column().abs_diff(b.column()) <= 1 && a.row().abs_diff(b.row()) <= 1;
    let in_area =
        |cell: &Cell| !never.contains(*cell) && ignored.iter().any(|own| is_near(own, *cell));
    Cell::all().filter(in_area).collect()
}

/// Every mark on a learned cell and on one that is not, and on their neighbours.
#[test]
fn the_precedence_of_marks_and_what_is_learned() {
    let (middle, ring) = (block(10, 10, 1, 1), block(9, 9, 3, 3));
    let ring = ring.difference(&middle);
    let all = union(&[middle, ring]);
    // Learned, the mark of the middle, the mark of the ring, what is ignored.
    let table = [
        (false, None, None, QUIET),
        (false, Some(Added), None, all),
        (false, Some(Removed), None, QUIET),
        (false, Some(Locked), None, QUIET),
        (false, Some(Added), Some(Removed), middle),
        (false, Some(Added), Some(Locked), middle),
        (true, None, None, all),
        (true, Some(Added), None, all),
        (true, Some(Removed), None, QUIET),
        (true, Some(Locked), None, ring),
        (true, None, Some(Removed), middle),
        (true, None, Some(Locked), middle),
        (true, Some(Removed), Some(Locked), QUIET),
        (true, Some(Locked), Some(Removed), QUIET),
        (true, Some(Added), Some(Locked), middle),
        (true, Some(Added), Some(Removed), middle),
    ];
    for (is_learned, of_middle, of_ring, expected) in table {
        let mut mask = if is_learned {
            mask_of(&middle, 9)
        } else {
            MotionMask::new()
        };
        let marks = [(of_middle, middle), (of_ring, ring)];
        let marks: Vec<_> = marks
            .into_iter()
            .filter_map(|(mark, cells)| Some((mark?, cells)))
            .collect();
        mask.edit_areas(&edit(&marks));
        let row = format!("{is_learned} {of_middle:?} {of_ring:?}");
        assert_eq!(mask.area(Mode::Day), expected, "{row}");
        // An added area holds in both modes, what is learned by day does not.
        let in_infrared = if of_middle == Some(Added) {
            expected
        } else {
            QUIET
        };
        assert_eq!(mask.area(Mode::Infrared), in_infrared, "{row}");
    }
}

#[test]
fn an_added_ring_grows_around_a_locked_cell_but_never_into_it() {
    let middle = block(10, 10, 1, 1);
    let ring = block(9, 9, 3, 3).difference(&middle);
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Added, ring), (Locked, middle)]));
    let expected = block(8, 8, 5, 5).difference(&middle);
    assert_eq!(mask.area(Mode::Day), expected);
}

#[test]
fn a_removed_area_is_forgotten_at_once_and_learned_from_zero_after_42_blocks() {
    let (place, other) = (block(5, 5, 2, 2), block(20, 5, 2, 2));
    let both = union(&[place, other]);
    let mut mask = MotionMask::new();
    for mode in MODES {
        let _ = teach(&mut mask, mode, &both);
        assert_eq!(*mask.learned(mode), both);
    }
    mask.edit_areas(&edit(&[(Removed, place)]));
    for mode in MODES {
        assert_eq!(*mask.learned(mode), other, "at once");
        assert_eq!(mask.usual_size(mode, Cell::new(5, 5).unwrap()), None);
    }
    // It moves in every hour of this block and of the 41 after it.
    for number in 1..=42 {
        for _ in 0..7 {
            for _ in 0..3 {
                let end = slot(&mut mask, Mode::Day, &place);
                assert_eq!((end.hit_cells, end.hour_cells), (0, 0));
                assert_eq!(end.untrained, Some(Untrained::Removed));
                assert!(!end.should_save && !end.should_save_areas);
            }
            mask.history.slot = 11;
            let _ = slot(&mut mask, Mode::Day, &other);
        }
        assert_eq!(*mask.areas().cells(Removed), place, "block {number}");
        assert_eq!(end_block(&mut mask).should_save_areas, number == 42);
        assert_eq!(*mask.learned(Mode::Day), other);
    }
    assert!(mask.areas().cells(Removed).is_empty());
    let news: Vec<_> = teach(&mut mask, Mode::Day, &place)
        .iter()
        .map(|end| end.newly_learned)
        .collect();
    let first = news.iter().position(|new| !new.is_empty());
    assert_eq!(
        first,
        Some(20),
        "with the last of the 24 slots it needs from zero on"
    );
    assert_eq!(*mask.learned(Mode::Day), both);
}

/// The mark is taken away again at once.
#[test]
fn what_was_removed_is_not_back_when_the_mark_goes() {
    let place = block(5, 5, 4, 4);
    let mut mask = MotionMask::new();
    let _ = teach(&mut mask, Mode::Day, &place);
    mask.edit_areas(&edit(&[(Removed, place)]));
    mask.edit_areas(&edit(&[(Added, place)]));
    let cell = Cell::new(5, 5).unwrap();
    assert_eq!(mask.usual_size(Mode::Day, cell), Some(8.0), "never hit");
    mask.edit_areas(&edit(&[]));
    assert_eq!(mask.usual_size(Mode::Day, cell), None, "not added");
    for _ in 0..3 {
        let end = slot(&mut mask, Mode::Day, &place);
        assert!(end.newly_learned.is_empty(), "its old hours do not count");
    }
}

#[test]
fn a_slot_that_also_hits_elsewhere_or_is_mixed_names_its_own_cause() {
    let (place, other) = (block(5, 5, 2, 2), block(20, 5, 2, 2));
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Removed, place)]));
    let end = slot(&mut mask, Mode::Day, &union(&[place, other]));
    assert_eq!((end.hit_cells, end.untrained), (4, None));
    assert_eq!(
        slot(&mut mask, Mode::Day, &QUIET).untrained,
        Some(Untrained::TooLittleMotion)
    );
    let finished = Finished {
        hits: hit(&place, 9),
        is_crowded: false,
        blocked: None,
    };
    let end = mask.learn(Mode::Day, &finished, true);
    assert_eq!(end.untrained, Some(Untrained::ModeChange));
}

#[test]
fn a_locked_area_goes_on_learning_and_is_ignored_when_it_is_unlocked() {
    let place = block(5, 5, 2, 2);
    let around = block(3, 3, 6, 6);
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Locked, around)]));
    let _ = teach(&mut mask, Mode::Day, &place);
    assert_eq!(*mask.learned(Mode::Day), place);
    assert!(mask.area(Mode::Day).is_empty());
    assert!(mask.new_cells(Mode::Day).is_empty(), "nothing to tell");
    mask.edit_areas(&edit(&[]));
    assert_eq!(mask.area(Mode::Day), block(4, 4, 4, 4));
    assert_eq!(mask.new_cells(Mode::Day), place, "now there is");
}

/// The learned cell itself is locked, but its neighbours are ignored.
#[test]
fn a_new_cell_is_told_when_only_its_neighbours_are_ignored() {
    let place = block(5, 5, 1, 1);
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Locked, place)]));
    let _ = teach(&mut mask, Mode::Day, &place);
    assert_eq!(mask.new_cells(Mode::Day), place);
    let removed = block(4, 4, 3, 3).difference(&place);
    mask.edit_areas(&edit(&[(Locked, place), (Removed, removed)]));
    assert!(mask.new_cells(Mode::Day).is_empty());
}

#[test]
fn new_cells_are_told_until_they_are_seen_forgotten_or_removed() {
    let (left, right) = (block(5, 5, 2, 2), block(20, 5, 2, 2));
    let mut mask = MotionMask::new();
    let ends = teach(&mut mask, Mode::Infrared, &union(&[left, right]));
    let saves = ends.iter().filter(|end| end.should_save_areas);
    assert_eq!(saves.count(), 1, "in the slot that learned them");
    assert!(mask.new_cells(Mode::Day).is_empty());
    assert_eq!(mask.new_cells(Mode::Infrared), union(&[left, right]));
    assert_eq!(mask.areas().revision(), 0, "no edit");

    assert!(!mask.see(Mode::Day, &left), "another mode");
    assert!(mask.see(Mode::Infrared, &left));
    assert!(!mask.see(Mode::Infrared, &left), "nothing changes");
    assert_eq!(mask.new_cells(Mode::Infrared), right);
    assert_eq!(mask.areas().revision(), 0, "no edit either");

    let mut removed = mask.clone();
    removed.edit_areas(&edit(&[(Removed, right)]));
    removed.edit_areas(&edit(&[]));
    assert!(removed.new_cells(Mode::Infrared).is_empty());

    let ends: Vec<_> = (0..95).map(|_| end_block(&mut mask)).collect();
    assert!(mask.learned(Mode::Infrared).is_empty());
    assert!(mask.new_cells(Mode::Infrared).is_empty());
    assert_eq!(ends.iter().filter(|end| end.should_save_areas).count(), 1);
}

/// A crash after the areas were stored and before what is learned was.
#[test]
fn restored_areas_are_applied_to_an_older_mask() {
    let (place, other) = (block(5, 5, 2, 2), block(20, 5, 2, 2));
    let mut mask = MotionMask::new();
    let _ = teach(&mut mask, Mode::Day, &union(&[place, other]));
    let learned = mask.to_bytes();
    mask.edit_areas(&edit(&[(Removed, place)]));
    let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();

    let mut restored = MotionMask::from_bytes(&learned).unwrap();
    assert!(!restored.restore_areas(areas.clone()), "nothing to store");
    assert_eq!(*restored.areas(), areas);
    assert_eq!(*restored.learned(Mode::Day), other);
    assert_eq!(restored.new_cells(Mode::Day), other);

    let mut lost = MotionMask::new();
    assert!(lost.restore_areas(areas), "another date, no new cells");
    assert!(lost.new_cells(Mode::Day).is_empty());
    for _ in 0..42 {
        assert_eq!(*lost.areas().cells(Removed), place);
        let _ = end_block(&mut lost);
    }
    assert!(lost.areas().cells(Removed).is_empty());
}

/// The size is measured from the first slot on, long before the cells are learned.
#[test]
fn an_added_area_has_its_measured_size_as_soon_as_it_was_hit() {
    let added = block(5, 10, 5, 4); // 20 cells; the cloth moves in 12 of them
    let mut player = Player::new(MotionMask::new());
    player.mask.edit_areas(&edit(&[(Added, added)]));
    let (hit, quiet) = (Cell::new(6, 11).unwrap(), Cell::new(9, 13).unwrap());
    let sizes =
        |mask: &MotionMask| [hit, quiet].map(|cell| MODES.map(|mode| mask.usual_size(mode, cell)));
    assert_eq!(sizes(&player.mask), [[Some(10.0); 2]; 2]);
    let _ = player.play(Mode::Day, &windy(5.0));
    assert!(player.mask.learned(Mode::Day).is_empty());
    // The cell that was not hit expects no more than the largest that was measured.
    let expected = [[Some(9.0), Some(10.0)]; 2];
    assert_eq!(sizes(&player.mask), expected);
}

/// The mask as it was before there were areas (#818), beside the one of today.
#[test]
fn without_areas_everything_is_as_it_was_before() {
    let sway = |column| {
        play(
            1,
            &[0, 200, 400, 600, 800].map(|at| (at, cloth(column, 40))),
        )
    };
    let mut frames = windy(5.0);
    frames.extend(sway(20.0));
    frames.extend(windy(12.0));
    let mut player = Player::new(mask_of(&block(4, 10, 9, 3), 7));
    let mut before = player.mask.history.clone();
    let mut ends = player.play(Mode::Day, &frames).into_iter();
    for hits in hits(&frames) {
        let hit_cells = hits.as_flattened().iter().filter(|peak| **peak > 0);
        let hit_cells = u32::try_from(hit_cells.count()).unwrap();
        assert!(hit_cells > 0);
        let learned = before.train(Mode::Day, &hits);
        let is_hour_end = before.next_slot(&CellSet::EMPTY);
        let end = ends.next().unwrap();
        assert_eq!((end.newly_learned, end.hit_cells), (learned, hit_cells));
        assert_eq!((end.is_hour_end, end.untrained), (is_hour_end, None));
    }
    assert_eq!(player.mask.history, before);
    for seed in 0..20 {
        let mut dice = Dice::new(seed);
        let mut slots = [all_hit(0); 2];
        for peak in slots.iter_mut().flat_map(|s| s.as_flattened_mut()) {
            if random(&mut dice) < 0.1 {
                *peak = u8::try_from(dice.roll(24) + 1).unwrap();
            }
        }
        let mask = mask_from(&slots, &SEVEN_HOURS, 6);
        assert!(!mask.learned(Mode::Day).is_empty());
        for mode in MODES {
            let was = mask.history.mode(mode);
            assert_eq!(mask.area(mode), was.learned.grown());
            for (cell, history) in Cell::all().zip(&was.cells) {
                let size = f32::from(history.size) / 256.0;
                let size = was.learned.contains(cell).then_some(size);
                assert_eq!(mask.usual_size(mode, cell), size);
            }
        }
    }
}

#[test]
fn a_locked_cell_has_no_usual_size() {
    let mut mask = mask_of(&block(4, 4, 2, 1), 9);
    mask.edit_areas(&edit(&[(Locked, block(4, 4, 1, 1))]));
    let size = |column| mask.usual_size(Mode::Day, Cell::new(column, 4).unwrap());
    assert_eq!([size(4), size(5)], [None, Some(9.0)]);
}

/// What is stored first is what the mask then has, and asking changes nothing.
#[test]
fn edited_areas_are_those_of_the_mask_after_the_edit() {
    let (left, right) = (block(5, 5, 2, 2), block(20, 5, 2, 2));
    let mut mask = MotionMask::new();
    let _ = teach(&mut mask, Mode::Infrared, &union(&[left, right]));
    let first = edit(&[(Removed, left), (Added, block(10, 10, 3, 3))]);
    let (before, history) = (mask.areas().clone(), mask.history.clone());
    let edited = mask.edited_areas(&first);
    assert_eq!(edited.revision(), 1);
    assert_eq!(edited.new_cells(Mode::Infrared), right);
    assert_eq!((mask.areas(), &mask.history), (&before, &history));
    mask.edit_areas(&first);
    assert_eq!(*mask.areas(), edited);

    // A block that ends in between only dates the removal one later.
    let second = edit(&[(Removed, right)]);
    let stored = mask.edited_areas(&second);
    let _ = end_block(&mut mask);
    mask.edit_areas(&second);
    assert_ne!(*mask.areas(), stored);
    assert_eq!(mask.areas().cells(Removed), stored.cells(Removed));
    assert_eq!(mask.areas().revision(), stored.revision());
}

/// The write of the new cells is lost, or another one with other marks is stored instead.
#[test]
fn cells_that_became_new_are_still_new_when_the_areas_are_read_again() {
    let (left, right) = (block(5, 5, 2, 2), block(20, 5, 2, 2));
    for mode in MODES {
        let mut mask = MotionMask::new();
        let old = mask.areas().clone();
        let _ = teach(&mut mask, mode, &union(&[left, right]));
        let now = mask.areas().clone();
        assert!(!mask.reread_areas(now.clone()), "nothing to store");
        assert_eq!(*mask.areas(), now);

        let mut same = mask.clone();
        assert!(same.reread_areas(old.clone()), "they have to be stored");
        assert_eq!(same.new_cells(mode), union(&[left, right]));

        let removed = {
            let mut other = MotionMask::new();
            other.edit_areas(&edit(&[(Removed, left)]));
            other.areas().clone()
        };
        assert!(mask.reread_areas(removed));
        assert_eq!(mask.new_cells(mode), right, "only what is still learned");
        assert_eq!(*mask.learned(mode), right);
        assert_eq!(mask.areas().revision(), 1);
    }
}

pub(super) fn restarted(mask: &MotionMask) -> MotionMask {
    let mut back = MotionMask::from_bytes(&mask.to_bytes()).unwrap();
    let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
    assert!(!back.restore_areas(areas), "nothing changed");
    back
}

/// It is less than the default of 10, so it also stays after 90 blocks without a hit.
#[test]
fn a_measured_size_below_the_default_stays_until_the_area_is_removed() {
    let place = block(5, 10, 5, 4);
    let cell = Cell::new(6, 11).unwrap();
    let size = |mask: &MotionMask| MODES.map(|mode| mask.usual_size(mode, cell));
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Added, place)]));
    for mode in MODES {
        let _ = slot(&mut mask, mode, &place);
    }
    for number in 0..100 {
        let _ = end_block(&mut mask);
        assert_eq!(size(&mask), [Some(9.0); 2], "block {number}");
        assert_eq!(size(&restarted(&mask)), [Some(9.0); 2], "block {number}");
    }
    let mut other = mask.clone();
    other.edit_areas(&edit(&[(Removed, place)]));
    other.edit_areas(&edit(&[(Added, place)]));
    assert_eq!(size(&other), [Some(10.0); 2], "removed");
    // Without the mark it ages like any other cell.
    mask.edit_areas(&edit(&[]));
    let _ = end_block(&mut mask);
    mask.edit_areas(&edit(&[(Added, place)]));
    assert_eq!(size(&mask), [Some(10.0); 2], "not added for a while");
}

#[test]
fn one_hit_ends_the_default_size_of_the_whole_connected_area_in_its_mode() {
    let (place, other) = (block(2, 2, 10, 4), block(20, 2, 10, 4)); // 40 cells each
    let (near, far, apart) = (block(2, 2, 1, 1), (11, 5), (20, 2));
    let at = |(column, row)| Cell::new(column, row).unwrap();
    // The size of the hit, and what the cells that were not hit expect then.
    for (hit_size, expected) in [
        (1, 3.0),
        (3, 3.0),
        (4, 4.0),
        (19, 19.0),
        (20, 20.0),
        (24, 20.0),
    ] {
        let mut mask = MotionMask::new();
        mask.edit_areas(&edit(&[(Added, union(&[place, other]))]));
        let finished = Finished {
            hits: hit(&near, hit_size),
            is_crowded: false,
            blocked: None,
        };
        let _ = mask.learn(Mode::Day, &finished, false);
        for mask in [&mask, &restarted(&mask)] {
            let size = |mode, place| mask.usual_size(mode, at(place)).unwrap();
            let sizes = [
                size(Mode::Day, (2, 2)),
                size(Mode::Day, far),
                size(Mode::Day, apart),
                size(Mode::Infrared, far),
            ];
            assert_eq!(sizes, [f32::from(hit_size), expected, 20.0, 20.0]);
        }
        // Joined by an edit, both are one area of 88 cells.
        let bridge = block(12, 2, 8, 1);
        mask.edit_areas(&edit(&[(Added, union(&[place, bridge, other]))]));
        let joined = f32::from(hit_size).max(3.0);
        assert_eq!(mask.usual_size(Mode::Day, at(apart)), Some(joined));
        assert_eq!(mask.usual_size(Mode::Infrared, at(apart)), Some(44.0));
        // And apart again, only one of them was hit.
        mask.edit_areas(&edit(&[(Added, union(&[place, other]))]));
        assert_eq!(mask.usual_size(Mode::Day, at(apart)), Some(20.0));
    }
}

/// How a cell aged before there were areas (#818), written down once more. Beside it is an
/// added area.
#[test]
fn cells_that_are_not_added_age_as_before() {
    let added = block(20, 0, 12, 24);
    let mut dice = Dice::new(830);
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(Added, added)]));
    let (mut kept, mut cleared) = (0, 0);
    for _ in 0..100 {
        for _ in 0..4 {
            let mut hits = all_hit(0);
            for peak in hits.as_flattened_mut() {
                *peak = if random(&mut dice) < 0.02 { 7 } else { 0 };
            }
            let finished = Finished {
                hits,
                is_crowded: false,
                blocked: None,
            };
            let _ = mask.learn(Mode::Day, &finished, false);
        }
        let before = mask.history.day.cells.clone();
        let _ = end_block(&mut mask);
        for ((cell, now), was) in Cell::all().zip(&mask.history.day.cells).zip(&before) {
            let mut expected = *was;
            expected.hours.rotate_right(1);
            (expected.hours[0], expected.slots) = (0, 0);
            expected.idle += 1;
            expected.since_hit = 91.min(expected.since_hit + 1);
            let (since_hit, smaller) = (expected.since_hit, expected.smaller);
            if expected.idle > 90 {
                expected = CellHistory::EMPTY;
                if added.contains(cell) {
                    (expected.size, expected.since_hit) = (was.size, since_hit);
                    expected.smaller = smaller;
                    kept += u32::from(was.size > 0);
                } else {
                    cleared += u32::from(was.size > 0);
                }
            }
            assert_eq!(*now, expected, "{cell:?}");
        }
    }
    assert!(kept > 100 && cleared > 100, "{kept} {cleared}");
}

#[derive(Debug, Clone)]
enum Change {
    /// Rectangles of locked, removed and added cells; the first mark of a cell counts.
    Edit([CellSet; 3]),
    Teach(bool, CellSet),
    Pass(u32),
    Restart,
    /// What was learned is damaged.
    Lose,
    See(CellSet),
}

fn rectangle() -> impl Strategy<Value = CellSet> {
    (0_u8..28, 0_u8..20, 0_u8..12, 0_u8..10).prop_map(|(c, r, w, h)| block(c, r, w, h))
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        3 => [rectangle(), rectangle(), rectangle()].prop_map(Change::Edit),
        3 => (any::<bool>(), rectangle()).prop_map(|(is_day, cells)| Change::Teach(is_day, cells)),
        2 => (1_u32..50).prop_map(Change::Pass),
        1 => Just(Change::Restart),
        1 => Just(Change::Lose),
        1 => rectangle().prop_map(Change::See),
    ]
}

/// The marks as they should be, kept in the simplest way.
#[derive(Default)]
struct Model {
    added: CellSet,
    locked: CellSet,
    removed: BTreeMap<Cell, u32>,
}

impl Model {
    fn change(&mut self, mask: &mut MotionMask, change: &Change) {
        match change {
            Change::Edit([locked, removed, added]) => {
                let removed = removed.difference(locked);
                let added = added.difference(locked).difference(&removed);
                (self.added, self.locked) = (added, *locked);
                let before = std::mem::take(&mut self.removed);
                let now = mask.history.block;
                let date = |cell: &Cell| before.get(cell).copied().unwrap_or(now);
                self.removed = removed.iter().map(|cell| (cell, date(&cell))).collect();
                mask.edit_areas(&edit(&[
                    (Locked, *locked),
                    (Removed, removed),
                    (Added, added),
                ]));
            }
            Change::Teach(is_day, cells) => {
                let _ = teach(mask, MODES[usize::from(!is_day)], cells);
            }
            Change::Pass(blocks) => {
                for _ in 0..*blocks {
                    let _ = end_block(mask);
                }
            }
            Change::Restart | Change::Lose => {
                let areas = UserAreas::from_bytes(&mask.areas.to_bytes()).unwrap();
                *mask = match change {
                    Change::Lose => MotionMask::new(),
                    _ => MotionMask::from_bytes(&mask.to_bytes()).unwrap(),
                };
                let _ = mask.restore_areas(areas);
                for date in self.removed.values_mut() {
                    *date = mask.history.block.min(*date);
                }
            }
            Change::See(cells) => {
                let _ = mask.see(Mode::Day, cells);
            }
        }
        let now = mask.history.block;
        self.removed.retain(|_, date| now - *date < 42);
    }
}

#[test]
fn a_locked_cell_is_never_in_the_effective_mask_whatever_the_order_of_changes() {
    let config = ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(18)
    };
    // How often a lock and a removal really kept something out.
    let kept_out = [const { std::cell::Cell::new(0) }; 2];
    let changes = proptest::collection::vec(change(), 0..10);
    let result = TestRunner::new(config).run(&changes, |changes| {
        let (mut mask, mut model) = (MotionMask::new(), Model::default());
        // Each case begins with marks on a learned place.
        let start = [
            Change::Teach(true, block(8, 8, 6, 6)),
            Change::Edit([block(8, 8, 3, 3), block(11, 8, 3, 3), QUIET]),
        ];
        for change in start.iter().chain(&changes) {
            model.change(&mut mask, change);
            let removed: CellSet = model.removed.keys().copied().collect();
            prop_assert_eq!(mask.areas.cells(Removed), &removed);
            for mode in MODES {
                let area = mask.area(mode);
                prop_assert!(!area.intersects(&model.locked));
                let learned = mask.learned(mode);
                prop_assert!(!learned.intersects(&removed));
                let ignored = union(&[*learned, model.added]);
                let never = union(&[model.locked, removed]);
                prop_assert_eq!(area, expected_area(&ignored, &never));
                let new = mask.new_cells(mode);
                prop_assert!(new.difference(learned).is_empty());
                for (count, marked) in kept_out.iter().zip([model.locked, removed]) {
                    count.set(count.get() + u32::from(ignored.grown().intersects(&marked)));
                }
            }
        }
        Ok(())
    });
    assert!(result.is_ok(), "{result:?}");
    assert!(
        kept_out.iter().all(|count| count.get() > 10),
        "{kept_out:?}"
    );
}
