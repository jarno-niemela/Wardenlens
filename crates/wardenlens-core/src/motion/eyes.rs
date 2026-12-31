//! What the tests of a single method share: a method that is shown pictures, and
//! a camera with the rules at every sensitivity.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::scene::{Dice, Picture};
use super::*;
use crate::events::Arrival;
use crate::time::{DurationMs, MonoMs, UnixMs};

pub(super) const NOTHING: CellSet = CellSet::EMPTY;

/// A method with the pictures it is shown.
pub(super) struct Eye<M> {
    pub(super) method: M,
    pub(super) smooth: Smooth,
}

impl<M: Method + Default> Eye<M> {
    pub(super) fn new() -> Self {
        Self {
            method: M::default(),
            smooth: Smooth::new(),
        }
    }

    pub(super) fn see(&mut self, picture: &Picture, order: Order) -> CellSet {
        self.smooth.advance(picture.frame().luma());
        self.method.step(&self.smooth, order)
    }

    /// The cells of the last of `pictures`; the first one is a start.
    pub(super) fn see_all(pictures: &[Picture]) -> CellSet {
        let mut eye = Self::new();
        let mut cells = eye.see(&pictures[0], Order::Start);
        for picture in &pictures[1..] {
            cells = eye.see(picture, Order::Steady);
        }
        cells
    }
}

/// A detector and its rules at every sensitivity, fed at 5 frames per second.
pub(super) struct Camera<M> {
    pub(super) detector: Detector<M>,
    pub(super) rules: [MotionRules; 3],
    /// How often each of the rules began an event.
    pub(super) starts: [u32; 3],
    pub(super) ms: u64,
}

pub(super) const SENSITIVITIES: [Sensitivity; 3] =
    [Sensitivity::Low, Sensitivity::Medium, Sensitivity::High];

impl<M: Method + Default> Camera<M> {
    /// Past the warm-up in front of `picture`.
    pub(super) fn at(picture: &Picture) -> Self {
        let mut camera = Self {
            detector: Detector::new(),
            rules: [(); 3].map(|()| MotionRules::new(DurationMs::from_secs(5))),
            starts: [0; 3],
            ms: 0,
        };
        for _ in 0..25 {
            assert_eq!(camera.see(picture), Err(None));
        }
        camera
    }

    /// The active cells, or what the frame is instead: a light step or, without
    /// one, a warm-up.
    pub(super) fn see(&mut self, picture: &Picture) -> Result<CellSet, Option<StepCause>> {
        self.ms += 200;
        let arrival = Arrival {
            wall: UnixMs::new(1_700_000_000_000 + i64::try_from(self.ms).unwrap()).unwrap(),
            mono: MonoMs::from_millis(self.ms),
        };
        let time = FrameTime {
            media: DurationMs::from_millis(self.ms),
            arrival: arrival.mono,
        };
        let report = self.detector.push(picture.frame(), time);
        let rules = self.rules.iter_mut().zip(SENSITIVITIES);
        for ((rules, sensitivity), starts) in rules.zip(&mut self.starts) {
            let mut out = Vec::new();
            rules.observe(&report, arrival, sensitivity, &mut out);
            *starts += u32::from(out.iter().any(|s| matches!(s, MotionSignal::Active(_))));
        }
        match report.activity {
            Activity::WarmingUp => Err(None),
            Activity::LightStep(step) => Err(Some(step.cause)),
            Activity::Valid(frame) => Ok(*frame.cells()),
        }
    }
}

/// Pictures that differ by about as much as the limit, in areas of about as
/// many pixels as the other limit.
pub(super) fn near_the_limits(dice: &mut Dice) -> Picture {
    let mut picture = Picture::flat(100);
    let even = i8::try_from(dice.roll(41)).unwrap() - 20;
    for y in (0..240).step_by(5) {
        for x in (0..320).step_by(5) {
            if dice.roll(2) == 0 {
                let level = u8::try_from(80 + dice.roll(41)).unwrap();
                let [width, height] = [(); 2].map(|()| usize::try_from(1 + dice.roll(8)).unwrap());
                picture.fill(x, y, width, height, level);
            }
        }
    }
    picture.brighter(even)
}

/// Somebody in an even coat, 24x60 pixels and `contrast` levels darker than the
/// wall, after a way of `way` hundredths of a pixel. A pixel at the edge is as
/// dark as the share of it that is covered, as a lens shows it.
pub(super) fn even_person(contrast: usize, way: usize) -> Picture {
    let mut picture = Picture::flat(160);
    let (left, right) = (6_000 + way, 6_000 + way + 2_400);
    for x in left / 100..=right / 100 {
        let covered = right.min(100 * x + 100).saturating_sub(left.max(100 * x));
        let level = 160 - (contrast * covered + 50) / 100;
        picture.fill(x, 90, 1, 60, u8::try_from(level).unwrap());
    }
    picture
}
