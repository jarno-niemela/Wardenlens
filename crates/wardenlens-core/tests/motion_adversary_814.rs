//! Adversarial tests for cell activity and tracks (#814), against a naive
//! version of ADR 0017 section 3 that shares no code with the module.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    clippy::unwrap_used,
    clippy::too_many_lines,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::{BTreeMap, BTreeSet};

use wardenlens_core::motion::{
    Activity, Blob, FRAME_BYTES, Frame, FrameTime, Mode, MotionAnalyser, StepCause, TrackId,
};
use wardenlens_core::time::{DurationMs, MonoMs};

const W: usize = 320;
const H: usize = 240;
const LUMA: usize = W * H;

type Cells = BTreeSet<(usize, usize)>;

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 >> 33).unwrap() % sides
    }
}

fn at(media: u64, arrival: u64) -> FrameTime {
    FrameTime {
        media: DurationMs::from_millis(media),
        arrival: MonoMs::from_millis(arrival),
    }
}

fn frame(bytes: &[u8]) -> Frame<'_> {
    Frame::try_from(bytes).unwrap()
}

fn grown(cells: &Cells) -> Cells {
    let mut out = Cells::new();
    for &(x, y) in cells {
        for xx in x.saturating_sub(1)..=(x + 1).min(31) {
            for yy in y.saturating_sub(1)..=(y + 1).min(23) {
                out.insert((xx, yy));
            }
        }
    }
    out
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum Kind {
    Warm,
    Step(StepCause),
    Valid { settling: bool },
}

/// The middle of the sorted values. They are put into boxes of one level first,
/// so that only the box with the middle must be sorted.
fn median(values: &[f32]) -> f32 {
    let mut boxes: Vec<Vec<f32>> = vec![Vec::new(); 512];
    for &v in values {
        boxes[(v + 256.0) as usize].push(v);
    }
    let mut before = 0;
    for mut one in boxes {
        if before + one.len() > values.len() / 2 {
            one.sort_unstable_by(f32::total_cmp);
            return one[values.len() / 2 - before];
        }
        before += one.len();
    }
    unreachable!("no values")
}

/// The naive model: whole-picture arithmetic, sorting for the median.
#[derive(Default)]
struct Naive {
    background: Vec<f32>,
    /// Frames until results are valid, and until the background is steady.
    invalid: u32,
    settling: u32,
    mode: Option<Mode>,
    last: Option<(u64, u64)>,
}

impl Naive {
    fn push(&mut self, bytes: &[u8], time: (u64, u64)) -> (Kind, Cells, Mode, bool) {
        let gap = self.last.is_none_or(|last| {
            time.0 < last.0 || time.1 < last.1 || time.0 - last.0 > 1000 || time.1 - last.1 > 1000
        });
        self.last = Some(time);
        let mut blur = vec![0_f32; LUMA];
        for y in 0..H {
            let (top, bottom) = (y.saturating_sub(1), (y + 1).min(H - 1));
            let mut down = [0_u32; W];
            for yy in top..=bottom {
                for (sum, &v) in down.iter_mut().zip(&bytes[yy * W..(yy + 1) * W]) {
                    *sum += u32::from(v);
                }
            }
            for x in 0..W {
                let (left, right) = (x.saturating_sub(1), (x + 1).min(W - 1));
                let mut sum = 0;
                for part in &down[left..=right] {
                    sum += part;
                }
                let count = (bottom - top + 1) * (right - left + 1);
                blur[y * W + x] = sum as f32 / count as f32;
            }
        }
        if gap {
            self.background.clone_from(&blur);
            (self.invalid, self.settling) = (25, 0);
        }
        let chroma: u32 = bytes[LUMA..]
            .iter()
            .map(|v| u32::from(v.abs_diff(128)))
            .sum();
        let mode = match chroma {
            0..=38_400 => Mode::Infrared,
            76_800.. => Mode::Day,
            _ => self.mode.unwrap_or(Mode::Day),
        };
        let switched = self.mode.is_some_and(|old| old != mode);
        self.mode = Some(mode);

        let diff: Vec<f32> = blur
            .iter()
            .zip(&self.background)
            .map(|(b, g)| b - g)
            .collect();
        let median = median(&diff);
        let mut counts = [[0_u32; 32]; 24];
        for (k, part) in diff.chunks(10).enumerate() {
            for d in part {
                if (d - median).abs() > 10.0 {
                    counts[k / 32 / 10][k % 32] += 1;
                }
            }
        }
        let cells: Cells = (0..32)
            .flat_map(|x| (0..24).map(move |y| (x, y)))
            .filter(|&(x, y)| counts[y][x] >= 20)
            .collect();
        let rate = if self.invalid + self.settling > 0 {
            0.2
        } else {
            0.03
        };
        for (g, d) in self.background.iter_mut().zip(&diff) {
            *g += rate * d;
        }
        let step = switched || cells.len() > 384;
        if step {
            self.background = blur;
        }
        let kind = if self.invalid > 0 {
            self.invalid -= 1;
            if step {
                self.invalid = self.invalid.max(15);
            }
            Kind::Warm
        } else if step {
            self.settling = 15;
            Kind::Step(if switched {
                StepCause::ModeChange
            } else {
                StepCause::Brightness
            })
        } else {
            let settling = self.settling > 0;
            self.settling = self.settling.saturating_sub(1);
            Kind::Valid { settling }
        };

        let mut means = [0.0; 768];
        for (k, part) in bytes[..LUMA].chunks(10).enumerate() {
            let sum: u32 = part.iter().copied().map(u32::from).sum();
            means[k / 32 / 10 * 32 + k % 32] += f64::from(sum) / 100.0;
        }
        let mean = means.iter().sum::<f64>() / 768.0;
        let spread = means.iter().map(|m| (m - mean).powi(2)).sum::<f64>() / 768.0;
        (kind, cells, mode, spread.sqrt() < 5.0 || mean < 20.0)
    }
}

/// A scene that changes its light, colour, objects and clock at random.
struct Scene {
    dice: Dice,
    base: Vec<u8>,
    chroma: Vec<u8>,
    things: Vec<(usize, usize, usize, usize, u8)>,
}

impl Scene {
    fn new(seed: u64) -> Self {
        Self {
            dice: Dice(seed),
            base: wall(90),
            chroma: vec![128; LUMA / 2],
            things: Vec::new(),
        }
    }

    fn next(&mut self) -> Vec<u8> {
        let d = &mut self.dice;
        if d.roll(18) == 0 {
            // A lamp at one side: from a part of the picture to all of it.
            self.base = wall(90);
            let (edge, level) = (60 + d.roll(260), u8::try_from(d.roll(255)).unwrap());
            for (k, v) in self.base.iter_mut().enumerate() {
                if k % W < edge {
                    *v = level.saturating_add(u8::try_from(k / W % 7).unwrap());
                }
            }
        }
        if d.roll(14) == 0 {
            // Mostly on the limits of the two modes.
            let sum = [38_400, 38_401, 76_799, 76_800, 38_400, 76_800, 300_000][d.roll(7)];
            for (k, v) in self.chroma.iter_mut().enumerate() {
                let extra = u8::from(k < sum % 38_400);
                let off = u8::try_from(sum / 38_400).unwrap() + extra;
                *v = if k % 2 == 0 { 128 + off } else { 128 - off };
            }
        }
        for thing in &mut self.things {
            thing.0 = (thing.0 + d.roll(31)).saturating_sub(15).min(W - 1);
            thing.1 = (thing.1 + d.roll(31)).saturating_sub(15).min(H - 1);
        }
        if d.roll(4) == 0 {
            let level = u8::try_from(d.roll(256)).unwrap();
            self.things
                .push((d.roll(W), d.roll(H), 5 + d.roll(50), 5 + d.roll(60), level));
        }
        if self.things.len() > 5 || (d.roll(5) == 0 && !self.things.is_empty()) {
            self.things.remove(0);
        }
        let mut out = self.base.clone();
        for &(x, y, w, h, level) in &self.things {
            for yy in y..(y + h).min(H) {
                out[yy * W + x..yy * W + (x + w).min(W)].fill(level);
            }
        }
        for part in out.chunks_mut(8) {
            let noise = d.roll(1 << 24);
            for (n, v) in part.iter_mut().enumerate() {
                *v = v.saturating_add(u8::try_from(noise >> (3 * n) & 7).unwrap());
            }
        }
        out.extend_from_slice(&self.chroma);
        out
    }
}

fn wall(level: u8) -> Vec<u8> {
    (0..LUMA)
        .map(|k| level + u8::try_from((k % W / 40 + k / W / 30) % 2 * 30).unwrap())
        .collect()
}

/// Tracks by the definition: blobs joined over links of 1 to 3 frames.
fn components(blobs: &[(u64, Cells)]) -> BTreeSet<BTreeSet<usize>> {
    let mut label: Vec<usize> = (0..blobs.len()).collect();
    for (i, (f, cells)) in blobs.iter().enumerate() {
        let near = grown(cells);
        for j in 0..i {
            let apart = f - blobs[j].0;
            if (1..=3).contains(&apart) && !near.is_disjoint(&blobs[j].1) {
                let (a, b) = (label[i], label[j]);
                for l in &mut label {
                    if *l == a {
                        *l = b;
                    }
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (i, l) in label.into_iter().enumerate() {
        groups.entry(l).or_default().insert(i);
    }
    groups.into_values().collect()
}

fn check_tracks(blobs: &mut Vec<(u64, Cells)>, done: &mut BTreeSet<BTreeSet<usize>>) -> usize {
    assert_eq!(*done, components(blobs));
    let count = done.len();
    blobs.clear();
    done.clear();
    count
}

#[test]
fn random_scenes_are_reported_as_by_a_naive_model_of_the_adr() {
    let seen = compare(&[230], 85);
    // The scenes reached every branch.
    assert!(seen.iter().all(|&count| count > 0), "{seen:?}");
    let [valid, settling, ..] = seen;
    assert!(valid - settling > 10, "steady frames: {seen:?}");
}

/// Compares the analyser with the model. Returns how often each branch was
/// reached: valid, settling, warm, wide, light step, mode change, join, track.
fn compare(seeds: &[u64], frames: u64) -> [usize; 8] {
    let (mut valid, mut settling, mut warm, mut wide) = (0, 0, 0, 0);
    let (mut steps, mut switches, mut joins, mut tracks) = (0, 0, 0, 0);
    for &seed in seeds {
        let mut scene = Scene::new(seed * 7919);
        let mut naive = Naive::default();
        let mut analyser = MotionAnalyser::new();
        let mut time = (0_u64, 5_000_u64);
        // Blobs since the last end of all tracks, and the open and ended tracks.
        let mut blobs: Vec<(u64, Cells)> = Vec::new();
        let mut open: BTreeMap<TrackId, BTreeSet<usize>> = BTreeMap::new();
        let mut done = BTreeSet::new();
        for number in 0..frames {
            match scene.dice.roll(350) {
                0 => time.0 += 1001,
                1 => time.1 += 1001,
                2 | 6..30 => time = (time.0 + 1000, time.1 + 1000),
                3 => time.1 -= 1,
                4 => {}
                5 => {
                    analyser.restart();
                    naive.last = None;
                }
                _ => time = (time.0 + 200, time.1 + 200),
            }
            let bytes = scene.next();
            let (kind, cells, mode, plain) = naive.push(&bytes, time);
            let report = analyser.push(frame(&bytes), at(time.0, time.1));
            let place = format!("seed {seed} frame {number}");
            assert_eq!((report.frame, report.mode), (number, mode), "{place}");
            assert_eq!(report.is_plain, plain, "{place}");
            let (got, got_cells) = match report.activity {
                Activity::WarmingUp => (Kind::Warm, None),
                Activity::LightStep(step) => (Kind::Step(step.cause), Some(step.changed)),
                Activity::Valid(v) => (
                    Kind::Valid {
                        settling: v.is_settling(),
                    },
                    Some(*v.cells()),
                ),
            };
            assert_eq!(got, kind, "{place}");
            if let Some(got) = got_cells {
                let got: Cells = got
                    .iter()
                    .map(|c| (c.column().into(), c.row().into()))
                    .collect();
                assert_eq!(got, cells, "{place}");
            }
            if let Activity::Valid(v) = report.activity {
                valid += 1;
                settling += usize::from(v.is_settling());
                wide += usize::from(v.is_wide_change());
                assert_eq!(v.is_wide_change(), cells.len() > 115, "{place}");
                for join in v.joined() {
                    let from = open.remove(&join.from).unwrap();
                    open.get_mut(&join.into).unwrap().extend(from);
                    joins += 1;
                }
                let mut left = if cells.len() > 115 {
                    Cells::new()
                } else {
                    cells
                };
                for blob in v.blobs() {
                    let own: Cells = blob
                        .cells()
                        .iter()
                        .map(|c| (c.column().into(), c.row().into()))
                        .collect();
                    // Exactly the connected part of what is left.
                    let mut part: Cells = own.iter().take(1).copied().collect();
                    loop {
                        let bigger: Cells = grown(&part).intersection(&left).copied().collect();
                        if bigger == part {
                            break;
                        }
                        part = bigger;
                    }
                    assert_eq!(own, part, "{place}");
                    left.retain(|c| !own.contains(c));
                    open.entry(blob.track()).or_default().insert(blobs.len());
                    blobs.push((number, own));
                }
                assert!(left.is_empty(), "{place}");
            } else {
                match kind {
                    Kind::Warm => warm += 1,
                    Kind::Step(StepCause::Brightness) => steps += 1,
                    _ => switches += 1,
                }
            }
            for end in report.ended {
                let own = open.remove(&end.id).unwrap();
                assert_eq!(
                    own.iter().map(|&i| blobs[i].0).min(),
                    Some(end.first),
                    "{place}"
                );
                assert_eq!(
                    own.iter().map(|&i| blobs[i].0).max(),
                    Some(end.last),
                    "{place}"
                );
                if matches!(kind, Kind::Valid { .. }) {
                    assert_eq!(number - end.last, 3, "{place}");
                }
                done.insert(own);
            }
            if !matches!(kind, Kind::Valid { .. }) {
                assert!(open.is_empty(), "{place}");
                tracks += check_tracks(&mut blobs, &mut done);
            }
        }
        // Ends the tracks that are still open, so that they are compared too.
        analyser.restart();
        let last = scene.next();
        for end in analyser.push(frame(&last), at(0, 0)).ended {
            done.insert(open.remove(&end.id).unwrap());
        }
        assert!(open.is_empty(), "seed {seed}");
        tracks += check_tracks(&mut blobs, &mut done);
    }
    [valid, settling, warm, wide, steps, switches, joins, tracks]
}

/// Lone cells, each 25 levels off a grey picture, so that no neighbour of one
/// or two of them reaches 20 changed pixels.
fn lone(cells: impl Iterator<Item = (usize, usize)>) -> Vec<u8> {
    let mut out = vec![100; LUMA];
    for (n, (x, y)) in cells.enumerate() {
        let level = if n % 2 == 0 { 125 } else { 75 };
        for line in 0..10 {
            let start = (y * 10 + line) * W + x * 10;
            out[start..start + 10].fill(level);
        }
    }
    out.resize(FRAME_BYTES, 128);
    out
}

fn warmed() -> (MotionAnalyser, u64) {
    let mut analyser = MotionAnalyser::new();
    let grey = lone([].into_iter());
    for n in 0..25 {
        analyser.push(frame(&grey), at(n * 200, n * 200));
    }
    (analyser, 25)
}

#[test]
fn one_snake_joins_a_hundred_tracks_in_one_frame_without_losing_any() {
    let (mut analyser, mut n) = warmed();
    let dots = || {
        (0..24)
            .step_by(2)
            .flat_map(|y| (0..32).step_by(2).map(move |x| (x, y)))
    };
    let mut ids = BTreeSet::new();
    let bytes = lone(dots().take(112));
    let report = analyser.push(frame(&bytes), at(n * 200, n * 200));
    let Activity::Valid(v) = report.activity else {
        panic!("no result")
    };
    ids.extend(v.blobs().iter().map(Blob::track));
    assert_eq!(ids.len(), 112);
    n += 1;
    // Three full lines between the dots touch all of the first 6 rows.
    let mut bytes = vec![100_u8; LUMA];
    for (row, level) in [(1, 130), (5, 70), (9, 130)] {
        bytes[row * 10 * W..(row + 1) * 10 * W].fill(level);
    }
    bytes.resize(FRAME_BYTES, 128);
    let report = analyser.push(frame(&bytes), at(n * 200, n * 200));
    let Activity::Valid(v) = report.activity else {
        panic!("no result")
    };
    let mut left = ids.clone();
    for join in v.joined() {
        assert!(join.into < join.from);
        assert!(left.contains(&join.into));
        assert!(left.remove(&join.from), "joined twice");
    }
    for blob in v.blobs() {
        assert!(left.contains(&blob.track()), "the id that stays");
    }
    assert!(v.joined().len() >= 90, "{}", v.joined().len());
    // Whatever is open ends exactly once.
    let mut ended = BTreeSet::new();
    analyser.restart();
    let report = analyser.push(frame(&bytes), at(n * 200, n * 200));
    for end in report.ended {
        assert!(ended.insert(end.id));
    }
    assert_eq!(ended, left);
}

#[test]
fn a_camera_that_blinks_between_its_modes_never_gives_a_calm_frame() {
    let (mut analyser, start) = warmed();
    let mut bytes = lone([].into_iter());
    for n in start..start + 6 {
        bytes[LUMA..].fill(if n % 2 == 0 { 128 } else { 126 });
        let report = analyser.push(frame(&bytes), at(n * 200, n * 200));
        assert!(matches!(report.activity, Activity::LightStep(_)), "{n}");
    }
}

#[test]
fn the_largest_times_neither_panic_nor_give_a_result() {
    let mut analyser = MotionAnalyser::new();
    let grey = lone([].into_iter());
    for n in 0..30_u64 {
        let time = if n % 2 == 0 {
            at(u64::MAX, 0)
        } else {
            at(0, u64::MAX)
        };
        let report = analyser.push(frame(&grey), time);
        assert_eq!(report.activity, Activity::WarmingUp, "{n}");
    }
}
