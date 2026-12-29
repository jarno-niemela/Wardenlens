//! What every method must do (ADR 0019 section 1). A new method adds one line
//! to the list at the end of this file.
//!
//! The limits are loose on purpose: the methods differ in how much of an object
//! they mark, and in how long they mark the place it left.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use proptest::prelude::*;

use super::scene::{Dice, Picture, block, union};
use super::*;
use crate::time::{DurationMs, MonoMs};

/// The detector under test, fed at 5 frames per second.
struct Camera<M> {
    detector: Detector<M>,
    at: u64,
}

/// The cells of a frame with a result, or why there are none.
#[derive(Debug, PartialEq)]
enum Seen {
    Warm,
    Step(StepCause),
    Cells(CellSet),
}

const CALM: Seen = Seen::Cells(CellSet::EMPTY);

impl<M: Method + Default> Camera<M> {
    fn new() -> Self {
        Self {
            detector: Detector::new(),
            at: 0,
        }
    }

    /// Past the warm-up, in front of `picture`.
    fn at(picture: &Picture) -> Self {
        let mut camera = Self::new();
        for frame in 0..25 {
            assert_eq!(camera.see(picture), Seen::Warm, "{frame}");
        }
        camera
    }

    fn see(&mut self, picture: &Picture) -> Seen {
        self.at += 200;
        let time = FrameTime {
            media: DurationMs::from_millis(self.at),
            arrival: MonoMs::from_millis(self.at),
        };
        match self.detector.push(picture.frame(), time).activity {
            Activity::WarmingUp => Seen::Warm,
            Activity::LightStep(step) => Seen::Step(step.cause),
            Activity::Valid(frame) => Seen::Cells(*frame.cells()),
        }
    }
}

/// Puts a person in a patterned coat on a picture, 30x60 pixels large.
fn with_person(picture: &Picture, x: usize) -> Picture {
    let (mut picture, mut coat) = (picture.clone(), Dice::new(3));
    for down in (0..60).step_by(5) {
        for right in (0..30).step_by(5) {
            let level = u8::try_from(150 + coat.roll(100)).unwrap();
            picture.fill(x + right, 90 + down, 5, 5, level);
        }
    }
    picture
}

fn noise_is_no_movement<M: Method + Default>() {
    let (wall, mut dice) = (Picture::wall(), Dice::new(1));
    let mut camera = Camera::<M>::new();
    for _ in 0..25 {
        assert_eq!(camera.see(&wall.noisy(&mut dice)), Seen::Warm);
    }
    for frame in 0..15 {
        assert_eq!(camera.see(&wall.noisy(&mut dice)), CALM, "{frame}");
    }
}

fn a_moving_square_is_seen_where_it_is<M: Method + Default>() {
    let wall = Picture::wall();
    let mut camera = Camera::<M>::at(&wall);
    let mut seen = 0;
    // From column 1 to column 24, in rows 9 to 14.
    let mut path = CellSet::default();
    for frame in 0..25_u8 {
        let x = 10 + 8 * usize::from(frame);
        let first = u8::try_from(x / 10).unwrap();
        let last = u8::try_from((x + 29) / 10).unwrap();
        let here = block(first, 9, last - first + 1, 6);
        path = union(&[path, here]);
        let Seen::Cells(cells) = camera.see(&with_person(&wall, x)) else {
            panic!("no result at {frame}");
        };
        seen += u32::from(cells.intersects(&here));
        let near = path.grown();
        assert!(cells.iter().all(|cell| near.contains(cell)), "{frame}");
    }
    // A method may need some frames to be sure.
    assert!(seen >= 18, "seen in {seen} of 25 frames");
}

fn an_even_brightness_step_is_no_movement<M: Method + Default>() {
    let wall = Picture::wall();
    for change in [-60, 60] {
        let mut camera = Camera::<M>::at(&wall);
        for frame in 0..10 {
            assert_eq!(camera.see(&wall.brighter(change)), CALM, "{change} {frame}");
        }
    }
}

/// The picture of a light step is the background of the next frame. A mode
/// change is one for every method, whatever cells it finds.
fn a_light_step_is_the_new_background<M: Method + Default>() {
    let wall = Picture::wall();
    let mut camera = Camera::<M>::at(&wall);
    let day = with_person(&wall, 100).with_chroma(140);
    assert_eq!(camera.see(&day), Seen::Step(StepCause::ModeChange));
    for frame in 0..16 {
        assert_eq!(camera.see(&day), CALM, "{frame}");
    }
}

/// Something that happens to a camera between two frames.
type Happening<M> = fn(&mut Camera<M>);

/// Nothing from before is left: another picture is no movement.
fn a_new_start_forgets_the_old_picture<M: Method + Default>() {
    let happenings: [(&str, Happening<M>); 2] = [
        ("gap", |camera| camera.at += 1000),
        ("restart", |camera| camera.detector.restart()),
    ];
    for (name, happen) in happenings {
        let mut camera = Camera::<M>::at(&with_person(&Picture::wall(), 200));
        happen(&mut camera);
        let other = with_person(&Picture::flat(90), 40);
        for frame in 0..25 {
            assert_eq!(camera.see(&other), Seen::Warm, "{name} {frame}");
        }
        for frame in 0..5 {
            assert_eq!(camera.see(&other), CALM, "{name} {frame}");
        }
    }
}

/// Also orders the analyser never gives: they must not panic either.
fn any_input_is_safe_and_repeatable<M: Method + Default>() {
    let order = prop_oneof![
        Just(Order::Start),
        Just(Order::Reseed),
        Just(Order::Settle),
        Just(Order::Steady)
    ];
    let picture = (any::<u32>(), 1_usize..80, any::<bool>());
    let steps = proptest::collection::vec((picture, order), 1..8);
    let config = ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::with_cases(8)
    };
    proptest!(config, |(steps in steps)| {
        let (mut one, mut two) = (M::default(), M::default());
        let mut smooth = Smooth::new();
        for ((seed, side, is_harsh), order) in steps {
            let (mut picture, mut dice) = (Picture::flat(0), Dice::new(seed));
            for y in (0..240).step_by(side) {
                for x in (0..320).step_by(side) {
                    let level = u8::try_from(dice.roll(256)).unwrap();
                    let level = if is_harsh { level / 128 * 255 } else { level };
                    picture.fill(x, y, side, side, level);
                }
            }
            smooth.advance(picture.frame().luma());
            let cells = one.step(&smooth, order);
            prop_assert!(cells.len() <= 768);
            prop_assert_eq!(cells, two.step(&smooth, order));
        }
    });
}

macro_rules! every_method {
    ($($name:ident: $method:ty,)+) => {$(
        mod $name {
            every_method!(@tests $method:
                noise_is_no_movement,
                a_moving_square_is_seen_where_it_is,
                an_even_brightness_step_is_no_movement,
                a_light_step_is_the_new_background,
                a_new_start_forgets_the_old_picture,
                any_input_is_safe_and_repeatable,
            );
        }
    )+};
    (@tests $method:ty: $($test:ident,)+) => {$(
        #[test]
        fn $test() {
            super::$test::<$method>();
        }
    )+};
}

every_method! {
    average: crate::motion::Average,
}
