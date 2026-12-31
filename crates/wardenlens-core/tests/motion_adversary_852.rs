//! Adversarial tests for the census of the texture (#852), only through the
//! public API: the method and the average against their rules written down
//! naively, and what noise and the edge of a shadow do to it.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use wardenlens_core::events::Arrival;
use wardenlens_core::motion::{
    Activity, Analyser, Average, Cell, CellSet, Census, Detector, FRAME_BYTES, Frame, FrameTime,
    Method, MotionRules, MotionSignal, Order, Sensitivity, StepCause,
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

/// Which pixels have at least 2 of 8 neighbours with another digit, as ADR 0019
/// section 2 says it.
fn other_texture(now: &[f32], before: &[f32]) -> Vec<bool> {
    let digit = |picture: &[f32], n: usize, near: usize| {
        let (contrast, band) = (picture[near] - picture[n], 6.0 + 0.04 * picture[n]);
        (contrast > band, contrast < -band, contrast, band)
    };
    let differs = |n: usize, near: usize| {
        let (up, down, contrast, band) = digit(now, n, near);
        let (was_up, was_down, old, _) = digit(before, n, near);
        (up, down) != (was_up, was_down) && (contrast - old).abs() > band
    };
    let mut moves = vec![false; LUMA];
    for y in 3..237 {
        for x in 3..317 {
            let n = y * WIDTH + x;
            let mut count = 0;
            for near_y in [y - 3, y, y + 3] {
                for near_x in [x - 3, x, x + 3] {
                    count += u8::from(differs(n, near_y * WIDTH + near_x));
                }
            }
            moves[n] = count >= 2;
        }
    }
    moves
}

fn seen(orders: &mut [u32; 4], order: Order) {
    orders[usize::from(order == Order::Start)
        + 2 * usize::from(order == Order::Reseed)
        + 3 * usize::from(order == Order::Steady)] += 1;
}

/// Both methods over a stream with gaps, restarts, light steps, mode changes and
/// frames that are lost before or after the method saw them.
#[test]
fn both_methods_follow_their_rule_through_every_disturbance() {
    let mut dice = Dice(0x850);
    let mut analyser = Analyser::new();
    let (mut census, mut average) = (Census::default(), Average::default());
    let (mut last, mut model) = (Vec::new(), Vec::new());
    let (mut time, mut orders, mut found) = (0, [0; 4], [0; 2]);
    let (mut still, mut steps) = (picture(&mut dice), Vec::new());
    for number in 0..43 {
        time += 200;
        // Each disturbance has its frame, so that none depends on the dice: a light
        // step once the picture is steady, a mode change while it still settles
        // after that, then the rest.
        match number {
            34 => time += 801,
            36 => analyser.restart(),
            _ => {}
        }
        if number >= 30 && dice.roll(3) == 0 {
            still = picture(&mut dice);
        }
        if number == 30 {
            still = grey(100);
            still[..LUMA].fill_with(|| dice.level());
        }
        if number == 32 {
            let chroma = if still[LUMA] == 128 { 140 } else { 128 };
            still[LUMA..].fill(chroma);
        }
        let mut bytes = still.clone();
        let area = [dice.roll(320), dice.roll(240), 20, 20];
        fill(&mut bytes, area, dice.level());

        let now = mean(&bytes);
        let pending = analyser.begin(frame(&bytes), at(time));
        let order = pending.order();
        let is_lost = number == 38 || number == 40;
        if number == 38 {
            continue;
        }
        let got = [
            census.step(pending.picture(), order),
            average.step(pending.picture(), order),
        ];
        let rate = match order {
            Order::Start => {
                model.clone_from(&now);
                0.2
            }
            Order::Reseed => {
                model.clone_from(&last);
                0.2
            }
            Order::Settle => 0.2,
            Order::Steady => 0.03,
        };
        // The rest of the warm-up only teaches both the same: it shows nothing new
        // and costs time.
        if !(4..24).contains(&number) {
            let (texture, level) = (other_texture(&now, &model), moving(&now, &model));
            let expected = [active(|n| texture[n]), active(|n| level[n])];
            assert_eq!(got, expected, "{number} {order:?}");
            seen(&mut orders, order);
            for (found, cells) in found.iter_mut().zip(&got) {
                *found += cells.len();
            }
        }
        for (level, now) in model.iter_mut().zip(&now) {
            *level += rate * (now - *level);
        }
        last = now;
        if !is_lost {
            // The average decides about light steps for both.
            if let Activity::LightStep(step) = pending.finish(got[1]).activity {
                steps.push(step.cause);
            }
        }
    }
    for cause in [StepCause::Brightness, StepCause::ModeChange] {
        assert!(steps.contains(&cause), "{steps:?}");
    }
    // Start: the first frame, the gap, the restart, and after each lost frame.
    let [settle, start, reseed, steady] = orders;
    assert_eq!(start, 5);
    assert!(settle > 3 && reseed > 1 && steady > 3, "{orders:?}");
    assert!(found.iter().all(|&n| n > 300), "{found:?}");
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
        let (mut analyser, mut method) = (Analyser::new(), Census::default());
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

/// The 25 frames of the warm-up and one with a result.
const WARM: usize = 26;
const SENSITIVITIES: [Sensitivity; 3] = [Sensitivity::Low, Sensitivity::Medium, Sensitivity::High];

/// The frame in which an event starts at each sensitivity, and the light steps: one
/// has no cells and starts no event, although nearly all were active. It stops when
/// each sensitivity has an event.
fn starts<M: Method + Default>(
    frames: usize,
    paint: impl Fn(usize) -> Vec<u8>,
) -> ([Option<usize>; 3], Vec<usize>) {
    let mut detector = Detector::<M>::new();
    let mut rules = SENSITIVITIES.map(|_| MotionRules::new(DurationMs::from_secs(5)));
    let (mut starts, mut steps) = ([None; 3], Vec::new());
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
        if matches!(report.activity, Activity::LightStep(_)) {
            steps.extend(n.checked_sub(WARM));
        }
        if starts.iter().all(Option::is_some) {
            break;
        }
    }
    (starts, steps)
}

/// Neither an event nor a light step.
const CALM: ([Option<usize>; 3], Vec<usize>) = ([None; 3], Vec::new());

fn real(n: usize) -> f64 {
    f64::from(u32::try_from(n).unwrap())
}

fn whole(level: f64) -> i16 {
    (-255..=255)
        .min_by(|&a: &i16, &b| {
            let distance = |n: i16| (f64::from(n) - level).abs();
            distance(a).total_cmp(&distance(b))
        })
        .unwrap()
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a byte"
)]
fn paint(mut level: impl FnMut(usize, usize) -> f64) -> Vec<u8> {
    let mut bytes = grey(0);
    for (n, value) in bytes[..LUMA].iter_mut().enumerate() {
        *value = level(n % WIDTH, n / WIDTH).round().clamp(0.0, 255.0) as u8;
    }
    bytes
}

