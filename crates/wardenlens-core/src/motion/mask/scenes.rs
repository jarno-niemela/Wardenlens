//! Synthetic scenes for the tests of the mask, as cells per frame.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::constants::{COLUMNS, ROWS};
use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::super::scene::{Dice, union};
use super::super::track::Tracker;
use super::super::{Activity, Report, ValidFrame};
use super::MotionMask;
use super::constants::{BLOCK_HOURS, HOUR_SLOTS, SLOT_FRAMES};
use super::history::History;
use super::slot::{Finished, Hits, Slot};

/// What moves in each frame.
pub(in crate::motion) type Clip = Vec<CellSet>;

pub(in crate::motion) const QUIET: CellSet = CellSet::EMPTY;

/// A rectangle of cells whose corner is rounded down; the part outside the
/// picture is left out.
pub(in crate::motion) fn area(column: f64, row: f64, width: i32, height: i32) -> CellSet {
    let (left, top) = (column.floor() as i32, row.floor() as i32);
    let cells = (top..top + height).flat_map(|r| (left..left + width).map(move |c| (c, r)));
    cells
        .filter_map(|(c, r)| Cell::new(u8::try_from(c).ok()?, u8::try_from(r).ok()?))
        .collect()
}

pub(in crate::motion) fn overlap(a: &CellSet, b: &CellSet) -> CellSet {
    a.iter().filter(|cell| b.contains(*cell)).collect()
}

pub(in crate::motion) fn clip(frames: usize, at: impl Fn(f64) -> CellSet) -> Clip {
    (0..u32::try_from(frames).unwrap())
        .map(|k| at(f64::from(k)))
        .collect()
}

/// A random number from 0 to below 1.
pub(in crate::motion) fn random(dice: &mut Dice) -> f64 {
    f64::from(dice.roll(10_000)) / 10_000.0
}

pub(in crate::motion) fn between(dice: &mut Dice, low: f64, high: f64) -> f64 {
    low + (high - low) * random(dice)
}

/// Lays clips over `slots` quiet slots, each from its first frame on.
pub(in crate::motion) fn play(slots: usize, clips: &[(usize, Clip)]) -> Clip {
    let mut frames = vec![QUIET; slots * usize::from(SLOT_FRAMES)];
    for (first, clip) in clips {
        for (frame, cells) in frames[*first..].iter_mut().zip(clip) {
            frame.add(cells);
        }
    }
    frames
}

/// One slot with `times` clips, evenly spread.
pub(in crate::motion) fn spread(times: usize, mut next: impl FnMut() -> Clip) -> Clip {
    let clips: Vec<_> = (0..times)
        .map(|n| (110 + n * (1300 / times), next()))
        .collect();
    play(1, &clips)
}

/// Runs whole slots through the real tracks and returns the hits of each.
pub(in crate::motion) fn hits(frames: &[CellSet]) -> Vec<Hits> {
    let (mut tracker, mut slot) = (Tracker::new(), Slot::new());
    let mut slots = Vec::new();
    for (number, cells) in (0_u64..).zip(frames) {
        tracker.observe(number, cells);
        let frame = ValidFrame::for_test(*cells, false, tracker.blobs(), tracker.joined());
        let at = u16::try_from(number % u64::from(SLOT_FRAMES)).unwrap();
        slot.observe(number, &frame, at / 50, &QUIET);
        slot.end_tracks(tracker.ended(), number);
        if at + 1 == SLOT_FRAMES {
            slots.push(slot.finish().hits);
        }
    }
    slots
}

pub(super) fn hit_cells(hits: &Hits) -> CellSet {
    let cells = Cell::all().zip(hits.as_flattened());
    cells
        .filter(|(_, peak)| **peak > 0)
        .map(|(c, _)| c)
        .collect()
}

/// Lets time pass until the end of the last of `hours`, all by day. In each of
/// them the first `per_hour` slots have hits, taken from `slots` in turn.
pub(super) fn teach(history: &mut History, slots: &[Hits], hours: &[u32], per_hour: u8) {
    let mut supply = slots.iter().cycle();
    for hour in 0..=hours.iter().copied().max().unwrap() {
        for slot in 0..HOUR_SLOTS {
            if slot < per_hour && hours.contains(&hour) {
                history.train(Mode::Day, supply.next().unwrap());
            }
            history.next_slot(&CellSet::EMPTY);
        }
    }
}

pub(super) fn learned_from(slots: &[Hits], hours: &[u32], per_hour: u8) -> CellSet {
    *mask_from(slots, hours, per_hour).learned(Mode::Day)
}

/// The same as a whole mask, for the judge.
pub(in crate::motion) fn mask_from(slots: &[Hits], hours: &[u32], per_hour: u8) -> MotionMask {
    let mut history = History::new();
    teach(&mut history, slots, hours, per_hour);
    MotionMask::with_history(history)
}

