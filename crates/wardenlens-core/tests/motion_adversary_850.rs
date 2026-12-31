//! Adversarial tests for the three-frame difference (#850), only through the
//! public API: both methods against the rules of ADR 0017 section 3 and ADR
//! 0019 section 2 written down naively, and what the difference cannot see.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use wardenlens_core::events::Arrival;
use wardenlens_core::motion::{
    Activity, Analyser, Average, Cell, CellSet, Detector, Difference, FRAME_BYTES, Frame,
    FrameTime, Method, MotionRules, MotionSignal, Order, Sensitivity, StepCause,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const WIDTH: usize = 320;
const LUMA: usize = WIDTH * 240;

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % sides
    }

    fn level(&mut self) -> u8 {
        u8::try_from(self.roll(256)).unwrap()
    }
}

fn at(millis: u64) -> FrameTime {
    FrameTime {
        media: DurationMs::from_millis(millis),
        arrival: MonoMs::from_millis(millis),
    }
}

fn frame(bytes: &[u8]) -> Frame<'_> {
    Frame::try_from(bytes).unwrap()
}

fn grey(level: u8) -> Vec<u8> {
    let mut bytes = vec![level; LUMA];
    bytes.resize(FRAME_BYTES, 128);
    bytes
}

fn fill(bytes: &mut [u8], [x, y, width, height]: [usize; 4], level: u8) {
    for line in bytes[..LUMA].chunks_mut(WIDTH).skip(y).take(height) {
        for value in line.iter_mut().skip(x).take(width) {
            *value = level;
        }
    }
}

/// Small patches near the limits, sometimes harsh noise, sometimes in colour.
fn picture(dice: &mut Dice) -> Vec<u8> {
    let base = 90 + dice.roll(21);
    let mut bytes = grey(u8::try_from(base).unwrap());
    if dice.roll(9) == 0 {
        bytes[..LUMA].fill_with(|| dice.level());
    }
    for _ in 0..dice.roll(300) {
        let area = [
            dice.roll(320),
            dice.roll(240),
            1 + dice.roll(14),
            1 + dice.roll(14),
        ];
        let level = u8::try_from(base - 25 + dice.roll(51)).unwrap();
        fill(&mut bytes, area, level);
    }
    if dice.roll(12) == 0 {
        bytes[LUMA..].fill(140);
    }
    bytes
}

/// The 3x3 mean, from the sums of up to 3 pixels side by side.
fn mean(bytes: &[u8]) -> Vec<f32> {
    let mut sums = Vec::with_capacity(LUMA);
    for line in bytes[..LUMA].chunks(WIDTH) {
        for x in 0..WIDTH {
            let left = if x > 0 { line[x - 1] } else { 0 };
            let right = if x + 1 < WIDTH { line[x + 1] } else { 0 };
            sums.push(u16::from(left) + u16::from(line[x]) + u16::from(right));
        }
    }
    let inside = |n: usize, end: usize| if n == 0 || n + 1 == end { 2_u16 } else { 3 };
    let mut means = Vec::with_capacity(LUMA);
    for y in 0..240 {
        for x in 0..WIDTH {
            let n = y * WIDTH + x;
            let above = if y > 0 { sums[n - WIDTH] } else { 0 };
            let below = if y + 1 < 240 { sums[n + WIDTH] } else { 0 };
            let sum = above + sums[n] + below;
            means.push(f32::from(sum) / f32::from(inside(x, WIDTH) * inside(y, 240)));
        }
    }
    means
}

/// Which pixels differ by over 10 after the median of the change is taken off.
fn moving(now: &[f32], before: &[f32]) -> Vec<bool> {
    let change: Vec<f32> = now.iter().zip(before).map(|(b, a)| b - a).collect();
    let mut sorted = change.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let median = sorted[LUMA / 2];
    change.iter().map(|c| (c - median).abs() > 10.0).collect()
}

fn active(moves: impl Fn(usize) -> bool) -> CellSet {
    let mut count = [0; 768];
    for n in (0..LUMA).filter(|&n| moves(n)) {
        count[n / WIDTH / 10 * 32 + n % WIDTH / 10] += 1;
    }
    let cells = (0_u8..24).flat_map(|row| (0_u8..32).map(move |column| (column, row)));
    let cells = cells.zip(count).filter(|&(_, count)| count >= 20);
    cells
        .map(|((column, row), _)| Cell::new(column, row).unwrap())
        .collect()
}

