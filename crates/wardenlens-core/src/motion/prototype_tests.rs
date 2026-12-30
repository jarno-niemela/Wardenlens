//! The same results as the prototypes behind the numbers of ADR 0017
//! (`spikes/video-analysis/grid.rs`) and, for the methods that came later, of
//! ADR 0019 (`spikes/software-motion/motion.rs`), on generated scenes.
//!
//! The expected values were made by writing the frames of each scene to a file
//! and running the prototype on it, with all active cells in its output.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::scene::{Dice, Picture};
use super::*;
use crate::time::{DurationMs, MonoMs};

const FRAMES: usize = 50;

/// Somebody walks in front of a wall.
fn walker(frame: usize, picture: &mut Picture) {
    if frame >= 27 {
        picture.fill((frame - 27) * 9, 90, 24, 61, 40);
    }
}

/// A lamp lights most of the wall, and 6 frames later somebody walks there.
fn lamp(frame: usize, picture: &mut Picture) {
    if frame >= 30 {
        for x in 0..320 {
            let level = u8::try_from(230 - x / 2).unwrap();
            for y in (x % 3..240).step_by(3) {
                picture.fill(x, y, 1, 2, level);
            }
        }
    }
    if frame >= 36 {
        picture.fill((frame - 36) * 11 + 5, 77, 30, 90, 30);
    }
}

/// A cloth hangs in the wind while a cloud passes.
fn cloth(frame: usize, picture: &mut Picture) {
    *picture = picture.brighter(i8::try_from(frame / 2).unwrap());
    let swing = [0, 4, 9, 13, 8, 3][frame % 6];
    picture.fill(151 + swing, 60, 37, 55, 200);
}

/// FNV-1a over the number of each active cell, with 768 after each frame.
fn digest(values: impl Iterator<Item = u32>) -> u32 {
    values.fold(0x811c_9dc5, |hash, value| {
        (hash ^ value).wrapping_mul(0x0100_0193)
    })
}

fn check<M: Method + Default>(
    paint: fn(usize, &mut Picture),
    steps: &[u64],
    most: u32,
    expected: u32,
) {
    let (wall, mut dice) = (Picture::wall(), Dice::new(9));
    let mut analyser = Detector::<M>::new();
    let mut active = Vec::new();
    let (mut seen_steps, mut seen_most) = (Vec::new(), 0);
    for frame in 0..FRAMES {
        let mut picture = wall.clone();
        paint(frame, &mut picture);
        let picture = picture.noisy(&mut dice);
        let at = 200 * u64::try_from(frame).unwrap();
        let time = FrameTime {
            media: DurationMs::from_millis(at),
            arrival: MonoMs::from_millis(at),
        };
        let report = analyser.push(picture.frame(), time);
        let cells = match report.activity {
            Activity::WarmingUp => {
                assert!(frame < 25);
                continue;
            }
            Activity::LightStep(step) => {
                seen_steps.push(report.frame);
                step.changed
            }
            Activity::Valid(valid) => {
                seen_most = seen_most.max(valid.cells().len());
                *valid.cells()
            }
        };
        active.extend(
            cells
                .iter()
                .map(|c| u32::from(c.row()) * 32 + u32::from(c.column())),
        );
        active.push(768);
    }
    assert_eq!((seen_steps.as_slice(), seen_most), (steps, most));
    assert_eq!(digest(active.into_iter()), expected);
}

#[test]
fn a_walker_is_seen_as_by_the_prototype() {
    check::<Average>(walker, &[], 26, 0x148b_c699);
}

#[test]
fn a_lamp_and_a_walker_are_seen_as_by_the_prototype() {
    check::<Average>(lamp, &[30], 157, 0x432f_3f7f);
}

#[test]
fn a_cloth_under_a_cloud_is_seen_as_by_the_prototype() {
    check::<Average>(cloth, &[], 26, 0x133b_d2e2);
}

#[test]
fn the_difference_sees_the_scenes_as_its_prototype() {
    check::<Difference>(walker, &[], 24, 0xf71f_4bad);
    check::<Difference>(lamp, &[30], 40, 0x35da_6a6d);
    check::<Difference>(cloth, &[], 17, 0x916b_6241);
}

#[test]
fn the_census_sees_the_scenes_as_its_prototype() {
    check::<Census>(walker, &[], 29, 0x0198_d6f3);
    check::<Census>(lamp, &[30], 101, 0x063e_3c46);
    check::<Census>(cloth, &[], 31, 0x1dbe_d331);
}
