//! Learning and forgetting over days, and what must not count as time.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, LightStep, StepCause};
use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::super::scene::block;
use super::MotionMask;
use super::history::History;
use super::scenes::*;
use super::slot::Hits;

fn hit(cells: &CellSet, peak: u8) -> Hits {
    let mut hits = all_hit(0);
    for (hit, cell) in hits.as_flattened_mut().iter_mut().zip(Cell::all()) {
        *hit = if cells.contains(cell) { peak } else { 0 };
    }
    hits
}

const PLACE: fn() -> CellSet = || block(5, 10, 3, 3);

fn is_learned(hours: &[u32], per_hour: u8) -> bool {
    !learned_from(&[hit(&PLACE(), 9)], hours, per_hour).is_empty()
}

fn days(count: u32, hours: &std::ops::Range<u32>) -> Vec<u32> {
    let days = 0..count;
    days.flat_map(|day| hours.clone().map(move |hour| day * 24 + hour))
        .collect()
}

#[test]
fn a_place_is_learned_from_6_hours_at_least_3_blocks_apart() {
    for (name, hours, per_hour, expected) in [
        ("5 hours on two days", vec![0, 1, 2, 24, 25], 3, false),
        ("6 hours on two days", vec![0, 1, 2, 23, 24, 25], 3, true),
        (
            "6 hours, 2 slots in each",
            vec![0, 1, 2, 24, 25, 26],
            2,
            false,
        ),
        ("16 hours in a row", (7..23).collect(), 12, false),
        ("two blocks apart", (0..24).collect(), 12, false),
        ("three blocks apart", (0..25).collect(), 3, true),
        ("bursts: 2 hours a day", days(3, &(18..20)), 3, true),
        ("bursts: 2 hours on 2 days", days(2, &(18..20)), 12, false),
        (
            "one hour every 3 days",
            (0..6).map(|n| n * 72).collect(),
            3,
            false,
        ),
        (
            "one hour every 2.5 days",
            (0..6).map(|n| n * 60).collect(),
            3,
            true,
        ),
        ("one slot of every hour", (0..90).collect(), 1, false),
    ] {
        assert_eq!(is_learned(&hours, per_hour), expected, "{name}");
    }
}

#[test]
fn the_counts_reach_back_42_blocks() {
    // The sixth hour comes in block 41 or 42; the first ones were in block 0.
    let with_last = |hour| [0, 1, 2, 3, 4, hour];
    assert!(is_learned(&with_last(41 * 8 + 7), 3));
    assert!(!is_learned(&with_last(42 * 8), 3));
}

#[test]
fn exactly_the_third_slot_of_the_sixth_hour_teaches_a_place_once() {
    let mut history = History::new();
    let hits = hit(&PLACE(), 9);
    teach(
        &mut history,
        std::slice::from_ref(&hits),
        &[0, 1, 2, 3, 24],
        12,
    );
    assert!(history.train(Mode::Day, &hits).is_empty());
    history.next_slot(&CellSet::EMPTY);
    assert!(history.train(Mode::Day, &hits).is_empty());
    assert!(history.day.learned.is_empty());
    history.next_slot(&CellSet::EMPTY);
    assert_eq!(history.train(Mode::Day, &hits), PLACE());
    assert_eq!(history.day.learned, PLACE());
    // More hours are no news.
    teach(&mut history, std::slice::from_ref(&hits), &[0, 1, 2], 12);
    let mut news = CellSet::EMPTY;
    for _ in 0..12 {
        news.add(&history.train(Mode::Day, &hits));
        history.next_slot(&CellSet::EMPTY);
    }
    assert!(news.is_empty());
}

fn pass_blocks(history: &mut History, blocks: u32) {
    for _ in 0..blocks * 8 * 12 {
        history.next_slot(&CellSet::EMPTY);
    }
}

/// Learned by day in block 3 and since then at the start of block 4.
fn learned() -> History {
    let mut history = History::new();
    teach(
        &mut history,
        &[hit(&PLACE(), 9)],
        &[0, 1, 2, 24, 25, 26, 31],
        3,
    );
    assert_eq!((history.block, history.hour, history.slot), (4, 0, 0));
    assert_eq!(history.day.learned, PLACE());
    history
}