/// The two rules with all that they keep: the frame before, the one before that,
/// and the average.
#[derive(Default)]
struct Naive {
    last: Vec<f32>,
    earlier: Vec<f32>,
    average: Vec<f32>,
}

impl Naive {
    /// The cells of the difference and those of the average.
    fn step(&mut self, now: Vec<f32>, order: Order) -> [CellSet; 2] {
        match order {
            Order::Start => {
                self.last.clone_from(&now);
                self.earlier.clone_from(&now);
                self.average.clone_from(&now);
            }
            Order::Reseed => {
                self.earlier.clone_from(&self.last);
                self.average.clone_from(&self.last);
            }
            Order::Settle | Order::Steady => {}
        }
        let (one, two) = (moving(&now, &self.last), moving(&now, &self.earlier));
        let old = moving(&now, &self.average);
        let rate = if order == Order::Steady { 0.03 } else { 0.2 };
        for (level, now) in self.average.iter_mut().zip(&now) {
            *level += rate * (now - *level);
        }
        self.earlier = std::mem::replace(&mut self.last, now);
        [active(|n| one[n] && two[n]), active(|n| old[n])]
    }
}

/// Both methods over a stream with gaps, restarts, light steps, mode changes and
/// frames that are lost before or after the method saw them. Each of them must
/// have happened: a start counts for the one that caused it, and a step only if it
/// was reported.
#[test]
fn both_methods_follow_their_rule_through_every_disturbance() {
    let mut dice = Dice(0x850);
    let mut analyser = Analyser::new();
    let (mut difference, mut average) = (Difference::default(), Average::default());
    let mut naive = Naive::default();
    let (mut time, mut orders, mut found) = (0, [0; 4], [0; 2]);
    let (mut still, mut steps) = (picture(&mut dice), Vec::new());
    // What makes the next frame a start, and what made one so far.
    let (mut cause, mut starts) = (Some("first frame"), Vec::new());
    for number in 0..70 {
        time += 200;
        // Each disturbance has its frame, so that none depends on the dice: a light
        // step and a mode change once the picture is steady, then the rest.
        match number {
            54 => {
                time += 801;
                cause = Some("gap");
            }
            58 => {
                analyser.restart();
                cause = Some("restart");
            }
            _ => {}
        }
        if number >= 44 && dice.roll(3) == 0 {
            still = picture(&mut dice);
        }
        if number == 44 {
            still = grey(100);
            still[..LUMA].fill_with(|| dice.level());
        }
        if number == 49 {
            let chroma = if still[LUMA] == 128 { 140 } else { 128 };
            still[LUMA..].fill(chroma);
        }
        let mut bytes = still.clone();
        let area = [dice.roll(320), dice.roll(240), 20, 20];
        fill(&mut bytes, area, dice.level());

        let pending = analyser.begin(frame(&bytes), at(time));
        let order = pending.order();
        assert_eq!(order == Order::Start, cause.is_some(), "{number} {cause:?}");
        starts.extend(cause.take());
        if number == 62 {
            cause = Some("lost before the method");
            continue;
        }
        let got = [
            difference.step(pending.picture(), order),
            average.step(pending.picture(), order),
        ];
        let expected = naive.step(mean(&bytes), order);
        assert_eq!(got, expected, "{number} {order:?}");
        orders[usize::from(order == Order::Start)
            + 2 * usize::from(order == Order::Reseed)
            + 3 * usize::from(order == Order::Steady)] += 1;
        for (found, cells) in found.iter_mut().zip(&got) {
            *found += cells.len();
        }
        if number == 66 {
            cause = Some("lost after the method");
            continue;
        }
        // The average decides about light steps for both.
        if let Activity::LightStep(step) = pending.finish(got[1]).activity {
            steps.push((number, step.cause));
        }
    }
    let all = [
        "first frame",
        "gap",
        "restart",
        "lost before the method",
        "lost after the method",
    ];
    assert_eq!(starts, all);
    // The dice add more steps; these two are there whatever they give.
    for step in [(44, StepCause::Brightness), (49, StepCause::ModeChange)] {
        assert!(steps.contains(&step), "{step:?}: {steps:?}");
    }
    assert!(orders.iter().all(|&n| n > 3), "{orders:?}");
    assert!(found.iter().all(|&n| n > 1000), "{found:?}");
}

