//! The causes of a slot against a simple count by ADR 0017 section 4, over scenes made by chance: four places far apart, where in
//! each window of 10 s nothing, cloth, an insect or something that passes is seen.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeSet;

use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::super::scene::{Dice, block};
use super::super::track::Tracker;
use super::super::{Activity, Report, ValidFrame};
use super::scenes::{Clip, play};
use super::{MotionMask, Passing, Untrained};

const SLOTS: usize = 3;

/// The window of a track, its cells, whether it teaches, and by what it passes.
type Seen = (usize, CellSet, bool, Option<Passing>);

/// One track at a place, and by what it passes. `None` in the second part: too short to teach.
fn track(kind: u32, x: u8, y: u8) -> (Clip, bool, Option<Passing>) {
    let cloth = block(x + 2, y + 2, 2, 2);
    match kind {
        0 => (vec![cloth; 5], true, None),
        1 => (vec![cloth; 2], false, None),
        2 => (vec![block(x, y, 5, 5); 5], false, Some(Passing::Size)),
        3 => {
            let grows = |k: u8| {
                if k < 6 {
                    cloth
                } else {
                    block(x + 1, y + 2, 4, 3)
                }
            };
            ((0..12).map(grows).collect(), false, Some(Passing::Swelling))
        }
        _ => {
            let walks = |k: u8| block(x + k / 2, y + 2, 4, 2);
            ((0..12).map(walks).collect(), false, Some(Passing::Movement))
        }
    }
}

#[test]
fn the_causes_are_those_of_a_simple_count() {
    let mut dice = Dice::new(866);
    let mut reached = [0_u32; 4];
    for scene in 0..16 {
        let passing_share = [0, 4, 12, 40][scene % 4];
        let cloth_share = if scene % 5 == 0 { 3 } else { 14 };
        // In some scenes only one kind passes, so the cause is certain.
        let only = (scene % 3 > 0).then(|| 2 + dice.roll(3));
        let mut clips = Vec::new();
        let mut tracks: Vec<Vec<Seen>> = vec![vec![]; SLOTS];
        for (slot, tracks) in tracks.iter_mut().enumerate() {
            for window in 0..30 {
                for (x, y) in [(2, 2), (20, 2), (2, 15), (20, 15)] {
                    let kind = match dice.roll(100) {
                        n if n < passing_share => only.unwrap_or(2 + dice.roll(3)),
                        n if n < passing_share + cloth_share => 0,
                        n if n < passing_share + cloth_share + 10 => 1,
                        _ => continue,
                    };
                    let (clip, trains, by) = track(kind, x, y);
                    let first = slot * 1500 + window * 50 + usize::try_from(dice.roll(15)).unwrap();
                    let mut cells = CellSet::EMPTY;
                    for shown in &clip {
                        cells.add(shown);
                    }
                    clips.push((first, clip));
                    tracks.push((window, cells, trains, by));
                }
            }
        }
        let frames = play(SLOTS, &clips);
        let (mut tracker, mut mask) = (Tracker::new(), MotionMask::new());
        let mut ends = Vec::new();
        for (number, cells) in (0_u64..).zip(&frames) {
            tracker.observe(number, cells);
            let frame = ValidFrame::for_test(*cells, false, tracker.blobs(), tracker.joined());
            ends.extend(mask.observe(&Report {
                frame: number,
                mode: Mode::Day,
                is_plain: false,
                spread: 0,
                is_step_while_settling: false,
                is_repeat: false,
                ended: tracker.ended(),
                activity: Activity::Valid(frame),
            }));
        }
        assert_eq!(ends.len(), SLOTS);
        for (slot, (end, tracks)) in ends.iter().zip(&tracks).enumerate() {
            let (mut hits, mut kept) = (0, 0);
            for cell in Cell::all() {
                let windows = |all: bool| {
                    let seen = tracks.iter().filter(|(_, cells, trains, by)| {
                        cells.contains(cell) && (*trains || (all && by.is_some()))
                    });
                    seen.map(|t| t.0).collect::<BTreeSet<_>>().len()
                };
                let is_crossed = tracks
                    .iter()
                    .any(|(_, cells, _, by)| by.is_some() && cells.grown().contains(cell));
                if windows(false) >= 4 && !is_crossed {
                    hits += 1;
                } else if windows(true) >= 4 {
                    kept += 1;
                }
            }
            let name = format!("scene {scene} slot {slot}: {end:?}");
            assert_eq!(end.hit_cells, hits, "{name}");
            assert_eq!(end.blocked.map_or(0, |b| b.cells), kept, "{name}");
            let expected = match (hits, end.blocked) {
                (1.., _) => None,
                (_, Some(blocked)) => Some(Untrained::Passing(blocked.by)),
                _ => Some(Untrained::TooLittleMotion),
            };
            assert_eq!(end.untrained, expected, "{name}");
            if let (Some(kind), Some(blocked)) = (only, end.blocked) {
                assert_eq!(Some(blocked.by), track(kind, 2, 2).2, "{name}");
            }
            reached[usize::from(hits > 0) * 2 + usize::from(kept > 0)] += 1;
        }
    }
    assert!(reached.iter().all(|&count| count >= 3), "{reached:?}");
}