#[test]
fn a_place_is_forgotten_after_90_whole_blocks_without_motion() {
    let mut history = learned();
    pass_blocks(&mut history, 89);
    // Wind elsewhere changes nothing.
    teach(
        &mut history,
        &[hit(&block(20, 5, 2, 2), 4)],
        &[0, 1, 2, 7],
        12,
    );
    assert_eq!(history.block, 94);
    assert_eq!(history.day.learned, CellSet::EMPTY);

    let mut history = learned();
    pass_blocks(&mut history, 89);
    for _ in 0..8 * 12 - 1 {
        history.next_slot(&CellSet::EMPTY);
    }
    assert_eq!(history.day.learned, PLACE(), "until the 90th block is over");
    history.next_slot(&CellSet::EMPTY);
    assert!(history.day.learned.is_empty());
    assert_eq!(history, {
        let mut new = History::new();
        new.block = 94;
        new
    });
}

#[test]
fn one_hour_with_motion_keeps_a_place_for_90_more_blocks() {
    let mut history = learned();
    pass_blocks(&mut history, 89);
    teach(&mut history, &[hit(&PLACE(), 9)], &[7], 3);
    pass_blocks(&mut history, 89);
    assert_eq!(history.day.learned, PLACE());
    // Two slots are no hour with motion.
    teach(&mut history, &[hit(&PLACE(), 9)], &[7], 2);
    assert!(history.day.learned.is_empty());
}

#[test]
fn day_and_infrared_are_learned_apart_and_age_together() {
    let mut history = learned();
    let elsewhere = hit(&block(20, 5, 2, 2), 4);
    for hour in 0..32_u32 {
        for slot in 0..12 {
            if slot < 3 && !(3..=24).contains(&hour) {
                history.train(Mode::Infrared, &elsewhere);
            }
            history.next_slot(&CellSet::EMPTY);
        }
    }
    assert_eq!(history.day.learned, PLACE());
    assert_eq!(history.infrared.learned, block(20, 5, 2, 2));
    // Blocks count for both, whatever the mode is in them.
    pass_blocks(&mut history, 86);
    assert!(history.day.learned.is_empty());
    assert_eq!(history.infrared.learned, block(20, 5, 2, 2));
}

#[test]
fn the_usual_size_follows_a_larger_one_at_once_and_a_smaller_one_slowly() {
    let mut history = learned();
    let cell = Cell::new(5, 10).unwrap();
    let mut size = |peak| {
        history.train(Mode::Day, &hit(&PLACE(), peak));
        let mask = MotionMask::with_history(history.clone());
        mask.usual_size(Mode::Day, cell).unwrap()
    };
    let near = |a: f32, b: f32| (a - b).abs() < 0.02;
    assert!(near(size(9), 9.0));
    assert!(near(size(20), 20.0));
    assert!(near(size(10), 19.0));
    assert!(near(size(10), 18.1));
    let mask = MotionMask::with_history(history);
    assert_eq!(mask.usual_size(Mode::Infrared, cell), None);
    assert_eq!(mask.usual_size(Mode::Day, Cell::new(4, 10).unwrap()), None);
}

#[test]
fn the_area_is_grown_by_one_cell_inside_the_picture() {
    let mut history = History::new();
    let corner = block(30, 22, 2, 2);
    teach(&mut history, &[hit(&corner, 4)], &[0, 1, 2, 24, 25, 26], 3);
    let mask = MotionMask::with_history(history);
    assert_eq!(*mask.learned(Mode::Day), corner);
    assert_eq!(mask.area(Mode::Day), block(29, 21, 3, 3));
    assert!(mask.area(Mode::Infrared).is_empty());
}

/// How many slots of the running hour hit the place in each mode.
fn slots(mask: &MotionMask) -> [u8; 2] {
    let at = 10 * 32 + 6;
    [Mode::Day, Mode::Infrared].map(|mode| mask.history.mode(mode).cells[at].slots)
}

fn skip_to_hour(mask: &mut MotionMask, hour: u32) {
    while mask.history.block * 8 + u32::from(mask.history.hour) < hour {
        mask.history.next_slot(&CellSet::EMPTY);
    }
}

