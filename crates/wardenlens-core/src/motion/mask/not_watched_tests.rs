//! Cells that the user does not watch teach nothing, and keep what was known of them out of use.

use super::super::areas::AreaMark::{Added, NotWatched};
use super::super::scene::{block, union};
use super::areas_tests::{edit, end_block, slot, teach};
use super::scenes::{Clip, Player, QUIET, area, both, clip, hit_cells, play, windy};
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

/// A mask that does not watch `cells`.
fn without(cells: CellSet) -> MotionMask {
    let mut mask = MotionMask::new();
    mask.edit_areas(&edit(&[(NotWatched, cells)]));
    mask
}

/// What a slot with these frames hits.
fn hits_of(frames: &[CellSet], not_watched: CellSet) -> slot::Hits {
    let (mut tracker, mut slot) = (super::super::track::Tracker::new(), Slot::new());
    for (number, cells) in (0_u64..).zip(frames) {
        tracker.observe(number, cells);
        let frame =
            super::super::ValidFrame::for_test(*cells, false, tracker.blobs(), tracker.joined());
        let window = u16::try_from(number / 50).unwrap();
        slot.observe(number, &frame, window, &not_watched);
        slot.end_tracks(tracker.ended(), number);
    }
    slot.finish().hits
}

/// Cloth of 9 cells in columns 5 to 8, rows 10 to 12.
#[test]
fn only_the_watched_part_of_a_cloth_trains_and_with_its_own_size() {
    let peak = |hits: &slot::Hits, column: usize, row: usize| hits[row][column];
    let all = hits_of(&windy(5.0), QUIET);
    assert_eq!(hit_cells(&all), block(5, 10, 4, 3));
    assert_eq!(peak(&all, 6, 10), 9);
    let part = hits_of(&windy(5.0), block(0, 12, 32, 6));
    assert_eq!(hit_cells(&part), block(5, 10, 4, 2));
    assert_eq!(peak(&part, 6, 10), 6);
    let none = hits_of(&windy(5.0), block(5, 10, 4, 3));
    assert!(hit_cells(&none).is_empty());
}

/// 30 cells sway, which is no cloth, and 6 of them are watched. That something large passes or
/// stands there is still seen.
#[test]
fn what_is_too_large_to_train_stays_so_if_most_of_it_is_not_watched() {
    let swaying: Clip = clip(20, |k| area(5.0 + (k / 2.0).floor() % 2.0, 10.0, 3, 10));
    let gusts: Vec<_> = (0..8).map(|n| (n * 150, swaying.clone())).collect();
    let frames = play(1, &gusts);
    assert!(hit_cells(&hits_of(&frames, block(0, 12, 32, 8))).is_empty());
    // The same 6 cells alone are a cloth.
    let small: Clip = frames
        .iter()
        .map(|cells| cells.difference(&block(0, 12, 32, 8)))
        .collect();
    assert!(!hit_cells(&hits_of(&small, QUIET)).is_empty());
}

#[test]
fn a_slot_with_motion_only_there_teaches_nothing_in_either_mode() {
    for mode in MODES {
        let mut player = Player::new(without(block(4, 9, 7, 5)));
        let end = player.play(mode, &windy(5.0))[0];
        assert_eq!((end.hit_cells, end.hour_cells), (0, 0));
        assert_eq!(end.untrained, Some(Untrained::TooLittleMotion));
        assert_eq!(end.blocked, None);
        // A cloth elsewhere trains as always.
        let frames = both(&windy(5.0), &windy(20.0));
        assert_eq!(player.play(mode, &frames)[0].hit_cells, 12);
    }
}

/// The user draws the area when half of the slot is over.
#[test]
fn what_moved_there_before_in_the_same_slot_is_not_learned_either() {
    let (first, second) = (windy(5.0), windy(5.0));
    let mut player = Player::new(MotionMask::new());
    let _ = player.play(Mode::Day, &first[..750]);
    let cells = block(4, 9, 7, 5);
    player.mask.edit_areas(&edit(&[(NotWatched, cells)]));
    let end = player.play(Mode::Day, &second[750..])[0];
    assert_eq!(end.hit_cells, 0);
    let end = slot(&mut without(cells), Mode::Day, &block(5, 10, 3, 3));
    assert_eq!(end.untrained, Some(Untrained::TooLittleMotion));
}

/// What was learned before is not used, and not lost: it is there when the cells are watched
/// again. A restart changes nothing, nor do 60 blocks.
#[test]
fn the_cells_stay_over_time_and_a_restart_and_say_nothing_to_the_mask() {
    let place = block(10, 10, 2, 2);
    for mode in MODES {
        let mut mask = MotionMask::new();
        let _ = teach(&mut mask, mode, &place);
        assert_eq!(mask.area(mode), block(9, 9, 4, 4));
        assert_eq!(mask.new_cells(mode), place);
        mask.edit_areas(&edit(&[(NotWatched, place)]));
        let check = |mask: &MotionMask| {
            assert_eq!(*mask.areas().cells(NotWatched), place);
            assert!(mask.area(mode).is_empty());
            assert!(mask.new_cells(mode).is_empty(), "nothing to announce");
            let cell = Cell::new(10, 10).unwrap();
            assert_eq!(mask.usual_size(mode, cell), None);
        };
        check(&mask);
        let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
        let mut restarted = MotionMask::from_bytes(&mask.to_bytes()).unwrap();
        assert!(!restarted.restore_areas(areas.clone()));
        check(&restarted);
        // The learned mask was lost, and the learning begins anew.
        let mut anew = MotionMask::new();
        let _ = anew.restore_areas(areas);
        assert_eq!(*anew.areas().cells(NotWatched), place);
        for _ in 0..60 {
            let _ = end_block(&mut anew);
        }
        assert_eq!(*anew.areas().cells(NotWatched), place);
        restarted.edit_areas(&edit(&[]));
        assert_eq!(restarted.area(mode), block(9, 9, 4, 4));
    }
}

/// An added area beside it still ignores its border, but not the cells that are not watched.
#[test]
fn an_added_area_beside_it_reaches_only_to_it() {
    let mut mask = MotionMask::new();
    let (added, road) = (block(10, 10, 3, 3), block(0, 13, 32, 4));
    mask.edit_areas(&edit(&[(Added, added), (NotWatched, road)]));
    for mode in MODES {
        assert_eq!(mask.area(mode), block(9, 9, 5, 4));
    }
}

#[test]
fn the_progress_does_not_count_them() {
    let mut mask = MotionMask::new();
    let (road, plant) = (block(3, 20, 4, 1), block(10, 3, 2, 1));
    for _ in 0..3 {
        let _ = slot(&mut mask, Mode::Day, &union(&[road, plant]));
    }
    mask.history.slot = 11;
    let _ = slot(&mut mask, Mode::Day, &QUIET);
    assert_eq!(mask.progress().day.moved_cells, 6);
    mask.edit_areas(&edit(&[(NotWatched, road)]));
    assert_eq!(mask.progress().day.moved_cells, 2);
}
