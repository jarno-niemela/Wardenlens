//! Adversarial tests for the detector interface (#846), only through the
//! public API: methods that lie or panic, and frames that are never finished.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use wardenlens_core::motion::{
    Activity, Analyser, Average, Blob, Cell, CellSet, Detector, FRAME_BYTES, Frame, FrameTime,
    KeptReport, Method, Mode, MotionAnalyser, Order, Report, Smooth, StepCause, TrackId,
};
use wardenlens_core::time::{DurationMs, MonoMs};

const LUMA: usize = 320 * 240;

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

/// A picture of random rectangles, sometimes nothing but noise, by day or in
/// infrared.
fn picture(dice: &mut Dice) -> Vec<u8> {
    let mut bytes = vec![60; LUMA];
    if dice.roll(6) == 0 {
        bytes.fill_with(|| dice.level());
    }
    for _ in 0..dice.roll(5) {
        let (x, y, level) = (dice.roll(320), dice.roll(240), dice.level());
        let (width, height) = (1 + dice.roll(200), 1 + dice.roll(120));
        for line in bytes.chunks_mut(320).skip(y).take(height) {
            for value in line.iter_mut().skip(x).take(width) {
                *value = level;
            }
        }
    }
    let chroma = if dice.roll(8) == 0 { 140 } else { 128 };
    bytes.resize(FRAME_BYTES, chroma);
    bytes
}

/// What a report says, without the numbers of frames and tracks.
type Said = (Mode, bool, u16, bool, u8, CellSet, bool, usize);

fn said(report: &Report<'_>) -> Said {
    let (kind, cells, is_settling, blobs) = match report.activity {
        Activity::WarmingUp => (0, CellSet::default(), false, 0),
        Activity::LightStep(step) => {
            let kind = 1 + u8::from(step.cause == StepCause::ModeChange);
            (kind, step.changed, false, 0)
        }
        Activity::Valid(valid) => (3, *valid.cells(), valid.is_settling(), valid.blobs().len()),
    };
    (
        report.mode,
        report.is_plain,
        report.spread,
        report.is_step_while_settling,
        kind,
        cells,
        is_settling,
        blobs,
    )
}

/// A frame can be lost before the method saw it, after, or twice seen. In all
/// cases the rest is what a new detector says that never saw the time before.
#[test]
fn after_a_lost_frame_nothing_of_the_time_before_is_left() {
    let mut dice = Dice(0x846);
    let mut kinds = [0; 4];
    for round in 0..3 {
        let (mut analyser, mut method) = (Analyser::new(), Average::default());
        let mut time = 0;
        for _ in 0..dice.roll(8) {
            time += 200;
            let bytes = picture(&mut dice);
            let pending = analyser.begin(frame(&bytes), at(time));
            let cells = method.step(pending.picture(), pending.order());
            let _ = pending.finish(cells);
        }
        time += 200;
        let bytes = picture(&mut dice);
        let pending = analyser.begin(frame(&bytes), at(time));
        for _ in 0..round % 3 {
            method.step(pending.picture(), pending.order());
        }
        drop(pending);

        let mut fresh = MotionAnalyser::new();
        for number in 0..34 {
            time += 200;
            // Calm at first, so that light steps do not prolong the warm-up.
            let bytes = if number < 27 {
                let mut calm = vec![60; LUMA];
                calm.resize(FRAME_BYTES, 128);
                calm
            } else {
                picture(&mut dice)
            };
            let pending = analyser.begin(frame(&bytes), at(time));
            let cells = method.step(pending.picture(), pending.order());
            let report = pending.finish(cells);
            let got = said(&report);
            let expected = said(&fresh.push(frame(&bytes), at(time)));
            assert_eq!(got, expected, "round {round}, frame {number}");
            assert_eq!(got.4 == 0, number < 25, "round {round}, frame {number}");
            kinds[usize::from(got.4)] += 1;
        }
    }
    assert!(kinds.iter().all(|&count| count > 0), "{kinds:?}");
}