#[test]
fn reports_of_two_windy_days_teach_the_cloth_and_say_so_once() {
    let mut player = Player::new(MotionMask::new());
    let mut news = Vec::new();
    for hour in [0, 1, 2, 24, 25, 26] {
        skip_to_hour(&mut player.mask, hour);
        for _ in 0..3 {
            let ends = player.play(Mode::Day, &windy(5.0));
            assert_eq!(ends.len(), 1);
            assert!(ends[0].should_save && ends[0].mode == Mode::Day);
            news.push(ends[0].newly_learned);
        }
    }
    let cloth = block(5, 10, 4, 3);
    assert_eq!(news.pop(), Some(cloth));
    assert!(news.iter().all(CellSet::is_empty));
    assert_eq!(*player.mask.learned(Mode::Day), cloth);
    let cell = Cell::new(6, 11).unwrap();
    assert_eq!(player.mask.usual_size(Mode::Day, cell), Some(9.0));
    assert!(is_hidden(player.mask.learned(Mode::Day), &windy(5.0)));
}

#[test]
fn a_quiet_slot_is_worth_saving_only_at_the_end_of_an_hour() {
    let mut player = Player::new(MotionMask::new());
    let ends = player.play(Mode::Day, &play(12, &[]));
    let saves: Vec<bool> = ends.iter().map(|end| end.should_save).collect();
    assert_eq!(saves.iter().filter(|save| **save).count(), 1);
    assert_eq!(saves.last(), Some(&true));
    assert_eq!(saves.len(), 12);
}

