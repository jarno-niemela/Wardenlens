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
    /// Whether the last frame came while the picture settled.
    is_settling: bool,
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
            is_settling: false,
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
        let activity = self.detector.push(picture.frame(), time).activity;
        self.is_settling = matches!(activity, Activity::Valid(frame) if frame.is_settling());
        match activity {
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

/// Somebody walks through rows 9 to 14, from column 1 to column 24 at most, 8
/// pixels a frame. Returns the cells of the person and the active ones of each
/// frame.
fn walk<M: Method + Default>(
    camera: &mut Camera<M>,
    scene: &Picture,
    frames: core::ops::Range<u8>,
) -> Vec<(CellSet, CellSet)> {
    let see = |frame: u8| {
        let x = 10 + 8 * usize::from(frame);
        let first = u8::try_from(x / 10).unwrap();
        let last = u8::try_from((x + 29) / 10).unwrap();
        let Seen::Cells(cells) = camera.see(&with_person(scene, x)) else {
            panic!("no result at {frame}");
        };
        (block(first, 9, last - first + 1, 6), cells)
    };
    frames.map(see).collect()
}

/// In how many frames the person was seen.
fn seen(walk: &[(CellSet, CellSet)]) -> usize {
    let is_seen = |(here, cells): &&(CellSet, CellSet)| cells.intersects(here);
    walk.iter().filter(is_seen).count()
}

fn a_moving_square_is_seen_where_it_is<M: Method + Default>() {
    let wall = Picture::wall();
    let steps = walk(&mut Camera::<M>::at(&wall), &wall, 0..25);
    let mut path = CellSet::default();
    for (frame, (here, cells)) in steps.iter().enumerate() {
        path = union(&[path, *here]);
        let near = path.grown();
        assert!(cells.iter().all(|cell| near.contains(cell)), "{frame}");
    }
    // A method may need some frames to be sure.
    assert!(seen(&steps) >= 18, "seen in {} of 25 frames", seen(&steps));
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

/// These frames count as watched: a method that finds nothing in them would say
/// that nobody moved. Whoever switched the lamp on must be seen.
fn movement_is_seen_while_the_picture_settles<M: Method + Default>() {
    // Another texture, not only another light: some methods see no light step in
    // that.
    let (mut turned, mut dice) = (Picture::flat(0), Dice::new(7));
    for y in (0..240).step_by(5) {
        for x in (0..320).step_by(5) {
            turned.fill(x, y, 5, 5, u8::try_from(dice.roll(256)).unwrap());
        }
    }
    for (scene, cause) in [
        (turned, StepCause::Brightness),
        (Picture::wall().with_chroma(140), StepCause::ModeChange),
    ] {
        let mut camera = Camera::<M>::at(&Picture::wall());
        assert_eq!(camera.see(&scene), Seen::Step(cause));
        let mut frames = Vec::new();
        for frame in 0..15 {
            frames.extend(walk(&mut camera, &scene, frame..frame + 1));
            assert!(camera.is_settling, "{cause:?} {frame}");
        }
        let seen = seen(&frames);
        assert!(seen >= 9, "{cause:?}: seen in {seen} of 15 frames");
    }
}

/// Something that happens to a camera between two frames.
type Happening<M> = fn(&mut Camera<M>);

/// After a light step, gap or restart another still picture is calm, and
/// movement in it is seen again.
fn movement_is_seen_after_a_new_background<M: Method + Default>() {
    let happenings: [(&str, Happening<M>, Seen, usize); 3] = [
        ("light step", |_| {}, Seen::Step(StepCause::ModeChange), 1),
        ("gap", |camera| camera.at += 1000, Seen::Warm, 25),
        (
            "restart",
            |camera| camera.detector.restart(),
            Seen::Warm,
            25,
        ),
    ];
    let other = Picture::flat(90).with_chroma(140);
    for (name, happen, first, times) in happenings {
        let mut camera = Camera::<M>::at(&with_person(&Picture::wall(), 200));
        happen(&mut camera);
        for frame in 0..times {
            assert_eq!(camera.see(&other), first, "{name} {frame}");
        }
        for frame in 0..5 {
            assert_eq!(camera.see(&other), CALM, "{name} {frame}");
        }
        let seen = seen(&walk(&mut camera, &other, 0..20));
        assert!(seen >= 13, "{name}: seen in {seen} of 20 frames");
    }
}

/// With [`Order::Start`] a used method becomes like a new one: the same
/// pictures give the same cells from then on.
fn a_new_start_forgets_the_old_picture<M: Method + Default>() {
    let (mut used, mut fresh) = (M::default(), M::default());
    let mut smooth = Smooth::new();
    for (x, order) in [
        (200, Order::Start),
        (190, Order::Settle),
        (180, Order::Steady),
        (170, Order::Reseed),
        (160, Order::Settle),
    ] {
        smooth.advance(with_person(&Picture::wall(), x).frame().luma());
        used.step(&smooth, order);
    }
    let settle = [Order::Settle; 6];
    let orders = [Order::Start].into_iter().chain(settle);
    let mut has_moved = false;
    for (frame, order) in orders.chain([Order::Steady; 6]).enumerate() {
        let picture = with_person(&Picture::flat(90), 20 + 8 * frame);
        smooth.advance(picture.frame().luma());
        let cells = fresh.step(&smooth, order);
        assert_eq!(used.step(&smooth, order), cells, "{frame} {order:?}");
        has_moved |= !cells.is_empty();
    }
    assert!(has_moved, "the movement was never seen");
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
                movement_is_seen_while_the_picture_settles,
                movement_is_seen_after_a_new_background,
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
    difference: crate::motion::Difference,
    census: crate::motion::Census,
}
