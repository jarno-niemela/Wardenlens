//! Why a slot taught nothing. The expected cause comes from the scene, each made so
//! that only one rule can be the reason.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::grid::CellSet;
use super::super::picture::Mode;
use super::super::scene::{block, union};
use super::super::track::Tracker;
use super::super::{Activity, Report, ValidFrame};
use super::scenes::*;
use super::{Blocked, MotionMask, Passing, SlotEnd, Untrained};

/// Every slot of the frames, with the mode of each frame.
fn slots(frames: &[CellSet], mode: impl Fn(u64) -> Mode) -> Vec<SlotEnd> {
    numbered(frames, |n| n, mode)
}

/// The same for frames with other numbers than their places.
fn numbered(
    frames: &[CellSet],
    number: impl Fn(u64) -> u64,
    mode: impl Fn(u64) -> Mode,
) -> Vec<SlotEnd> {
    let (mut tracker, mut mask) = (Tracker::new(), MotionMask::new());
    let mut ends = Vec::new();
    for (number, cells) in (0_u64..).map(number).zip(frames) {
        tracker.observe(number, cells);
        let frame = ValidFrame::for_test(*cells, false, tracker.blobs(), tracker.joined());
        ends.extend(mask.observe(&Report {
            frame: number,
            mode: mode(number),
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: tracker.ended(),
            activity: Activity::Valid(frame),
        }));
    }
    ends
}

fn slot(clips: &[(usize, Clip)]) -> SlotEnd {
    let slots = slots(&play(1, clips), |_| Mode::Day);
    assert_eq!(slots.len(), 1);
    slots[0]
}

fn in_windows(times: usize, clip: &Clip) -> Vec<(usize, Clip)> {
    (0..times).map(|n| (n * 100, clip.clone())).collect()
}

/// `(untrained, hit cells, what blocked how many)`.
fn told(end: SlotEnd) -> (Option<Untrained>, u32, Option<(Passing, u32)>) {
    let blocked = end.blocked.map(|Blocked { by, cells }| (by, cells));
    (end.untrained, end.hit_cells, blocked)
}

const PLACE: fn() -> CellSet = || block(10, 10, 2, 2);

#[test]
fn a_slot_that_trains_has_no_cause() {
    let end = slot(&in_windows(4, &vec![PLACE(); 5]));
    assert_eq!(told(end), (None, 4, None));
}

#[test]
fn a_place_that_moved_in_3_windows_moved_too_little() {
    for clips in [vec![], in_windows(3, &vec![PLACE(); 5])] {
        let end = slot(&clips);
        assert_eq!(told(end), (Some(Untrained::TooLittleMotion), 0, None));
    }
    // So do insects: tracks of 2 frames never train, but nothing passed.
    let end = slot(&in_windows(8, &vec![PLACE(); 2]));
    assert_eq!(told(end), (Some(Untrained::TooLittleMotion), 0, None));
}

/// A track of 2 frames never trains, so a large one keeps nothing from training by its own cells. It crosses all the same.
#[test]
fn a_large_track_blocks_only_from_3_frames_on() {
    let large = |frames| vec![block(8, 8, 5, 5); frames];
    let end = slot(&in_windows(5, &large(2)));
    assert_eq!(told(end), (Some(Untrained::TooLittleMotion), 0, None));
    let by = Passing::Size;
    let end = slot(&in_windows(5, &large(3)));
    assert_eq!(told(end), (Some(Untrained::Passing(by)), 0, Some((by, 25))));
    // Cloth trains here, and drops of 2 frames cross it once.
    let mut clips = in_windows(5, &vec![PLACE(); 5]);
    clips.push((1000, large(2)));
    assert_eq!(
        told(slot(&clips)),
        (Some(Untrained::Passing(by)), 0, Some((by, 4)))
    );
}

/// The mode changed, so the slot teaches nothing whatever passed in it: nothing else is told as the cause.
#[test]
fn a_change_of_the_mode_is_the_only_cause() {
    let frames = play(1, &in_windows(5, &vec![block(8, 8, 5, 5); 5]));
    let mode = |n| if n < 700 { Mode::Day } else { Mode::Infrared };
    assert_eq!(
        told(slots(&frames, mode)[0]),
        (Some(Untrained::ModeChange), 0, None)
    );
}

#[test]
fn each_way_to_pass_is_told_apart() {
    // Grows from 4 to 12 cells around one centre.
    let gust: Clip = (0..12)
        .map(|k| if k < 6 { PLACE() } else { block(9, 10, 4, 3) })
        .collect();
    let large = vec![block(8, 8, 5, 5); 5];
    let far: Clip = (0..12).map(|k| block(5 + k / 2, 10, 4, 2)).collect();
    for (clip, by, cells) in [
        (gust, Passing::Swelling, 12),
        (large, Passing::Size, 25),
        // 2 rows from the first column of the first frame to the last of the last one.
        (far, Passing::Movement, 18),
    ] {
        let end = slot(&in_windows(5, &clip));
        assert_eq!(
            told(end),
            (Some(Untrained::Passing(by)), 0, Some((by, cells)))
        );
        let end = slot(&in_windows(3, &clip));
        assert_eq!(told(end).0, Some(Untrained::TooLittleMotion), "{by:?}");
    }
}

