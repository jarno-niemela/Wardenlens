//! The difference to the two frames before (ADR 0019 section 2): each number of
//! the rule from both sides, what each order does, and what the method cannot see.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::scene::{Dice, Picture, block};
use super::*;
use crate::events::Arrival;
use crate::time::{DurationMs, MonoMs, UnixMs};

const NOTHING: CellSet = CellSet::EMPTY;

/// A method with the pictures it is shown.
struct Eye<M> {
    method: M,
    smooth: Smooth,
}

impl<M: Method + Default> Eye<M> {
    fn new() -> Self {
        Self {
            method: M::default(),
            smooth: Smooth::new(),
        }
    }

    fn see(&mut self, picture: &Picture, order: Order) -> CellSet {
        self.smooth.advance(picture.frame().luma());
        self.method.step(&self.smooth, order)
    }

    /// The cells of the last of `pictures`; the first one is a start.
    fn see_all(pictures: &[Picture]) -> CellSet {
        let mut eye = Self::new();
        let mut cells = eye.see(&pictures[0], Order::Start);
        for picture in &pictures[1..] {
            cells = eye.see(picture, Order::Steady);
        }
        cells
    }
}

/// 3x3 cells of one level on grey 100.
fn patch(level: u8) -> Picture {
    let mut picture = Picture::flat(100);
    picture.fill(30, 40, 30, 30, level);
    picture
}

#[test]
fn a_pixel_moves_if_it_is_over_10_levels_from_both_frames_before() {
    // The level three frames ago, two, one, and now.
    for (levels, is_moving) in [
        ([100, 100, 100, 110], false),
        ([100, 100, 100, 111], true),
        ([100, 100, 100, 90], false),
        ([100, 100, 100, 89], true),
        // 10 from only one of the two.
        ([100, 100, 101, 111], false),
        ([100, 101, 100, 111], false),
        // New two frames ago, and gone again after one frame.
        ([100, 100, 150, 150], false),
        ([100, 100, 150, 100], false),
        // Up and down at once, on both sides of the limit.
        ([100, 100, 122, 111], true),
        ([100, 100, 121, 111], false),
        ([100, 101, 122, 111], false),
        // Three frames ago does not count.
        ([111, 100, 100, 111], true),
        ([150, 111, 100, 111], false),
    ] {
        let expected = if is_moving {
            block(3, 4, 3, 3)
        } else {
            NOTHING
        };
        let cells = Eye::<Difference>::see_all(&levels.map(patch));
        assert_eq!(cells, expected, "{levels:?}");
    }
}

#[test]
fn a_cell_is_active_from_its_20th_moving_pixel() {
    let still = Picture::flat(100);
    // The 3x3 mean spreads 3x2 bright pixels over 5x4 = 20.
    let mut now = still.clone();
    now.fill(33, 43, 3, 2, 200);
    let see =
        |now: &Picture| Eye::<Difference>::see_all(&[still.clone(), still.clone(), now.clone()]);
    assert_eq!(see(&now), block(3, 4, 1, 1));
    // Without one corner, one pixel less.
    now.fill(33, 43, 1, 1, 100);
    assert_eq!(see(&now), NOTHING);
}

/// Each of the two differences is corrected by its own median: the brightness of
/// the three pictures can be all different.
#[test]
fn even_changes_of_brightness_are_no_movement_and_hide_none() {
    let wall = Picture::wall();
    for changes in [
        [0, 0, 60],
        [0, 60, 60],
        [0, 60, 0],
        [0, -40, 20],
        [60, 20, -20],
    ] {
        let [earlier, last, now] = changes.map(|change| wall.brighter(change));
        let mut with_person = now.clone();
        with_person.fill(100, 100, 30, 40, 0);
        let mut eye = Eye::<Difference>::new();
        eye.see(&earlier, Order::Start);
        eye.see(&last, Order::Steady);
        let mut other = Eye {
            method: eye.method.clone(),
            smooth: eye.smooth.clone(),
        };
        assert_eq!(eye.see(&now, Order::Steady), NOTHING, "{changes:?}");
        let cells = other.see(&with_person, Order::Steady);
        assert_eq!(cells, block(10, 10, 3, 4), "{changes:?}");
    }
}

