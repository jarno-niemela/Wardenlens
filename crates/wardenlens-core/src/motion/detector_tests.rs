//! The two halves together: the same reports as the analyser of #814, and what
//! follows a frame that is never finished.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::sync::LazyLock;

use super::reference_814::OldAnalyser;
use super::scene::{Dice, Picture, block, union};
use super::*;
use crate::time::{DurationMs, MonoMs};

/// The detector and the analyser of #814, which see the same.
#[derive(Clone)]
struct Pair {
    new: MotionAnalyser,
    old: OldAnalyser,
    /// What is tested, for the message of a failure.
    place: String,
    media: u64,
    arrival: u64,
}

/// A report without the tracks. Those of the reference go on in a frame that
/// the detector never finished.
#[derive(Debug, PartialEq)]
struct Told {
    frame: u64,
    mode: Mode,
    light: (bool, u16, bool, bool),
    cells: Result<(CellSet, bool), Option<LightStep>>,
}

impl From<Report<'_>> for Told {
    fn from(report: Report<'_>) -> Self {
        Self {
            frame: report.frame,
            mode: report.mode,
            light: (
                report.is_plain,
                report.spread,
                report.is_step_while_settling,
                report.is_repeat,
            ),
            cells: match report.activity {
                Activity::WarmingUp => Err(None),
                Activity::LightStep(step) => Err(Some(step)),
                Activity::Valid(frame) => Ok((*frame.cells(), frame.is_settling())),
            },
        }
    }
}

impl Pair {
    fn new() -> Self {
        Self {
            new: MotionAnalyser::new(),
            old: OldAnalyser::new(),
            place: String::new(),
            media: 0,
            arrival: 70_000,
        }
    }

    /// Past the warm-up in front of the wall.
    fn steady() -> Self {
        static STEADY: LazyLock<Pair> = LazyLock::new(|| {
            let mut pair = Pair::new();
            for _ in 0..25 {
                pair.see(&Picture::wall());
            }
            pair
        });
        STEADY.clone()
    }

    fn next_time(&mut self) -> FrameTime {
        self.media += 200;
        self.arrival += 200;
        FrameTime {
            media: DurationMs::from_millis(self.media),
            arrival: MonoMs::from_millis(self.arrival),
        }
    }

    /// Both must say the same, tracks included.
    fn see(&mut self, picture: &Picture) -> Report<'_> {
        let time = self.next_time();
        let report = self.new.push(picture.frame(), time);
        let expected = self.old.push(picture.frame(), time);
        assert_eq!(report, expected, "{}", self.place);
        report
    }

    /// The same without the tracks.
    fn see_told(&mut self, picture: &Picture) -> Told {
        let time = self.next_time();
        let told = Told::from(self.new.push(picture.frame(), time));
        assert_eq!(told, self.old.push(picture.frame(), time).into());
        told
    }

    /// A frame that the detector never finishes. To the reference it is one
    /// whose report nobody reads, with a restart after it. Returns the order.
    fn lose(&mut self, picture: &Picture, lose: fn(Pending<'_>)) -> Order {
        let time = self.next_time();
        let pending = self.new.analyser_mut().begin(picture.frame(), time);
        let order = pending.order();
        lose(pending);
        self.old.push(picture.frame(), time);
        self.old.restart();
        order
    }
}

/// The wall with a lamp over all of it: a light step.
fn lit() -> Picture {
    static LIT: LazyLock<Picture> = LazyLock::new(|| {
        let mut picture = Picture::wall();
        for x in (0..320).step_by(3) {
            let level = u8::try_from(230 - x / 2).unwrap();
            picture.fill(x, 0, 2, 240, level);
        }
        picture
    });
    LIT.clone()
}

fn with_block(mut picture: Picture, column: u8) -> Picture {
    picture.fill_cells(&block(column, 10, 3, 5), 20);
    picture
}

fn is_step(report: &Report<'_>) -> bool {
    matches!(report.activity, Activity::LightStep(_))
}