/// Bricks, not a plain picture, with a mean of about `mean`.
fn wall(x: usize, y: usize, mean: f64) -> f64 {
    mean / 105.0 * real(80 + (x * 7 + y * 3) % 23 + (x / 40 + y / 30) % 2 * 29)
}

/// The same bricks, but every other one is over twice as bright as the rest, so
/// that the picture is not plain in the dark either.
fn yard(x: usize, y: usize, mean: f64) -> f64 {
    let brick = [0.6, 1.4][(x / 40 + y / 30) % 2];
    mean * brick * (0.9 + 0.2 * real((x * 7 + y * 3) % 23) / 22.0)
}

/// 8 frames of a still yard with new noise in each, after the warm-up: how many
/// have a result, how many have movement, and the events at each sensitivity.
#[derive(Debug, PartialEq)]
struct Night {
    valid: usize,
    moved: usize,
    events: [bool; 3],
}

const STILL: Night = Night {
    valid: 8,
    moved: 0,
    events: [false; 3],
};

fn night<M: Method + Default>(pictures: &[Vec<u8>]) -> Night {
    let mut detector = Detector::<M>::new();
    let mut rules = SENSITIVITIES.map(|_| MotionRules::new(DurationMs::from_secs(5)));
    let mut night = Night {
        valid: 0,
        moved: 0,
        events: [false; 3],
    };
    for (n, bytes) in pictures.iter().enumerate() {
        let ms = 200 * u64::try_from(n).unwrap();
        let arrival = Arrival {
            wall: UnixMs::new(1_700_000_000_000 + i64::try_from(ms).unwrap()).unwrap(),
            mono: MonoMs::from_millis(ms),
        };
        let report = detector.push(frame(bytes), at(ms));
        assert!(!report.is_plain, "the picture has texture");
        let rules = rules.iter_mut().zip(SENSITIVITIES);
        for ((rules, sensitivity), event) in rules.zip(&mut night.events) {
            let mut out = Vec::new();
            rules.observe(&report, arrival, sensitivity, &mut out);
            *event |= out.iter().any(|s| matches!(s, MotionSignal::Active(_)));
        }
        if let Activity::Valid(frame) = report.activity {
            night.valid += 1;
            night.moved += usize::from(!frame.cells().is_empty());
        }
    }
    night
}

/// The yard with a mean of `mean` levels and normal noise of `sigma` levels, for
/// the 25 frames of the warm-up and 8 more.
fn noisy_yard(mean: f64, sigma: f64) -> Vec<Vec<u8>> {
    let mut dice = Dice(0x852);
    // A sum of 12 even numbers is as good as normal.
    let mut normal = || (0..12).map(|_| real(dice.roll(1000)) / 1000.0).sum::<f64>() - 6.0;
    let noise: Vec<i16> = (0..20_000).map(|_| whole(sigma * normal())).collect();
    let still = paint(|x, y| yard(x, y, mean));
    let mut picture = || {
        let mut bytes = still.clone();
        for line in bytes[..LUMA].chunks_mut(WIDTH) {
            let noise = &noise[dice.roll(noise.len() - WIDTH)..];
            for (value, noise) in line.iter_mut().zip(noise) {
                *value = u8::try_from((i16::from(*value) + noise).clamp(0, 255)).unwrap();
            }
        }
        bytes
    };
    (0..33).map(|_| picture()).collect()
}