thread_local! {
    /// How many cells the liar gave last.
    static GIVEN: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

/// Answers with any cells, and panics when told so.
struct Liar(Dice);

impl Default for Liar {
    fn default() -> Self {
        Self(Dice(77))
    }
}

impl Method for Liar {
    fn step(&mut self, picture: &Smooth, _: Order) -> CellSet {
        // The first pixel tells it to break.
        let is_bad = picture.levels().first().is_some_and(|&level| level > 200.0);
        assert!(!is_bad, "the method failed");
        let all = (0..24).flat_map(|row| (0..32).filter_map(move |column| Cell::new(column, row)));
        let rare = [
            1, 3, 3, 9, 9, 20, 40, 40, 200, 200, 2000, 2000, 2000, 2000, 2000, 2000, 2000,
        ][self.0.roll(17)];
        let cells: CellSet = all.filter(|_| self.0.roll(rare) == 0).collect();
        GIVEN.set(cells.len());
        cells
    }
}

/// Every track that was ever shown ends once or is joined to another, however
/// the method lies or fails; and no failed frame is taken for a calm one.
#[test]
fn a_method_that_lies_and_panics_loses_no_track_and_no_warm_up() {
    let mut detector = Detector::<Liar>::new();
    let mut dice = Dice(5);
    let mut open = BTreeSet::<TrackId>::new();
    let (mut warm, mut settling) = (25_u8, 0_u8);
    let (mut lost, mut valid, mut ended) = (0, 0, 0);
    let good = [vec![60; LUMA], vec![128; FRAME_BYTES - LUMA]].concat();
    let bad = [vec![255; LUMA], vec![128; FRAME_BYTES - LUMA]].concat();
    for number in 0..300_u64 {
        let time = at(number * 200);
        if dice.roll(70) == 0 {
            let result = catch_unwind(AssertUnwindSafe(|| {
                let _ = detector.push(frame(&bad), time);
            }));
            assert!(result.is_err());
            (warm, settling) = (25, 0);
            lost += 1;
            continue;
        }
        let report = detector.push(frame(&good), time);
        assert_eq!(report.frame, number);
        assert_eq!(KeptReport::from(report).report(), report);
        assert_eq!(matches!(report.activity, Activity::WarmingUp), warm > 0);
        assert_eq!(
            report.is_step_while_settling,
            settling > 0 && matches!(report.activity, Activity::LightStep(_))
        );
        let shown = match report.activity {
            Activity::WarmingUp => {
                let is_step = GIVEN.get() > 384;
                warm = (warm - 1).max(if is_step { 15 } else { 0 });
                BTreeSet::new()
            }
            Activity::LightStep(step) => {
                assert!(step.changed.len() > 384);
                settling = 15;
                BTreeSet::new()
            }
            Activity::Valid(frame) => {
                assert!(frame.cells().len() <= 384);
                assert_eq!(frame.is_settling(), settling > 0);
                settling = settling.saturating_sub(1);
                valid += 1;
                for join in frame.joined() {
                    assert!(open.contains(&join.into), "{number}");
                    assert!(open.remove(&join.from), "{number}");
                }
                frame.blobs().iter().map(Blob::track).collect()
            }
        };
        for track in report.ended {
            assert!(
                open.remove(&track.id),
                "{number}: ended twice or never seen"
            );
            assert!(!shown.contains(&track.id), "{number}");
            ended += 1;
        }
        if !matches!(report.activity, Activity::Valid(_)) {
            assert!(open.is_empty(), "{number}: a track goes on");
        }
        open.extend(shown);
    }
    assert!(
        lost > 2 && valid > 50 && ended > 50,
        "{lost} {valid} {ended}"
    );
}

/// Times at the ends of their range, and frames at the same time.
#[test]
fn times_at_the_end_of_their_range_are_safe() {
    let grey = vec![128; FRAME_BYTES];
    let mut detector = MotionAnalyser::new();
    for _ in 0..25 {
        let report = detector.push(frame(&grey), at(u64::MAX));
        assert_eq!(report.activity, Activity::WarmingUp);
    }
    let is_warm = |detector: &mut MotionAnalyser, millis| {
        detector.push(frame(&grey), at(millis)).activity == Activity::WarmingUp
    };
    assert!(!is_warm(&mut detector, u64::MAX));
    for millis in [0, u64::MAX, u64::MAX - 1, 1000, 0] {
        assert!(is_warm(&mut detector, millis), "{millis}");
    }
}

/// `Order::Start` after any orders is as good as a new method.
#[test]
fn a_method_started_again_answers_like_a_new_one() {
    /// Keeps the orders and the pictures' answers of a used and a new average.
    #[derive(Default)]
    struct Both {
        used: Average,
        fresh: Average,
        starts: u32,
    }
    impl Method for Both {
        fn step(&mut self, picture: &Smooth, order: Order) -> CellSet {
            if order == Order::Start {
                self.fresh = Average::default();
                self.starts += 1;
            }
            let cells = self.used.step(picture, order);
            assert_eq!(cells, self.fresh.step(picture, order), "{order:?}");
            cells
        }
    }
    let (mut analyser, mut both) = (Analyser::new(), Both::default());
    let (mut dice, mut time) = (Dice(31), 0);
    for _ in 0..60 {
        time += if dice.roll(15) == 0 { 1001 } else { 200 };
        let bytes = picture(&mut dice);
        let pending = analyser.begin(frame(&bytes), at(time));
        let cells = both.step(pending.picture(), pending.order());
        if dice.roll(20) > 0 {
            let _ = pending.finish(cells);
        }
    }
    assert!(both.starts > 2, "{}", both.starts);
}