/// No order is refused, also as the first one, and no picture is too harsh.
#[test]
fn harsh_pictures_with_any_first_order_are_safe() {
    let mut chess = grey(0);
    for (n, value) in chess[..LUMA].iter_mut().enumerate() {
        *value = if (n % WIDTH / 10 + n / WIDTH / 10).is_multiple_of(2) {
            255
        } else {
            0
        };
    }
    let mut turned = chess.clone();
    turned[..LUMA]
        .iter_mut()
        .for_each(|value| *value = 255 - *value);
    for first in [Order::Start, Order::Reseed, Order::Settle, Order::Steady] {
        let (mut analyser, mut method) = (Analyser::new(), Difference::default());
        let mut most = 0;
        for (n, bytes) in [&chess, &turned, &grey(255), &grey(0), &chess]
            .iter()
            .enumerate()
        {
            let pending = analyser.begin(frame(bytes), at(200 * u64::try_from(n).unwrap()));
            let order = if n == 0 { first } else { Order::Steady };
            let cells = method.step(pending.picture(), order);
            assert!(cells.len() <= 768);
            most = most.max(cells.len());
            let _ = pending.finish(cells);
        }
        assert!(most >= 384, "{first:?} {most}");
    }
}

/// An evenly lit area over half the picture is followed by the median, so the
/// rest becomes active: in the average the same, there for longer.
#[test]
fn light_on_over_half_the_picture_marks_the_rest_once() {
    let mut lit = grey(80);
    fill(&mut lit, [0, 0, 200, 240], 130);
    let mut difference = Detector::<Difference>::new();
    let mut average = Detector::<Average>::new();
    let mut seen = Vec::new();
    for n in 0..36 {
        let bytes = if n < 26 { grey(80) } else { lit.clone() };
        let time = at(200 * n);
        let cells = |activity: Activity<'_>| match activity {
            Activity::Valid(valid) => valid.cells().len(),
            Activity::WarmingUp => 0,
            Activity::LightStep(_) => panic!("a light step"),
        };
        seen.push([
            cells(difference.push(frame(&bytes), time).activity),
            cells(average.push(frame(&bytes), time).activity),
        ]);
    }
    let rest = 12 * 24;
    assert_eq!(seen[25..28], [[0, 0], [rest, rest], [0, rest]]);
    assert!(seen[28..].iter().all(|&[difference, _]| difference == 0));
}

/// The 25 frames of the warm-up and one with a result.
const WARM: usize = 26;
const SENSITIVITIES: [Sensitivity; 3] = [Sensitivity::Low, Sensitivity::Medium, Sensitivity::High];

/// The frame in which an event starts at each sensitivity. It stops when each has
/// one.
fn starts<M: Method + Default>(
    frames: usize,
    paint: impl Fn(usize) -> Vec<u8>,
) -> [Option<usize>; 3] {
    let mut detector = Detector::<M>::new();
    let mut rules = SENSITIVITIES.map(|_| MotionRules::new(DurationMs::from_secs(5)));
    let mut starts = [None; 3];
    let first = paint(0);
    for n in 0..frames + WARM {
        let bytes = n.checked_sub(WARM).map_or_else(|| first.clone(), &paint);
        let ms = 200 * u64::try_from(n).unwrap();
        let arrival = Arrival {
            wall: UnixMs::new(1_700_000_000_000 + i64::try_from(ms).unwrap()).unwrap(),
            mono: MonoMs::from_millis(ms),
        };
        let report = detector.push(frame(&bytes), at(ms));
        for ((rules, sensitivity), start) in rules.iter_mut().zip(SENSITIVITIES).zip(&mut starts) {
            let mut out = Vec::new();
            rules.observe(&report, arrival, sensitivity, &mut out);
            if start.is_none() && out.iter().any(|s| matches!(s, MotionSignal::Active(_))) {
                *start = n.checked_sub(WARM);
            }
        }
        if starts.iter().all(Option::is_some) {
            break;
        }
    }
    starts
}