/// Slots by day with these hits, for a mask that already has areas. 96 are a block.
pub(in crate::motion) fn live(mask: &mut MotionMask, slots: &[Hits]) {
    live_in(mask, Mode::Day, slots);
}

/// The same in one of the modes.
pub(in crate::motion) fn live_in(mask: &mut MotionMask, mode: Mode, slots: &[Hits]) {
    for hits in slots {
        let finished = Finished {
            hits: *hits,
            is_crowded: false,
            blocked: None,
        };
        let _ = mask.learn(mode, &finished, false);
    }
}

/// Ends this many blocks, the running one first. Nothing moves in them.
pub(in crate::motion) fn pass_blocks(mask: &mut MotionMask, blocks: u32) {
    for _ in 0..blocks {
        (mask.history.hour, mask.history.slot) = (BLOCK_HOURS - 1, HOUR_SLOTS - 1);
        live(mask, &[all_hit(0)]);
    }
}

/// A mask that has learned exactly `cells` by day, with one usual size.
pub(in crate::motion) fn mask_of(cells: &CellSet, size: u8) -> MotionMask {
    let mut hits = all_hit(0);
    for (cell, peak) in Cell::all().zip(hits.as_flattened_mut()) {
        *peak = if cells.contains(cell) { size } else { 0 };
    }
    mask_from(&[hits], &SEVEN_HOURS, 3)
}

/// More hours than section 4 asks for: 7 over 30 hours.
pub(in crate::motion) const SEVEN_HOURS: [u32; 7] = [0, 5, 10, 15, 20, 25, 30];

/// What people teach who come in 3 slots of each of [`SEVEN_HOURS`].
pub(super) fn traffic(frames: &[CellSet]) -> CellSet {
    learned_from(&hits(frames), &SEVEN_HOURS, 3)
}

/// Whether the judge would see nothing but usual motion: hardly a cell outside
/// the grown mask (section 5, R0 needs 3 frames), and something inside.
pub(super) fn is_hidden(learned: &CellSet, clip: &[CellSet]) -> bool {
    let area = learned.grown();
    let outside = clip.iter().filter(|c| overlap(c, &area) != **c).count();
    outside < 3 && clip.iter().any(|cells| !cells.is_empty())
}

/// Cloth of 3x3 cells that swings by one cell.
pub(in crate::motion) fn cloth(column: f64, frames: usize) -> Clip {
    clip(frames, |k| {
        area(column + (k / 2.0).floor() % 2.0, 10.0, 3, 3)
    })
}

/// A slot in which the cloth moves 8 times for 4 s.
pub(in crate::motion) fn windy(column: f64) -> Clip {
    let gusts: Vec<_> = (0..8).map(|n| (n * 150, cloth(column, 20))).collect();
    play(1, &gusts)
}

/// Each hour of three days in which it is windy for 12 hours.
pub(super) fn windy_days() -> Vec<u32> {
    (0..3)
        .flat_map(|day| (0..12).map(move |hour| day * 24 + hour))
        .collect()
}

/// A hedge in which branches of 2x2 cells move for 1 to 2 s, at random places
/// and on average every `every` seconds.
pub(in crate::motion) fn hedge(dice: &mut Dice, width: u32, every: f64) -> Clip {
    let mut clips = Vec::new();
    for first in 0..usize::from(SLOT_FRAMES) {
        if random(dice) < 0.2 / every {
            let column = f64::from(5 + dice.roll(width - 1));
            let row = f64::from(10 + dice.roll(3));
            let frames = 4 + dice.roll(7) as usize;
            clips.push((first, clip(frames, |_| area(column, row, 2, 2))));
        }
    }
    play(1, &clips)
}

/// Plants of 2x2 cells in a row, `apart` cells from centre to centre. Each
/// moves for 1 to 3 s and rests for `rest` s on average.
pub(super) fn plants(dice: &mut Dice, count: u32, apart: f64, rest: f64) -> Clip {
    let mut clips = Vec::new();
    for plant in 0..count {
        let column = 4.0 + f64::from(plant) * apart;
        let mut first = dice.roll(20) as usize;
        while first < usize::from(SLOT_FRAMES) {
            let frames = 4 + dice.roll(11) as usize;
            let sway = |k: f64| area(column + (k / 2.0).floor() % 2.0, 10.0, 2, 2);
            clips.push((first, clip(frames, sway)));
            first += frames + 3 + (between(dice, 0.0, 10.0 * rest) as usize);
        }
    }
    play(1, &clips)
}

/// Adds things of 1x4 cells that are seen in one frame, `rate` per frame.
pub(super) fn with_insects(dice: &mut Dice, mut frames: Clip, rate: f64) -> Clip {
    for cells in &mut frames {
        if random(dice) < rate {
            let (column, row) = (dice.roll(30), dice.roll(20));
            cells.add(&area(f64::from(column), f64::from(row), 1, 4));
        }
    }
    frames
}