#[test]
fn a_slot_with_a_mode_change_trains_neither_mask() {
    let changes: [(&str, Option<Activity<'_>>); 3] = [
        (
            "light step",
            Some(Activity::LightStep(LightStep {
                cause: StepCause::ModeChange,
                changed: CellSet::EMPTY,
            })),
        ),
        ("in a warm-up or over a gap", Some(Activity::WarmingUp)),
        ("only another mode in a valid frame", None),
    ];
    for (name, activity) in changes {
        for at in [1, 700, 1499] {
            let mut player = Player::new(MotionMask::new());
            let wind = windy(5.0);
            player.play(Mode::Day, &wind[..at]);
            if let Some(activity) = activity {
                player.show_nothing(Mode::Infrared, activity);
            }
            let end = player.play(Mode::Infrared, &wind[at..]);
            assert_eq!(end.len(), 1);
            assert!(!end[0].should_save, "{name} at {at}");
            assert_eq!(slots(&player.mask), [0, 0], "{name} at {at}");
            assert_eq!(player.mask.history.slot, 1, "the time passes all the same");
            player.play(Mode::Infrared, &wind);
            assert_eq!(slots(&player.mask), [0, 1], "{name} at {at}: the next slot");
        }
    }
}

#[test]
fn a_mode_that_changes_there_and_back_still_spoils_the_slot() {
    let mut player = Player::new(MotionMask::new());
    player.play(Mode::Day, &windy(5.0)[..750]);
    player.show_nothing(Mode::Infrared, Activity::WarmingUp);
    player.show_nothing(Mode::Day, Activity::WarmingUp);
    player.play(Mode::Day, &windy(5.0)[750..]);
    assert_eq!(slots(&player.mask), [0, 0]);
}

#[test]
fn a_light_step_or_warm_up_is_no_analysed_time() {
    let step = Activity::LightStep(LightStep {
        cause: StepCause::Brightness,
        changed: CellSet::EMPTY,
    });
    for activity in [Activity::WarmingUp, step] {
        let mut player = Player::new(MotionMask::new());
        let wind = windy(5.0);
        player.play(Mode::Day, &wind[..700]);
        for _ in 0..5000 {
            assert_eq!(player.show_nothing(Mode::Day, activity), None);
        }
        assert_eq!(player.play(Mode::Day, &wind[700..1499]), []);
        assert_eq!(player.play(Mode::Day, &wind[1499..]).len(), 1);
        assert_eq!(slots(&player.mask), [1, 0], "the slot goes on after it");
    }
}

#[test]
fn frames_that_settle_do_not_train_but_still_show_a_crossing() {
    let mut player = Player::new(MotionMask::new());
    for cells in windy(5.0) {
        player.show(Mode::Day, cells, true);
    }
    assert_eq!(slots(&player.mask), [0, 0]);
    assert_eq!(player.mask.history.slot, 1, "they are analysed time");

    let crossing = clip(40, |k| area(k / 2.0, 11.0, 2, 4));
    for (at, cells) in both(&windy(5.0), &play(1, &[(1300, crossing)]))
        .iter()
        .enumerate()
    {
        player.show(Mode::Day, *cells, (1300..1340).contains(&at));
    }
    assert_eq!(slots(&player.mask), [0, 0]);
}

#[test]
fn a_restart_loses_the_running_slot_and_nothing_else() {
    let mut player = Player::new(MotionMask::with_history(learned()));
    player.play(Mode::Day, &windy(5.0));
    let stored = player.mask.to_bytes();
    player.play(Mode::Day, &windy(5.0)[..1400]);
    assert_eq!(player.mask.to_bytes(), stored);

    let mut player = Player::new(MotionMask::from_bytes(&stored).unwrap());
    assert_eq!(*player.mask.learned(Mode::Day), PLACE());
    assert_eq!(slots(&player.mask), [1, 0]);
    // Restarts alone, however many, do not pass time or teach.
    for _ in 0..20 {
        player = Player::new(MotionMask::from_bytes(&player.mask.to_bytes()).unwrap());
        player.play(Mode::Day, &windy(5.0)[..1499]);
    }
    assert_eq!(player.mask.to_bytes(), stored);
    player.play(Mode::Day, &windy(5.0)[1499..]);
    assert_eq!(slots(&player.mask), [2, 0]);
}

#[test]
fn a_new_analyser_or_a_missing_report_starts_the_slot_again() {
    for next in [0, 1000, 1399, 1401] {
        let mut player = Player::new(MotionMask::new());
        player.play(Mode::Day, &windy(5.0)[..1400]);
        assert_eq!(player.next, 1400);
        let mut other = Player::new(player.mask);
        other.next = next;
        assert!(
            other.play(Mode::Day, &windy(5.0)[..1499]).is_empty(),
            "{next}"
        );
        assert_eq!(slots(&other.mask), [0, 0]);
        assert_eq!(other.play(Mode::Day, &windy(5.0)[1499..]).len(), 1);
        assert_eq!(slots(&other.mask), [1, 0]);
    }
}

#[test]
fn a_slot_has_1500_frames_and_windows_of_50() {
    let mut player = Player::new(MotionMask::new());
    assert_eq!(player.play(Mode::Day, &vec![QUIET; 1499]), []);
    assert_eq!(player.play(Mode::Day, &[QUIET]).len(), 1);
    // Two windows are sure. A third gust of 3 frames counts for one more, or
    // for two when it lies over a border.
    for (first, expected) in [(47, 0), (48, 1), (49, 1), (50, 0)] {
        let mut player = Player::new(MotionMask::new());
        let gusts = [first, 320, 420].map(|first| (first, vec![PLACE(); 3]));
        player.play(Mode::Day, &play(1, &gusts));
        assert_eq!(slots(&player.mask), [expected, 0], "from frame {first}");
    }
}

#[test]
fn nothing_of_the_old_slot_is_left_after_a_new_analyser() {
    let gust = |first: usize| (first, vec![PLACE(); 5]);
    let gusts = |firsts: &[usize]| play(1, &firsts.iter().map(|f| gust(*f)).collect::<Vec<_>>());
    let walker = clip(40, |k| area(k / 2.0, 10.0, 2, 4));
    let even = |cell: &Cell| (cell.column() | cell.row()).is_multiple_of(2);
    let crowd = [0, 100].map(|skip| Cell::all().filter(even).skip(skip).take(100).collect());
    for (name, before, after, expected) in [
        ("a walker", walker, gusts(&[0, 100, 200, 300]), 1),
        (
            "3 windows",
            gusts(&[0, 100, 200])[..300].to_vec(),
            gusts(&[400]),
            0,
        ),
        ("a crowd", crowd.to_vec(), gusts(&[0, 100, 200, 300]), 1),
    ] {
        let mut old = Player::new(MotionMask::new());
        old.play(Mode::Day, &before);
        let mut new = Player::new(old.mask);
        assert_eq!(new.play(Mode::Day, &after).len(), 1, "{name}");
        assert_eq!(slots(&new.mask), [expected, 0], "{name}");
    }
}

#[test]
fn a_mode_change_before_a_new_analyser_does_not_spoil_its_slot() {
    let mut old = Player::new(MotionMask::new());
    old.play(Mode::Day, &windy(5.0)[..10]);
    old.play(Mode::Infrared, &windy(5.0)[..10]);
    let mut new = Player::new(old.mask);
    new.play(Mode::Infrared, &windy(5.0));
    assert_eq!(slots(&new.mask), [0, 1]);
}