/// A dark rectangle on a wall of 160 whose edges are as dark as their covered
/// share. With `is_soft` a 3x3 mean blurs it, as a cheap lens or codec does.
fn person([left, top, right, bottom]: [f64; 4], contrast: f64, is_soft: bool) -> Vec<u8> {
    let mut bytes = grey(160);
    let share = |n: usize, low: f64, high: f64| {
        (high.min(real(n) + 1.0) - low.max(real(n))).clamp(0.0, 1.0)
    };
    for (y, line) in bytes[..LUMA].chunks_mut(WIDTH).enumerate() {
        let high = share(y, top, bottom);
        if high <= 0.0 {
            continue;
        }
        for (x, value) in line.iter_mut().enumerate() {
            let covered = share(x, left, right) * high;
            if covered > 0.0 {
                let level = (160.0 - contrast * covered).round();
                *value = (0..=160_u8).rfind(|&v| f64::from(v) <= level).unwrap();
            }
        }
    }
    if is_soft {
        let blurred = mean(&bytes);
        for (value, level) in bytes.iter_mut().zip(blurred) {
            if level < 159.5 {
                *value = (0..=160_u8)
                    .rfind(|&v| f32::from(v) <= level.round())
                    .unwrap();
            }
        }
    }
    bytes
}

fn real(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap())
}

/// The decoder makes 5 pictures per second of any stream by repeating pictures
/// (`fps=5`), and against a repeat nothing differs. So the difference is blind
/// to any speed if the camera sends 2 pictures per second or fewer: at most 2
/// of 5 frames move, and an event needs 3. This person crosses in 8 s.
#[test]
fn the_difference_sees_nobody_in_a_stream_of_2_pictures_per_second() {
    for (rate, is_seen) in [(2.0, false), (2.5, true)] {
        let paint = |n| {
            let shot = (real(n) * rate / 5.0 + 0.5).floor() / rate;
            let left = 20.0 + 40.0 * shot;
            person([left, 90.0, left + 24.0, 150.0], 45.0, false)
        };
        let difference = starts::<Difference>(20, paint);
        assert_eq!(
            difference.map(|start| start.is_some()),
            [is_seen; 3],
            "{rate}"
        );
        let average = starts::<Average>(20, paint);
        assert!(
            average.iter().all(|start| start.is_some_and(|n| n < 10)),
            "{rate} {average:?}"
        );
    }
}

/// Somebody 1.8 m tall and 0.5 m wide, 45 levels from the wall, so many metres
/// from a camera 2.5 m up that sees 90 degrees across.
fn person_at(metres: f64) -> Vec<u8> {
    let scale = 160.0 / metres;
    let (top, bottom) = (60.0 + 0.7 * scale, 60.0 + 2.5 * scale);
    let (left, right) = (160.0 - 0.25 * scale, 160.0 + 0.25 * scale);
    person([left, top, right, bottom], 45.0, false)
}

/// They walk at 1.4 m/s from 12 m away straight to the camera.
/// Nobody walks slowly here, but the edges do: the average has them before 9 m,
/// the difference at 7 m, and with low sensitivity below 4 m.
#[test]
fn the_difference_sees_somebody_who_walks_to_the_camera_much_later() {
    let away = |n: usize| 12.0 - 0.28 * real(n);
    let paint = |n| person_at(away(n));
    let average = starts::<Average>(36, paint).map(|n| away(n.unwrap()));
    let difference = starts::<Difference>(36, paint).map(|n| away(n.unwrap()));
    assert!(average.iter().all(|&metres| metres > 9.0), "{average:?}");
    let [low, others @ ..] = difference;
    assert!(
        low < 4.0 && others.iter().all(|&metres| metres < 7.5),
        "{difference:?}"
    );
}

/// The same person walks away from 8 m on, for 5 s. The further they are, the
/// slower their edges move, so what is not seen at once is never seen.
#[test]
fn the_difference_never_sees_somebody_who_walks_away_from_8_metres_on() {
    let paint = |n| person_at(8.0 + 0.28 * real(n));
    assert_eq!(starts::<Difference>(25, paint), [None; 3]);
    let average = starts::<Average>(25, paint);
    assert!(average.iter().all(Option::is_some), "{average:?}");
}

/// The speed below which somebody is lost is that of a sharp edge. In a soft
/// picture it is higher: at 1 pixel per frame crossing takes 64 s, not over 90.
#[test]
fn a_soft_picture_loses_somebody_who_a_sharp_one_shows() {
    let paint = |is_soft| {
        move |n| {
            let left = 60.0 + real(n);
            person([left, 90.0, left + 24.0, 150.0], 45.0, is_soft)
        }
    };
    assert!(
        starts::<Difference>(20, paint(false))
            .iter()
            .all(Option::is_some)
    );
    assert_eq!(starts::<Difference>(20, paint(true)), [None; 3]);
    assert!(
        starts::<Average>(20, paint(true))
            .iter()
            .all(Option::is_some)
    );
}