/// Somebody of `width` x `height` cells walks behind a row of posts: of every
/// `seen + hidden` columns the first `seen` are visible.
pub(in crate::motion) fn behind_posts(
    (width, height): (i32, i32),
    (seen, hidden): (u8, u8),
    speed: f64,
) -> Clip {
    let gaps: CellSet = Cell::all()
        .filter(|cell| cell.column() % (seen + hidden) < seen)
        .collect();
    clip((36.0 / speed) as usize, |k| {
        overlap(&area(-4.0 + speed * k, 8.0, width, height), &gaps)
    })
}

/// Somebody crosses the picture and is seen only in the first `seen` of every
/// 10 frames, beginning at `phase`.
pub(in crate::motion) fn blinking_walker(speed: f64, seen: usize, phase: usize) -> Clip {
    let mut frames = clip((32.0 / speed) as usize, |k| area(speed * k, 8.0, 2, 5));
    for (k, cells) in frames.iter_mut().enumerate() {
        if (k + phase) % 10 >= seen {
            *cells = QUIET;
        }
    }
    frames
}

/// A camera: height in metres, tilt in degrees, focal length in pixels.
pub(in crate::motion) type Camera = (f64, f64, f64);

/// Somebody walks between `far` and `near` metres, towards or away from the
/// camera, each with another height, speed and lane. A cell is active when the
/// body covers 20 of its 100 pixels.
pub(in crate::motion) fn approach(dice: &mut Dice, camera: Camera, near: f64, far: f64) -> Clip {
    let (high, tilt, focal) = camera;
    let (tall, speed) = (between(dice, 1.6, 1.85), between(dice, 1.1, 1.6));
    let (lane, is_leaving) = (between(dice, -0.4, 0.4), dice.roll(2) == 0);
    let (sin, cos) = tilt.to_radians().sin_cos();
    clip(((far - near) / speed * 5.0) as usize, |k| {
        let walked = speed * k / 5.0;
        let away = if is_leaving {
            near + walked
        } else {
            far - walked
        };
        let row = |z: f64| {
            120.0 + focal * ((high - z) * cos - away * sin) / (away * cos + (high - z) * sin)
        };
        let deep = away * cos + (high - tall / 2.0) * sin;
        let middle = 160.0 + focal * (lane + 0.05 * (1.9 * k).sin()) / deep;
        let half = focal * 0.25 / deep;
        body(middle - half, middle + half, row(tall), row(0.0))
    })
}

fn body(left: f64, right: f64, top: f64, bottom: f64) -> CellSet {
    let covered = |from: f64, to: f64, cell: u8| {
        let start = f64::from(cell) * 10.0;
        (to.min(start + 10.0) - from.max(start)).max(0.0)
    };
    Cell::all()
        .filter(|cell| {
            covered(left, right, cell.column()) * covered(top, bottom, cell.row()) >= 20.0
        })
        .collect()
}

/// Plays frames to a mask as the analyser would report them.
pub(super) struct Player {
    pub(super) mask: MotionMask,
    tracker: Tracker,
    pub(super) next: u64,
}

impl Player {
    pub(super) fn new(mask: MotionMask) -> Self {
        Self {
            mask,
            tracker: Tracker::new(),
            next: 0,
        }
    }

    pub(super) fn show(
        &mut self,
        mode: Mode,
        cells: CellSet,
        is_settling: bool,
    ) -> Option<super::SlotEnd> {
        self.tracker.observe(self.next, &cells);
        let (blobs, joined) = (self.tracker.blobs(), self.tracker.joined());
        let frame = ValidFrame::for_test(cells, is_settling, blobs, joined);
        let report = Report {
            frame: self.next,
            mode,
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: self.tracker.ended(),
            activity: Activity::Valid(frame),
        };
        self.next += 1;
        self.mask.observe(&report)
    }

    /// A frame of a warm-up or light step: all tracks end.
    pub(super) fn show_nothing(
        &mut self,
        mode: Mode,
        activity: Activity<'_>,
    ) -> Option<super::SlotEnd> {
        self.tracker.end_all();
        let report = Report {
            frame: self.next,
            mode,
            is_plain: false,
            spread: 0,
            is_step_while_settling: false,
            is_repeat: false,
            ended: self.tracker.ended(),
            activity,
        };
        self.next += 1;
        self.mask.observe(&report)
    }

    /// Plays whole slots and returns how each ended.
    pub(in crate::motion) fn play(
        &mut self,
        mode: Mode,
        frames: &[CellSet],
    ) -> Vec<super::SlotEnd> {
        let ends = frames.iter().filter_map(|c| self.show(mode, *c, false));
        ends.collect()
    }
}

pub(super) fn all_hit(peak: u8) -> Hits {
    [[peak; COLUMNS]; ROWS]
}

pub(super) fn both(a: &[CellSet], b: &[CellSet]) -> Clip {
    a.iter().zip(b).map(|(a, b)| union(&[*a, *b])).collect()
}
