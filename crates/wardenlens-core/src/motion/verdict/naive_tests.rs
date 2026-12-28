//! The judge against the rules as ADR 0017 section 5 words them, applied to all
//! frames of an event at once; and what must never be filtered.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::super::grid::{Cell, CellSet};
use super::super::mask::MotionMask;
use super::super::mask::scenes::{Clip, QUIET, area, mask_of, overlap};
use super::super::picture::Mode;
use super::super::scene::{Dice, block, union};
use super::stage::*;
use crate::events::Verdict;

type Track = BTreeMap<usize, Vec<CellSet>>;

/// Blobs that lie at most one cell apart in frames at most 3 apart.
fn tracks(frames: &[CellSet]) -> Vec<Track> {
    let mut tracks: Vec<Track> = Vec::new();
    for (frame, cells) in frames.iter().enumerate() {
        let mut left = if cells.len() > 115 { QUIET } else { *cells };
        while let Some(blob) = left.take_blob() {
            let near = blob.grown();
            let touches = |track: &Track| {
                let mut before = track.range(frame.saturating_sub(3)..frame);
                before.any(|(_, blobs)| blobs.iter().any(|other| other.intersects(&near)))
            };
            let (same, others) = tracks.into_iter().partition(touches);
            tracks = others;
            let mut joined = Track::from([(frame, vec![blob])]);
            for (frame, blobs) in Vec::<Track>::into_iter(same).flatten() {
                joined.entry(frame).or_default().extend(blobs);
            }
            tracks.push(joined);
        }
    }
    tracks
}

/// Whether the centre moved 4 cells in this and the last two parts of 25 frames,
/// in a frame of the event. The first frame has number 1.
fn travels(track: &Track, first: usize) -> bool {
    let centres = track.iter().map(|(frame, blobs)| {
        let all = union(blobs);
        let mean = |of: fn(Cell) -> u8| {
            let sum: f64 = all.iter().map(|cell| f64::from(of(cell))).sum();
            sum / f64::from(all.len())
        };
        (*frame, mean(Cell::column), mean(Cell::row))
    });
    let centres: Vec<_> = centres.collect();
    let part = |frame: usize| (frame + 1) / 25;
    centres.iter().any(|&(now, ..)| {
        let is_near = |c: &&(usize, f64, f64)| c.0 <= now && part(c.0) + 2 >= part(now);
        let near: Vec<_> = centres.iter().filter(is_near).collect();
        let is_far = |a: f64, b: f64| (a - b).abs() > 3.99;
        now >= first
            && near
                .iter()
                .any(|a| near.iter().any(|b| is_far(a.1, b.1) || is_far(a.2, b.2)))
    })
}

/// The verdict on the event of these frames, of which the first are look-back.
fn naive(frames: &[CellSet], first: usize, mask: &MotionMask) -> Verdict {
    let area = mask.area(Mode::Day);
    let (mut is_real, mut is_doubt, mut is_usual) = (false, false, false);
    let mut seen = BTreeSet::new();
    for track in tracks(frames) {
        let (mut outside, mut larger, mut inside) = (0, 0, 0);
        for (frame, blobs) in track.range(first..) {
            let all = union(blobs);
            let within = overlap(&all, &area).len();
            let beyond = all.len() - within;
            outside += u32::from(beyond >= 2);
            inside += u32::from(within >= 2);
            is_doubt |= beyond >= 3;
            if beyond > 0 {
                seen.insert(*frame);
            }
            larger += u32::from(blobs.iter().any(|blob| {
                let sizes = blob.grown();
                let sizes = sizes.iter().filter_map(|c| mask.usual_size(Mode::Day, c));
                let usual = sizes.fold(0.0, f32::max);
                let cells = f32::from(u16::try_from(blob.len()).unwrap());
                !overlap(blob, &area).is_empty() && cells > (2.0 * usual).max(usual + 6.0)
            }));
        }
        is_doubt |= travels(&track, first);
        is_real |= outside >= 3 || larger >= 3;
        is_usual |= inside >= 3;
    }
    is_doubt |= frames[first..].iter().any(|cells| cells.len() > 115);
    let seen: Vec<_> = seen.into_iter().collect();
    is_doubt |= seen.len() >= 5 || seen.windows(3).any(|w| w[2] - w[0] < 25);
    match (is_real, is_doubt, is_usual) {
        (true, ..) => REAL,
        (_, true, _) | (.., false) => NONE,
        _ => USUAL,
    }
}

