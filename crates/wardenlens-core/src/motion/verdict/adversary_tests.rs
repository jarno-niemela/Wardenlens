//! Attacks on the whole chain of pictures, mask and judge (#820).
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::analyser::MotionAnalyser;
use super::super::frame::FrameTime;
use super::super::mask::scenes::{SEVEN_HOURS, area, clip, hedge, hits, mask_from, mask_of, windy};
use super::super::picture::Mode;
use super::super::scene::{Dice, Picture, block};
use super::stage::*;
use super::*;
use crate::time::{DurationMs, MonoMs};

/// Frames as the real analyser sees them.
struct Film {
    analyser: MotionAnalyser,
    walls: [Picture; 3],
    number: usize,
}

impl Film {
    fn new(seed: u32) -> Self {
        let (wall, mut dice) = (Picture::wall().with_chroma(140), Dice::new(seed));
        Self {
            analyser: MotionAnalyser::new(),
            walls: [(); 3].map(|()| wall.noisy(&mut dice)),
            number: 0,
        }
    }

    fn shoot(&mut self, paint: impl FnOnce(&mut Picture)) -> (Report<'_>, MonoMs) {
        let mut picture = self.walls[self.number % 3].clone();
        paint(&mut picture);
        let at = 200 * u64::try_from(self.number).unwrap();
        self.number += 1;
        let time = FrameTime {
            media: DurationMs::from_millis(at),
            arrival: MonoMs::from_millis(at),
        };
        (self.analyser.push(picture.frame(), time), time.arrival)
    }
}

/// Somebody walks along a hedge that has been learned, in the middle of whose
/// way the event opens.
#[test]
fn somebody_who_walks_along_a_learned_hedge_is_not_filtered() {
    for (width, middle) in [(4, 7), (12, 11), (26, 18)] {
        let mut dice = Dice::new(3);
        let slots: Vec<_> = (0..12)
            .flat_map(|_| hits(&hedge(&mut dice, width, 7.0)))
            .collect();
        let mask = mask_from(&slots, &SEVEN_HOURS, 12);
        assert!(!mask.learned(Mode::Day).is_empty());
        for (wide, high) in [(1, 3), (2, 4), (2, 5), (3, 6)] {
            for (speed, per_cell) in [(0.2, 5), (0.5, 2), (1.0, 1)] {
                let way = clip(36 * per_cell, |k| area(-3.0 + speed * k, 9.0, wide, high));
                let mut stage = Stage::ready(mask.clone());
                stage.play(&way[..middle * per_cell]);
                stage.open(1);
                stage.play(&way[middle * per_cell..]);
                assert_ne!(stage.verdict(1), USUAL, "{width} {wide}x{high} {speed}");
            }
        }
    }
}

/// The area may be a band over the whole width (192 cells), and somebody crosses
/// the whole picture in it.
#[test]
fn somebody_who_crosses_the_picture_inside_the_largest_area_is_not_filtered() {
    let mask = mask_of(&block(0, 9, 32, 4), 4);
    assert_eq!(mask.area(Mode::Day).len(), 192);
    for (size, expected) in [((1, 3), NONE), ((2, 5), NONE), ((2, 6), REAL)] {
        let way = clip(100, |k| area(-3.0 + 0.4 * k, 8.0, size.0, size.1));
        assert_eq!(judged(&mask, &way), expected, "{size:?}");
    }
}

/// Somebody who differs by at most 10 levels from the ground has no active cell,
/// so beside a moving cloth nothing tells of him.
#[test]
fn gap_somebody_as_dark_as_the_ground_beside_a_cloth_is_filtered() {
    let mask = mask_from(&hits(&windy(5.0)), &SEVEN_HOURS, 3);
    for (level, expected) in [(49, USUAL), (52, REAL)] {
        let (mut film, mut judge, mut out) = (Film::new(6), MotionJudge::new(), Vec::new());
        for k in 0..120_usize {
            let (report, at) = film.shoot(|picture| {
                if k >= 40 {
                    picture.fill(50 + k / 2 % 2 * 10, 100, 30, 30, 200);
                }
                picture.fill(150, 60, 170, 120, 40);
                if k >= 50 {
                    picture.fill(300 - (k - 50) * 2, 90, 20, 60, level);
                }
            });
            judge.observe(&report, None, at, &mask, &mut out);
            if k == 45 {
                judge.open(id(1), at_once(at), CAMERA, &mut out);
            }
        }
        assert_eq!(out.last().map(|j| j.verdict()), Some(expected), "{level}");
    }
}