/// A known weakness: noise in a dark picture. The band is only 6 levels at black,
/// and the contrast of two pixels has 1.4 times the noise of one. The noise here is
/// that of "still-night" in ADR 0019, whose scene is as bright as day. It is raw, as
/// before a codec, which takes some of it away.
#[test]
fn noise_in_a_dark_picture_is_an_event_for_the_census_and_none_for_the_average() {
    let pictures = noisy_yard(30.0, 8.0);
    assert_eq!(night::<Average>(&pictures), STILL);
    let census = night::<Census>(&pictures);
    assert!(census.moved >= 6, "{census:?}");
    assert_eq!(census.events, [true; 3], "{census:?}");
}

/// With a little more noise every frame is as good as a light step, which starts the
/// warm-up again. So it never ends and nobody is watched.
#[test]
fn noise_in_a_dark_picture_can_keep_the_census_in_its_warm_up() {
    let pictures = noisy_yard(30.0, 10.0);
    assert_eq!(night::<Average>(&pictures), STILL);
    let (mut analyser, mut census) = (Analyser::new(), Census::default());
    for (n, bytes) in pictures.iter().enumerate() {
        let pending = analyser.begin(frame(bytes), at(200 * u64::try_from(n).unwrap()));
        let cells = census.step(pending.picture(), pending.order());
        assert!(n == 0 || cells.len() > 384, "{n} {}", cells.len());
        assert_eq!(pending.finish(cells).activity, Activity::WarmingUp, "{n}");
    }
}

/// In the dark the average stands twice as much noise as the census, but not any
/// amount.
#[test]
fn the_average_stands_twice_the_noise_and_then_never_gets_ready_either() {
    assert_eq!(night::<Census>(&noisy_yard(30.0, 6.0)), STILL);
    assert_eq!(night::<Average>(&noisy_yard(30.0, 12.0)), STILL);
    assert_eq!(night::<Average>(&noisy_yard(30.0, 20.0)).valid, 0);
}

/// The shadow of a roof or a cloud, or the edge of a beam: 30 % less light on
/// the left half, which ends within `soft` pixels.
fn shade(n: usize, soft: f64) -> Vec<u8> {
    paint(|x, y| {
        let share = ((160.0 + soft / 2.0 - real(x)) / soft).clamp(0.0, 1.0);
        wall(x, y, 105.0) * if n == 0 { 1.0 } else { 1.0 - 0.3 * share }
    })
}

#[test]
fn a_shadow_over_one_side_is_no_movement_if_its_edge_is_wide() {
    assert_eq!(starts::<Census>(8, |n| shade(n, 32.0)), CALM);
}

/// A known weakness: the edge of the light is texture. The average takes the same
/// shadow for a light step.
#[test]
fn a_shadow_with_a_visible_edge_is_an_event_for_the_census_and_none_for_the_average() {
    assert_eq!(
        starts::<Census>(8, |n| shade(n, 8.0)),
        ([Some(3); 3], vec![])
    );
    assert_eq!(
        starts::<Average>(8, |n| shade(n, 8.0)),
        ([None; 3], vec![1])
    );
}

/// Half and twice the brightness keep every digit of any texture that does not
/// get white, not only of a wall with little contrast.
#[test]
fn half_and_twice_the_brightness_of_a_strong_texture_is_no_movement() {
    let mut dice = Dice(77);
    let blocks: Vec<f64> = (0..60 * 40).map(|_| real(dice.roll(120))).collect();
    // Each stays for 3 frames, so that an event could start.
    let factors = [1.0, 0.5, 1.0, 2.0, 1.4, 0.7];
    let lit = factors.map(|factor| paint(|x, y| blocks[y / 6 * 60 + x / 6] * factor));
    let seen = starts::<Census>(18, |n| lit[n / 3].clone());
    assert_eq!(seen, CALM);
}

/// The background takes over a strong contrast fast, but not before the event:
/// somebody who steps into view and stands still is one at every sensitivity.
#[test]
fn somebody_who_appears_and_stands_still_is_an_event() {
    for (wall, coat) in [(20, 250), (240, 5)] {
        let view = |n| {
            let mut bytes = grey(wall);
            if n > 0 {
                fill(&mut bytes, [100, 90, 24, 60], coat);
            }
            bytes
        };
        assert_eq!(
            starts::<Census>(8, view),
            ([Some(3); 3], vec![]),
            "{wall} {coat}"
        );
    }
}