/// What blocked a slot is no cause for the next one, whether the slot ended or was given up for a missing report.
#[test]
fn a_cause_does_not_outlive_its_slot() {
    let nothing = (Some(Untrained::TooLittleMotion), 0, None);
    let frames = play(2, &in_windows(5, &vec![block(8, 8, 5, 5); 5]));
    let ends = slots(&frames, |_| Mode::Day);
    assert_eq!(ends[0].untrained, Some(Untrained::Passing(Passing::Size)));
    assert_eq!(told(ends[1]), nothing);
    // Frame 600 is missing: the slot begins again there and has 1500 frames.
    let after = |n| if n < 600 { n } else { n + 1 };
    let ends = numbered(&frames[..2100], after, |_| Mode::Day);
    assert_eq!(ends.len(), 1);
    assert_eq!(told(ends[0]), nothing);
}

#[test]
fn a_chain_is_told_apart_from_a_track_that_moves_by_itself() {
    // Three places 3 cells apart, one after the other: each track stays in place.
    let mut clips = Vec::new();
    for window in 0..5 {
        for hop in 0..3_u8 {
            let first = window * 100 + usize::from(hop) * 7;
            clips.push((first, vec![block(5 + hop * 3, 10, 2, 2); 3]));
        }
    }
    let end = slot(&clips);
    let by = Passing::Chain;
    assert_eq!(told(end), (Some(Untrained::Passing(by)), 0, Some((by, 12))));
}

/// One place trains, another one swells: both are told.
#[test]
fn a_place_can_be_blocked_in_a_slot_that_trains() {
    let gust: Clip = (0..12)
        .map(|k| {
            let cloth = if k < 6 { PLACE() } else { block(9, 10, 4, 3) };
            union(&[cloth, block(25, 3, 2, 2)])
        })
        .collect();
    let end = slot(&in_windows(5, &gust));
    assert_eq!(told(end), (None, 4, Some((Passing::Swelling, 12))));
}

/// Whoever crosses once blocks a place that moved by itself.
#[test]
fn a_place_that_is_only_crossed_is_blocked_by_who_crossed() {
    let mut clips = in_windows(5, &vec![PLACE(); 5]);
    let path: Clip = (0..40).map(|k| block(k / 2, 12, 2, 4)).collect();
    clips.push((1000, path));
    let end = slot(&clips);
    // Grown by one, the path covers rows 11 to 16: half of the place.
    assert_eq!(told(end), (None, 2, Some((Passing::Movement, 2))));
}

/// Most of the blocked cells decide, not the order of the causes.
#[test]
fn the_cause_is_what_blocked_most_cells() {
    let small: Clip = (0..12)
        .map(|k| block(3, 20, 2, if k < 6 { 1 } else { 3 }))
        .collect();
    let mut clips = in_windows(5, &vec![block(8, 5, 5, 5); 5]);
    clips.extend(in_windows(5, &small));
    let end = slot(&clips);
    assert_eq!(told(end).2, Some((Passing::Size, 31)));
    let mut clips = in_windows(5, &small);
    clips.extend(in_windows(3, &vec![block(8, 5, 5, 5); 5]));
    assert_eq!(told(slot(&clips)).2, Some((Passing::Swelling, 6)));
}

#[test]
fn a_change_of_the_mode_and_a_crowd_are_causes_of_their_own() {
    let frames = play(2, &in_windows(4, &vec![PLACE(); 5]));
    let ends = slots(
        &frames,
        |n| {
            if n < 700 { Mode::Day } else { Mode::Infrared }
        },
    );
    assert_eq!(ends[0].untrained, Some(Untrained::ModeChange));
    assert_eq!(ends[0].hit_cells, 0);
    // The next slot begins afresh.
    assert_eq!(ends[1].untrained, Some(Untrained::TooLittleMotion));

    // 48 single cells, and every 4 frames 48 others: they wait for 15 frames.
    let dots = |across: u8, down: u8| -> CellSet {
        let rows = (0..6_u8).map(|row| row * 4 + down);
        let dots =
            rows.flat_map(|row| (0..8).map(move |column| block(column * 4 + across, row, 1, 1)));
        union(&dots.collect::<Vec<_>>())
    };
    let rain: Clip = (0..40_u8)
        .map(|k| dots(k / 4 % 2 * 2, k / 8 % 2 * 2))
        .collect();
    let mut clips = in_windows(5, &vec![block(30, 22, 2, 2); 5]);
    clips.push((1000, rain));
    assert_eq!(slot(&clips).untrained, Some(Untrained::TooManyTracks));
}

/// The third slot of an hour makes it one with motion, and only the third.
#[test]
fn an_hour_with_motion_and_its_end_are_told() {
    let mut clips = Vec::new();
    for slot in [0, 2, 5, 6, 12] {
        for (first, clip) in in_windows(4, &vec![PLACE(); 5]) {
            clips.push((slot * 1500 + first, clip));
        }
    }
    let ends = slots(&play(13, &clips), |_| Mode::Day);
    let hours: Vec<_> = ends.iter().map(|end| end.hour_cells).collect();
    assert_eq!(hours, [0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0]);
    let hour_ends: Vec<_> = (0..13).filter(|&n| ends[n].is_hour_end).collect();
    assert_eq!(hour_ends, [11]);
}