/// A place that stays as it was while all else gets brighter: against both frames
/// the change of the rest counts.
#[test]
fn a_place_that_does_not_follow_the_rest_moves() {
    for (earlier, last) in [(100, 100), (100, 160), (160, 100)] {
        let mut now = Picture::flat(160);
        now.fill(30, 40, 30, 30, 100);
        let pictures = [Picture::flat(earlier), Picture::flat(last), now];
        let cells = Eye::<Difference>::see_all(&pictures);
        assert_eq!(cells, block(3, 4, 3, 3), "{earlier} {last}");
    }
}

/// What the three frames are for. With the frame before alone the place that
/// somebody left would move as well, and the average marks it for seconds.
#[test]
fn only_the_new_place_moves_and_not_the_one_that_was_left() {
    let places = [2_u8, 8, 14, 20].map(|column| {
        let mut picture = Picture::wall();
        picture.fill(usize::from(column) * 10, 100, 30, 50, 240);
        (picture, block(column, 10, 3, 5))
    });
    let mut eye = Eye::<Difference>::new();
    eye.see(&Picture::wall(), Order::Start);
    for (picture, here) in &places {
        assert_eq!(eye.see(picture, Order::Steady), *here);
    }
}

/// Pictures that differ by about as much as the limit, in areas of about as
/// many pixels as the other limit.
fn near_the_limits(dice: &mut Dice) -> Picture {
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

/// The rule as ADR 0019 writes it down, with all frames kept.
fn by_the_book(now: &[f32], last: &[f32], earlier: &[f32]) -> CellSet {
    let moves = |before: &[f32]| -> Vec<bool> {
        let changes: Vec<f32> = now.iter().zip(before).map(|(b, a)| b - a).collect();
        let mut sorted = changes.clone();
        sorted.sort_by(f32::total_cmp);
        let median = sorted[320 * 240 / 2];
        changes.iter().map(|c| (c - median).abs() > 10.0).collect()
    };
    let (one, two) = (moves(last), moves(earlier));
    let is_active = |cell: &Cell| {
        let (left, top) = (
            usize::from(cell.column()) * 10,
            usize::from(cell.row()) * 10,
        );
        let pixels = (top..top + 10).flat_map(|y| (left..left + 10).map(move |x| y * 320 + x));
        pixels.filter(|&at| one[at] && two[at]).count() >= 20
    };
    Cell::all().filter(is_active).collect()
}

#[test]
fn random_pictures_and_orders_give_the_cells_of_the_rule() {
    let mut dice = Dice::new(850);
    let mut eye = Eye::<Difference>::new();
    // The frame before and the one before that, as the order leaves them.
    let mut history: Option<[Vec<f32>; 2]> = None;
    let mut seen = [0; 4];
    for frame in 0..40 {
        let picture = near_the_limits(&mut dice);
        let order = match dice.roll(8) {
            _ if frame == 0 => Order::Start,
            0 => Order::Start,
            1 | 2 => Order::Reseed,
            3..=5 => Order::Settle,
            _ => Order::Steady,
        };
        let cells = eye.see(&picture, order);
        let now = eye.smooth.levels().to_vec();
        let [last, earlier] = match (order, history.take()) {
            (Order::Start, _) | (_, None) => [now.clone(), now.clone()],
            (Order::Reseed, Some([last, _])) => [last.clone(), last],
            (_, Some(history)) => history,
        };
        assert_eq!(
            cells,
            by_the_book(&now, &last, &earlier),
            "{frame} {order:?}"
        );
        history = Some([now, last]);
        let orders = [Order::Start, Order::Reseed, Order::Settle, Order::Steady];
        seen[orders.iter().position(|&o| o == order).unwrap()] += cells.len();
    }
    // In each frame that is compared some cells move and most do not.
    let [start, compared @ ..] = seen;
    assert_eq!(start, 0);
    assert!(compared.iter().all(|&cells| cells > 100), "{seen:?}");
}

/// After a light step only its picture counts, not the frame before it.
#[test]
fn a_reseed_is_a_start_with_the_picture_of_the_light_step() {
    let mut dice = Dice::new(3);
    let mut eye = Eye::<Difference>::new();
    eye.see(&near_the_limits(&mut dice), Order::Start);
    eye.see(&near_the_limits(&mut dice), Order::Steady);
    let step = near_the_limits(&mut dice);
    eye.see(&step, Order::Steady);
    let mut fresh = Eye::<Difference>::new();
    fresh.see(&step, Order::Start);
    let mut moved = 0;
    for order in [Order::Reseed, Order::Settle, Order::Steady] {
        let picture = near_the_limits(&mut dice);
        let cells = eye.see(&picture, order);
        let expected = fresh.see(&picture, Order::Settle);
        assert_eq!(cells, expected, "{order:?}");
        moved += cells.len();
    }
    assert!(moved > 100, "{moved}");
}

/// A detector and its rules at every sensitivity, fed at 5 frames per second.
struct Camera<M> {
    detector: Detector<M>,
    rules: [MotionRules; 3],
    /// How often each of the rules began an event.
    starts: [u32; 3],
    ms: u64,
}

const SENSITIVITIES: [Sensitivity; 3] = [Sensitivity::Low, Sensitivity::Medium, Sensitivity::High];

impl<M: Method + Default> Camera<M> {
    /// Past the warm-up in front of `picture`.
    fn at(picture: &Picture) -> Self {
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
    fn see(&mut self, picture: &Picture) -> Result<CellSet, Option<StepCause>> {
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

/// Whoever switched the lamp on is seen in the first frame after it, also where
/// they are as much brighter than the dark picture as most of the lit one: that
/// picture is not compared any more.
#[test]
fn somebody_is_seen_in_the_first_frame_after_a_light_step() {
    let dark = Picture::flat(60);
    let mut lamp = dark.clone();
    for x in 0..320 {
        lamp.fill(x, 0, 1, 240, u8::try_from(80 + x / 2).unwrap());
    }
    for (chroma, cause) in [(128, StepCause::Brightness), (140, StepCause::ModeChange)] {
        let lit = lamp.clone().with_chroma(chroma);
        let mut camera = Camera::<Difference>::at(&dark);
        assert_eq!(camera.see(&lit), Err(Some(cause)));
        let mut person = lit.clone();
        person.fill(240, 50, 30, 60, 160);
        assert_eq!(camera.see(&person), Ok(block(24, 5, 3, 6)), "{cause:?}");
        assert_eq!(camera.see(&person), Ok(NOTHING), "{cause:?}");
    }
}

/// Neither the frames before a gap nor those before a restart are compared.
#[test]
fn a_gap_or_restart_forgets_both_frames_before() {
    for is_gap in [true, false] {
        let mut camera = Camera::<Difference>::at(&Picture::wall());
        if is_gap {
            camera.ms += 801;
        } else {
            camera.detector.restart();
        }
        let other = Picture::flat(90);
        for _ in 0..25 {
            assert_eq!(camera.see(&other), Err(None));
        }
        assert_eq!(camera.see(&other), Ok(NOTHING));
        let mut person = other.clone();
        person.fill(100, 50, 30, 60, 200);
        assert_eq!(camera.see(&person), Ok(block(10, 5, 3, 6)));
        assert_eq!(camera.starts, [0; 3]);
    }
}

/// Something small jumps about. Low wants 4 cells, medium 2 and high 1.
#[test]
fn each_sensitivity_starts_an_event_from_its_own_size() {
    for (cells, starts) in [
        (1_u8, [0, 0, 1]),
        (2, [0, 1, 1]),
        (3, [0, 1, 1]),
        (4, [1, 1, 1]),
    ] {
        let wall = Picture::wall();
        let mut camera = Camera::<Difference>::at(&wall);
        for frame in 0..6 {
            let here = block(2 + 5 * frame, 4 + 2 * frame, cells, 1);
            let mut picture = wall.clone();
            picture.fill_cells(&here, 240);
            assert_eq!(camera.see(&picture), Ok(here), "{cells} {frame}");
        }
        assert_eq!(camera.starts, starts, "{cells}");
    }
}

/// Somebody in an even coat, 24x60 pixels and `contrast` levels darker than the
/// wall, after a way of `way` hundredths of a pixel. A pixel at the edge is as
/// dark as the share of it that is covered, as a lens shows it.
fn even_person(contrast: usize, way: usize) -> Picture {
    let mut picture = Picture::flat(160);
    let (left, right) = (6_000 + way, 6_000 + way + 2_400);
    for x in left / 100..=right / 100 {
        let covered = right.min(100 * x + 100).saturating_sub(left.max(100 * x));
        let level = 160 - (contrast * covered + 50) / 100;
        picture.fill(x, 90, 1, 60, u8::try_from(level).unwrap());
    }
    picture
}

/// Its known weakness: slow movement. An edge of `contrast` levels that moves by
/// `v` pixels changes three pixels in each line by a third of `contrast * v`, and
/// that must be over 10. So it is lost below `30 / contrast` pixels per frame.
#[test]
fn it_loses_a_person_at_30_pixels_per_frame_divided_by_the_contrast() {
    // Hundredths of a pixel per frame, on both sides of 67, 33 and 25. The last
    // coat is so much like the wall that two columns of pixels in a cell are over
    // 10 only between 2 and 3 pixels.
    for (contrast, lost, seen) in [(45, 65, 70), (90, 32, 35), (120, 24, 27), (15, 200, 320)] {
        for (speed, frames_seen) in [(lost, 0), (seen, 12)] {
            let mut eye = Eye::<Difference>::new();
            eye.see(&even_person(contrast, 0), Order::Start);
            let see = |frame: &usize| {
                let picture = even_person(contrast, frame * speed);
                !eye.see(&picture, Order::Steady).is_empty()
            };
            let seen = (1..=12).filter(see).count();
            assert_eq!(seen, frames_seen, "{contrast} levels, {speed}");
        }
    }
}

/// The same person in the same pictures: at 3.25 pixels per second no
/// sensitivity helps the difference, and the average raises an event with each.
/// At 3.5 pixels per second both see it. Crossing the picture then takes 90 s.
#[test]
fn a_slow_person_is_an_event_for_the_average_and_none_for_the_difference() {
    fn walk<M: Method + Default>() -> [(usize, [u32; 3]); 2] {
        let mut camera = Camera::<M>::at(&even_person(45, 0));
        let mut way = 0;
        [65, 70].map(|speed| {
            let see = |_: &usize| {
                way += speed;
                !camera.see(&even_person(45, way)).unwrap().is_empty()
            };
            let seen = (0..12).filter(see).count();
            (seen, camera.starts)
        })
    }
    assert_eq!(walk::<Difference>(), [(0, [0; 3]), (12, [1; 3])]);
    let [slow, faster] = walk::<Average>();
    assert!(slow.0 >= 10, "{slow:?}");
    assert_eq!((slow.1, faster), ([1; 3], (12, [1; 3])));
}

/// The other side of learning nothing: whoever stops is gone at once, and the
/// average still marks them after 2 s.
#[test]
fn a_person_who_stops_is_gone_in_the_next_frame() {
    fn after_the_stop<M: Method + Default>() -> [bool; 12] {
        let mut eye = Eye::<M>::new();
        eye.see(&even_person(45, 0), Order::Start);
        let mut is_seen = |way| !eye.see(&even_person(45, way), Order::Steady).is_empty();
        assert!(
            [800, 1_600, 2_400]
                .map(&mut is_seen)
                .iter()
                .all(|&seen| seen)
        );
        [2_400; 12].map(is_seen)
    }
    assert_eq!(after_the_stop::<Difference>(), [false; 12]);
    assert_eq!(after_the_stop::<Average>(), [true; 12]);
}

/// Two planes, which stay the same ones whatever is seen.
#[test]
fn its_memory_is_allocated_once() {
    let planes = |eye: &Eye<Difference>| {
        let Difference { earlier, change } = &eye.method;
        [earlier, change].map(|plane| (plane.as_ptr(), plane.len()))
    };
    let (mut eye, mut dice) = (Eye::<Difference>::new(), Dice::new(5));
    let first = planes(&eye);
    assert_eq!(first.map(|(_, len)| len), [320 * 240; 2]);
    for order in [Order::Start, Order::Settle, Order::Reseed, Order::Steady] {
        eye.see(&near_the_limits(&mut dice), order);
        assert_eq!(planes(&eye), first, "{order:?}");
    }
}

#[test]
fn debug_shows_no_picture() {
    assert_eq!(format!("{:?}", Difference::default()), "Difference { .. }");
}