type Named<T> = (&'static str, T);

/// What can lie between two frames, besides nothing.
const HAPPENINGS: [Named<fn(&mut Pair)>; 7] = [
    ("nothing", |_| {}),
    ("media gap", |pair| pair.media += 801),
    ("arrival gap", |pair| pair.arrival += 801),
    ("clock back", |pair| pair.arrival -= 201),
    ("one second", |pair| {
        pair.media += 800;
        pair.arrival += 800;
    }),
    ("restart", |pair| {
        pair.new.restart();
        pair.old.restart();
    }),
    ("wrong size", |pair| {
        // It is no frame, so neither can be given it. Its time passes.
        assert!(Frame::try_from([0; FRAME_BYTES - 1].as_slice()).is_err());
        pair.next_time();
    }),
];

/// Compares the two over a random scene. Returns how often each kind of report
/// came: warm-up, light step, another one while settling, settling, steady; and
/// how often something happened right after a light step.
fn compare(seed: u32, frames: u32) -> [u32; 6] {
    let mut dice = Dice::new(seed);
    let mut pair = Pair::steady();
    let mut counts = [0; 6];
    let (mut is_lit, mut chroma, mut was_step) = (false, 128, false);
    for _ in 0..frames {
        if dice.roll(if was_step { 4 } else { 60 }) == 0 {
            let which = usize::try_from(1 + dice.roll(6)).unwrap();
            HAPPENINGS[which].1(&mut pair);
            counts[5] += u32::from(was_step);
        }
        is_lit ^= dice.roll(if was_step { 5 } else { 30 }) == 0;
        if dice.roll(40) == 0 {
            // Infrared, between the limits, or day.
            chroma = u8::try_from(128 + dice.roll(4)).unwrap();
        }
        let mut picture = if is_lit { lit() } else { Picture::wall() };
        for _ in 0..dice.roll(4) {
            let [x, y, width, height, level] = [320, 240, 90, 90, 256].map(|most| dice.roll(most));
            let [x, y, width, height] = [x, y, width, height].map(|v| usize::try_from(v).unwrap());
            picture.fill(x, y, width, height, u8::try_from(level).unwrap());
        }
        let picture = picture.noisy(&mut dice).with_chroma(chroma);
        let report = pair.see(&picture);
        was_step = is_step(&report);
        let kind = match report.activity {
            Activity::WarmingUp => 0,
            Activity::LightStep(_) => 1 + usize::from(report.is_step_while_settling),
            Activity::Valid(frame) => 4 - usize::from(frame.is_settling()),
        };
        counts[kind] += 1;
    }
    counts
}

/// 120,000 frames of 300 other scenes were compared once in the same way.
#[test]
fn a_random_scene_is_reported_as_by_the_analyser_of_814() {
    let counts = compare(90, 75);
    assert!(counts.iter().all(|&count| count > 0), "{counts:?}");
}

#[test]
fn whatever_follows_a_light_step_is_reported_as_by_the_analyser_of_814() {
    let step = with_block(lit(), 5);
    let mut settling = Pair::steady();
    assert!(is_step(&settling.see(&Picture::wall().with_chroma(140))));
    let mut warm = Pair::new();
    for _ in 0..3 {
        warm.see(&Picture::wall());
    }
    for (phase, before) in [
        ("steady", Pair::steady()),
        ("settling", settling),
        ("warm-up", warm),
    ] {
        for (name, happen) in HAPPENINGS {
            let mut pair = before.clone();
            pair.place = format!("{phase}, {name}");
            pair.see(&step);
            happen(&mut pair);
            pair.see(&with_block(lit(), 15));
            // Back to the wall: a wrong background would show here too.
            pair.see(&Picture::wall());
        }
    }
}

/// The order of the next frame, and a pair in that state.
fn before_each_order() -> [(Order, Pair); 4] {
    let mut reseed = Pair::steady();
    assert!(is_step(&reseed.see(&lit())));
    let mut settle = reseed.clone();
    settle.see(&lit());
    [
        (Order::Start, Pair::new()),
        (Order::Reseed, reseed),
        (Order::Settle, settle),
        (Order::Steady, Pair::steady()),
    ]
}

/// Ways for a frame never to be finished.
#[expect(
    clippy::forget_non_drop,
    reason = "the same as a drop today; it must stay safe if `Pending` ever implements `Drop`"
)]
const LOSSES: [Named<fn(Pending<'_>)>; 2] = [
    ("dropped", |pending| drop(pending)),
    ("forgotten", |pending| core::mem::forget(pending)),
];

#[test]
fn a_frame_that_is_never_finished_starts_a_warm_up_whatever_its_order() {
    for (order, before) in before_each_order() {
        for (name, lose) in LOSSES {
            let mut pair = before.clone();
            assert_eq!(pair.lose(&with_block(lit(), 9), lose), order);
            // Somebody walks: nothing may be said about it, above all not calm.
            for column in 0..3 {
                let told = pair.see_told(&with_block(lit(), column));
                assert_eq!(told.cells, Err(None), "{order:?} {name} {column}");
            }
        }
    }
}

#[test]
fn a_dropped_frame_costs_a_whole_warm_up() {
    let mut pair = Pair::steady();
    assert_eq!(pair.lose(&Picture::wall(), |p| drop(p)), Order::Steady);
    for frame in 26..51 {
        let told = pair.see_told(&lit());
        assert_eq!((told.frame, told.cells), (frame, Err(None)));
    }
    let told = pair.see_told(&with_block(lit(), 7));
    assert_eq!(told.cells, Ok((block(7, 10, 3, 5), false)));
}

#[test]
fn several_dropped_frames_in_a_row_cost_one_warm_up() {
    let mut pair = Pair::steady();
    let orders = [0; 4].map(|_| pair.lose(&lit(), |p| drop(p)));
    assert_eq!(
        orders,
        [Order::Steady, Order::Start, Order::Start, Order::Start]
    );
    let told = pair.see_told(&lit());
    // Their numbers are left out.
    assert_eq!((told.frame, told.cells), (29, Err(None)));
    for _ in 0..24 {
        assert_eq!(pair.see_told(&lit()).cells, Err(None));
    }
    assert_eq!(pair.see_told(&lit()).cells, Ok((CellSet::default(), false)));
}

#[test]
fn the_mode_of_a_dropped_frame_is_known() {
    let mut pair = Pair::steady();
    pair.lose(&Picture::wall().with_chroma(140), |p| drop(p));
    let between = Picture::wall().with_chroma_distance(60_000);
    assert_eq!(pair.see_told(&between).mode, Mode::Day);
}

#[test]
fn the_tracks_before_a_dropped_frame_end_in_the_next_report() {
    let mut pair = Pair::steady();
    pair.see(&with_block(Picture::wall(), 5));
    pair.lose(&with_block(Picture::wall(), 6), |p| drop(p));
    let time = pair.next_time();
    let report = pair.new.push(Picture::wall().frame(), time);
    let ended: Vec<_> = report.ended.iter().map(|t| (t.first, t.last)).collect();
    assert_eq!((report.frame, ended), (27, vec![(25, 25)]));
}

#[test]
fn a_light_step_says_whether_the_picture_still_settled() {
    let (wall, day) = (Picture::wall(), Picture::wall().with_chroma(140));
    for (first, second, cause) in [
        (&lit(), &wall, StepCause::Brightness),
        (&day, &wall, StepCause::ModeChange),
    ] {
        let mut pair = Pair::steady();
        let report = pair.see(first);
        assert!(is_step(&report) && !report.is_step_while_settling);
        // 15 frames settle, and the next one is steady.
        for frame in 1..=16 {
            if [1, 15, 16].contains(&frame) {
                let mut pair = pair.clone();
                let report = pair.see(second);
                assert!(
                    matches!(report.activity, Activity::LightStep(step) if step.cause == cause)
                );
                assert_eq!(
                    report.is_step_while_settling,
                    frame < 16,
                    "{cause:?} {frame}"
                );
            }
            assert!(!pair.see(first).is_step_while_settling);
        }
    }
}

#[test]
fn no_frame_of_a_warm_up_is_a_step_while_settling() {
    let mut pair = Pair::new();
    for frame in 0..26 {
        let picture = if frame % 2 == 0 {
            lit()
        } else {
            Picture::wall()
        };
        let report = pair.see(&picture);
        assert_eq!(report.activity, Activity::WarmingUp);
        assert!(!report.is_step_while_settling, "{frame}");
    }
}

#[test]
fn debug_of_a_pending_frame_shows_no_picture() {
    let mut pair = Pair::steady();
    let time = pair.next_time();
    let picture = Picture::flat(77);
    let pending = pair.new.analyser_mut().begin(picture.frame(), time);
    let shown = format!("{pending:?}");
    assert!(shown.contains("order: Steady"), "{shown}");
    assert!(!shown.contains("77.0") && shown.len() < 1000, "{shown}");
}

/// Sets no method would give: all, none, lone cells, at the limits, and any.
fn cells_from_outside(dice: &mut Dice) -> CellSet {
    let first = |count: u32| {
        let count = usize::try_from(count).unwrap();
        Cell::all().take(count).collect()
    };
    match dice.roll(8) {
        0 => CellSet::default(),
        1 => first(768),
        2 => first(114 + dice.roll(4)),
        3 => first(383 + dice.roll(4)),
        // As many blobs as there can be.
        4 | 5 => {
            let start = u8::try_from(dice.roll(2)).unwrap();
            let is_lone = |cell: &Cell| cell.column() % 2 == start && cell.row().is_multiple_of(2);
            Cell::all().filter(is_lone).take(115).collect()
        }
        _ => {
            let rare = 1 + dice.roll(30);
            Cell::all().filter(|_| dice.roll(rare) == 0).collect()
        }
    }
}

#[test]
fn any_cells_from_outside_are_safe_and_bounded() {
    let (mut analyser, mut dice) = (Analyser::new(), Dice::new(5));
    let memory = analyser.capacities();
    let grey = Picture::flat(100);
    let (mut most_blobs, mut steps) = (0, 0);
    for number in 0..140 {
        // Light steps without end would keep the warm-up from ending.
        let cells = match number {
            5..30 => CellSet::default(),
            _ => cells_from_outside(&mut dice),
        };
        let time = FrameTime {
            media: DurationMs::from_millis(number * 200),
            arrival: MonoMs::from_millis(number * 200),
        };
        let report = analyser.begin(grey.frame(), time).finish(cells);
        assert_eq!(report.frame, number);
        match report.activity {
            Activity::WarmingUp => {}
            Activity::LightStep(step) => {
                assert_eq!(step.changed, cells);
                assert!(cells.len() > 384);
                steps += 1;
            }
            Activity::Valid(frame) => {
                assert!(number >= 25 && cells.len() <= 384);
                assert_eq!(*frame.cells(), cells);
                let blobs: Vec<CellSet> = frame.blobs().iter().map(|b| *b.cells()).collect();
                let is_wide = cells.len() > 115;
                let expected = if is_wide { CellSet::default() } else { cells };
                assert_eq!(union(&blobs), expected);
                most_blobs = most_blobs.max(blobs.len());
            }
        }
        assert_eq!(analyser.capacities(), memory, "{number}");
    }
    assert_eq!(most_blobs, 115);
    assert!(steps > 5, "{steps}");
}