/// Plants in the mask and things that come and go anywhere.
fn scene(dice: &mut Dice) -> (MotionMask, Clip) {
    let mask = mask_of(&block(8, 8, 8, 6), u8::try_from(3 + dice.roll(9)).unwrap());
    let mut frames = vec![QUIET; 95];
    for thing in 0..2 + dice.roll(5) {
        let (x, y) = if thing == 0 || dice.roll(2) == 0 {
            (7.0 + f64::from(dice.roll(8)), 7.0 + f64::from(dice.roll(6)))
        } else {
            (f64::from(dice.roll(24)), f64::from(dice.roll(20)))
        };
        let size = |dice: &mut Dice| dice.roll(3).cast_signed() + 1;
        let (width, height) = (size(dice), size(dice));
        let speed = [0.0, 0.0, 0.2, 0.5][usize::try_from(dice.roll(4)).unwrap()];
        let first = usize::try_from(dice.roll(80)).unwrap();
        let count = usize::try_from(1 + dice.roll(25)).unwrap();
        let rhythm = 1 + dice.roll(3);
        for (k, frame) in (0..).zip(frames.iter_mut().skip(first).take(count)) {
            if k % rhythm == 0 {
                frame.add(&area(x + speed * f64::from(k), y, width, height));
            }
        }
    }
    (mask, frames)
}

#[test]
fn the_judge_hides_only_what_the_rules_hide() {
    let mut dice = Dice::new(20);
    let mut counts = BTreeMap::new();
    for _ in 0..350 {
        let (mask, frames) = scene(&mut dice);
        let opened = usize::try_from(20 + dice.roll(20)).unwrap();
        let last = opened + usize::try_from(5 + dice.roll(40)).unwrap();
        let mut stage = Stage::new(mask);
        stage.play(&frames[..opened]);
        stage.open(1);
        stage.play(&frames[opened..last]);
        stage.close(1);
        stage.play(&frames[last..]);
        let expected = naive(&frames[..=last + 2], opened - 15, &stage.mask);
        let verdict = stage.verdict(1);
        // The judge has two doubts more, both for tracks that join: when both were
        // seen outside in one frame, and when their ways together are 4 cells
        // long. Here they have a common centre, as in the mask.
        assert!(
            verdict == expected || (verdict == NONE && expected != NONE),
            "{verdict:?} for {expected:?}"
        );
        let is_equal = verdict == expected;
        *counts.entry((expected.code(), is_equal)).or_insert(0) += 1;
    }
    for verdict in [NONE, REAL, USUAL] {
        assert!(counts[&(verdict.code(), true)] > 25, "{counts:?}");
        let other = counts.get(&(verdict.code(), false));
        assert!(other.is_none_or(|&count| count < 5), "{counts:?}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Whatever moves with it and whenever it comes, from the look-back to the
    /// close: 2 cells of one thing in 3 frames, or 3 cells in one.
    #[test]
    fn what_is_seen_outside_above_the_limits_is_never_filtered(
        (column, row) in (12_u8..27, 0_u8..20),
        (width, height, frames) in prop_oneof![
            (3_u8..5, 1_u8..4, 1_usize..10),
            (1_u8..3, 2_u8..5, 3_usize..10),
        ],
        pause in 1_usize..3,
        at in 0_usize..75,
    ) {
        let thing = block(column, row, width, height);
        let scene = plant_and(120, |k| {
            let since = k.checked_sub(at + 25).filter(|since| since % pause == 0);
            if since.is_some_and(|since| since / pause < frames) { thing } else { QUIET }
        });
        let mut stage = Stage::new(plant_mask());
        stage.play(&scene[..40]);
        stage.open(1);
        stage.play(&scene[40..117]);
        stage.close(1);
        stage.play(&scene[117..]);
        prop_assert_ne!(stage.verdict(1), USUAL);
        prop_assert_ne!(stage.verdict(1), Verdict::Pending);
    }

    /// The control: the same without it is filtered.
    #[test]
    fn a_plant_alone_is_filtered_whenever_the_event_opens(before in 20_usize..60) {
        let mut stage = Stage::new(plant_mask());
        stage.play(&plant(before));
        stage.open(1);
        stage.play(&plant(60));
        prop_assert_eq!(stage.verdict(1), USUAL);
    }
}
