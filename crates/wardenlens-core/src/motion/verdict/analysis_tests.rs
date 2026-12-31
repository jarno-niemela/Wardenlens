//! Events that the analysis raised itself (ADR 0019 section 4): one cell that is
//! enough for R4, the two doubts that only such events have, and the whole chain
//! with [`MotionRules`] and the engine.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::super::analyser::MotionAnalyser;
use super::super::frame::FrameTime;
use super::super::grid::CellSet;
use super::super::mask::scenes::{QUIET, area, mask_of};
use super::super::rules::{MotionRules, MotionSignal, Reports};
use super::super::scene::{Dice, Picture, block, union};
use super::Sensitivity::{High, Low, Medium};
use super::stage::*;
use super::*;
use crate::camera::CameraId;
use crate::events::{
    Arrival, Change, Engine, EngineInput, EnginePolicy, EventKind, EventSource, EventSources,
    RawSignal, SignalState, Transition,
};
use crate::time::UnixMs;

const ALL: [RaisedBy; 5] = [
    CAMERA,
    BOTH,
    analysis(Low),
    analysis(Medium),
    analysis(High),
];

fn open(stage: &mut Stage, raised_by: RaisedBy) {
    let times = at_once(MonoMs::from_millis(stage.now));
    let out = &mut stage.out;
    stage.judge.open(id(1), times, raised_by, out);
}

/// A leaf: one cell inside the mask, in every other frame.
fn leaf(frame: usize) -> CellSet {
    if frame.is_multiple_of(2) {
        block(6, 11, 1, 1)
    } else {
        QUIET
    }
}

// ------------------------------------------------------- R4 with min(2, s)

/// The sources decide, whatever sensitivity comes with them.
#[test]
fn the_sources_say_who_raised_an_event() {
    for bits in 1..=7 {
        let sources = EventSources::from_bits(bits).unwrap();
        for sensitivity in [Low, Medium, High] {
            let raised_by = RaisedBy::of(sources, sensitivity);
            assert!(!raised_by.is_ours() && raised_by.inside_cells() == 2);
            let raised_by = RaisedBy::of(sources.with(EventSource::Analysis), sensitivity);
            assert!(raised_by.is_ours() && raised_by.inside_cells() == 2);
        }
    }
    let cells = [Low, Medium, High].map(|sensitivity| {
        let raised_by = analysis(sensitivity);
        assert!(raised_by.is_ours());
        raised_by.inside_cells()
    });
    assert_eq!(cells, [2, 2, 1]);
}

#[test]
fn a_plant_is_filtered_whoever_raised_the_event() {
    for raised_by in ALL {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, raised_by);
        stage.play(&plant(60));
        assert_eq!(stage.verdict(1), USUAL, "{raised_by:?}");
    }
}

#[test]
fn one_cell_is_enough_only_for_the_analysis_at_high_sensitivity() {
    for raised_by in ALL {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, raised_by);
        for frame in 0..5 {
            assert_eq!(stage.verdict(1), Verdict::Pending, "{frame}");
            stage.play(&[leaf(frame)]);
        }
        let is_high = raised_by == analysis(High);
        let expected = if is_high { USUAL } else { Verdict::Pending };
        assert_eq!(stage.verdict(1), expected, "{raised_by:?}: 3 frames");
        for frame in 5..60 {
            stage.play(&[leaf(frame)]);
        }
        let expected = if is_high { USUAL } else { NONE };
        assert_eq!(stage.verdict(1), expected, "{raised_by:?}");
    }
}

/// The look-back ends 15 frames before the event, as for every other one.
#[test]
fn one_cell_counts_from_the_first_frame_of_the_event_on() {
    for (before, expected) in [(15, USUAL), (16, Verdict::Pending)] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&[leaf(0); 3]);
        stage.play(&vec![QUIET; before - 3]);
        open(&mut stage, analysis(High));
        stage.play(&[QUIET]);
        assert_eq!(stage.verdict(1), expected, "{before}");
    }
}

#[test]
fn tracks_of_one_cell_that_join_have_the_frames_of_both() {
    let mut stage = Stage::ready(plant_mask());
    open(&mut stage, analysis(High));
    stage.play(&[block(4, 10, 1, 1), block(7, 10, 1, 1)]);
    assert_eq!(stage.verdict(1), Verdict::Pending);
    stage.play(&[block(5, 10, 2, 1)]);
    assert_eq!(stage.verdict(1), USUAL);
}

/// A frame in which the track is wholly outside is not one of the three.
#[test]
fn only_cells_inside_the_mask_count_for_usual_motion() {
    for (column, expected) in [(9, USUAL), (10, Verdict::Pending)] {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, analysis(High));
        stage.play(&[block(9, 12, 1, 1); 2]);
        stage.play(&[block(column, 12, 1, 1)]);
        assert_eq!(stage.verdict(1), expected, "{column}");
    }
}

/// Something outside is as real or doubtful as ever.
#[test]
fn high_sensitivity_hides_nothing_outside_the_mask() {
    for (cells, frames, expected) in [(2, 3, REAL), (1, 3, NONE), (3, 1, NONE), (1, 2, USUAL)] {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, analysis(High));
        stage.play(&[leaf(0); 3]);
        for _ in 0..frames {
            stage.play(&[union(&[leaf(0), block(20, 4, cells, 1)])]);
        }
        assert_eq!(stage.verdict(1), expected, "{cells} cells, {frames} frames");
    }
}

// ------------------------------------------------ a second source joins

#[test]
fn a_camera_that_joins_brings_the_two_cells_back() {
    let mut stage = Stage::ready(plant_mask());
    open(&mut stage, analysis(High));
    stage.play(&[leaf(0); 5]);
    assert_eq!(stage.verdict(1), USUAL);
    stage.judge.join(id(2), BOTH, &mut stage.out);
    assert_eq!(stage.verdict(1), USUAL, "another event");
    stage.judge.join(id(1), BOTH, &mut stage.out);
    assert_eq!(stage.last(1), Some(Finding::NoEvidence));
    assert_eq!(stage.verdict(1), NONE);
    // For good, unless it is real.
    let told = stage.out.len();
    stage.play(&plant(20));
    stage.judge.join(id(1), BOTH, &mut stage.out);
    assert_eq!(stage.out.len(), told);
    stage.play(&[block(20, 4, 2, 1); 3]);
    assert_eq!(stage.verdict(1), REAL);
}

#[test]
fn a_join_leaves_what_holds_for_both() {
    // A plant stays hidden, also long after the 10 s in which R4 is decided.
    for frames in [5, 80] {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, analysis(High));
        stage.play(&plant(frames));
        let told = stage.out.len();
        stage.judge.join(id(1), BOTH, &mut stage.out);
        stage.play(&plant(20));
        assert_eq!((stage.out.len(), stage.verdict(1)), (told, USUAL));
    }
    // One that is still being judged goes on, with the limit for both.
    let mut stage = Stage::ready(plant_mask());
    open(&mut stage, analysis(High));
    stage.play(&[leaf(0); 2]);
    stage.judge.join(id(1), BOTH, &mut stage.out);
    stage.play(&[leaf(0); 2]);
    assert_eq!(stage.out, []);
    stage.play(&plant(3));
    assert_eq!(stage.verdict(1), USUAL);
}

// ------------------------------- doubt (a): only the raising method saw it

pub(super) fn report(number: u64, activity: Activity<'_>) -> Report<'_> {
    Report {
        frame: number,
        mode: Mode::Day,
        is_plain: false,
        spread: 4_000,
        is_step_while_settling: false,
        is_repeat: false,
        ended: &[],
        activity,
    }
}

pub(super) fn valid(cells: CellSet) -> Activity<'static> {
    Activity::Valid(ValidFrame::for_test(cells, false, &[], &[]))
}

/// The average sees a plant; the raising method sees `cells`, in one frame.
fn with_detector(raised_by: RaisedBy, sensitivity: Sensitivity, cells: CellSet) -> Option<Finding> {
    let mut stage = Stage::ready(plant_mask());
    open(&mut stage, raised_by);
    stage.play(&plant(8));
    assert_eq!(stage.verdict(1), USUAL);
    let report = report(77, valid(cells));
    stage.show_with(Shot::Cells(plant(1)[0]), Some((&report, sensitivity)));
    stage.last(1)
}

#[test]
fn a_blob_outside_the_mask_that_only_the_detector_sees_is_doubt() {
    let usual = Some(Finding::UsualMotion);
    let doubt = Some(Finding::OnlyDetector);
    let table = [
        // The mask ends with column 9 and row 13.
        ("nothing", Medium, QUIET, usual),
        ("inside", Medium, block(8, 12, 2, 2), usual),
        ("one cell of it outside", Medium, block(9, 12, 2, 1), doubt),
        (
            "one empty cell apart",
            Medium,
            union(&[block(9, 12, 1, 1), block(11, 12, 1, 1)]),
            doubt,
        ),
        (
            "two empty cells apart",
            Medium,
            union(&[block(9, 12, 1, 1), block(12, 12, 1, 1)]),
            usual,
        ),
        ("too small to move", Low, block(20, 4, 3, 1), usual),
        ("large enough", Low, block(20, 4, 4, 1), doubt),
        ("one cell", Medium, block(20, 4, 1, 1), usual),
        ("one cell at high", High, block(20, 4, 1, 1), doubt),
        (
            "behind a plant",
            Low,
            union(&[plant(1)[0], block(20, 4, 2, 2)]),
            doubt,
        ),
        ("a wide change", Low, block(0, 0, 32, 5), doubt),
    ];
    for (name, sensitivity, cells, expected) in table {
        let found = with_detector(analysis(sensitivity), sensitivity, cells);
        assert_eq!(found, expected, "{name}");
    }
}

/// It belongs to its frame, so to the events with that frame.
#[test]
fn what_the_detector_sees_counts_from_its_own_frame_on() {
    for (frames, expected) in [(15, Finding::OnlyDetector), (16, Finding::UsualMotion)] {
        let mut stage = Stage::ready(plant_mask());
        let person = report(0, valid(block(20, 4, 2, 5)));
        stage.show_with(Shot::Cells(QUIET), Some((&person, Medium)));
        stage.play(&plant(frames - 1));
        open(&mut stage, analysis(Medium));
        stage.play(&plant(3));
        assert_eq!(stage.last(1), Some(expected), "{frames}");
    }
}

/// The verdicts on the events of cameras stay what they are.
#[test]
fn what_the_detector_sees_says_nothing_about_an_event_of_the_camera() {
    let person = block(20, 4, 2, 5);
    assert_eq!(
        with_detector(CAMERA, Medium, person),
        Some(Finding::UsualMotion)
    );
    assert_eq!(
        with_detector(BOTH, Medium, person),
        Some(Finding::OnlyDetector)
    );
    // Until the analysis joins it.
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    let person = report(0, valid(person));
    stage.show_with(Shot::Cells(QUIET), Some((&person, Medium)));
    stage.play(&plant(8));
    assert_eq!(stage.verdict(1), USUAL);
    stage.judge.join(id(1), BOTH, &mut stage.out);
    assert_eq!(stage.last(1), Some(Finding::OnlyDetector));
    assert_eq!(stage.verdict(1), NONE);
}

// ------------------------------------------ doubt (b): further light steps

/// What an event that opens `after` frames after `shot` ends with.
fn after_a_step(raised_by: RaisedBy, shot: Shot, after: usize) -> Option<Finding> {
    let mut stage = Stage::ready(plant_mask());
    stage.show(shot);
    stage.play(&plant(after));
    open(&mut stage, raised_by);
    stage.play(&plant(8));
    stage.last(1)
}

#[test]
fn a_further_light_step_is_a_doubt_of_its_own_for_the_analysis() {
    let (series, change) = (Some(Finding::LightSeries), Some(Finding::LightChange));
    for raised_by in ALL {
        let expected = if raised_by == CAMERA { change } else { series };
        assert_eq!(after_a_step(raised_by, Shot::FurtherStep, 1), expected);
        assert_eq!(after_a_step(raised_by, Shot::LightStep, 1), change);
    }
    assert_eq!(Finding::LightSeries.verdict(), NONE);
}

/// So an event that the engine opens at `max_open` begins without the doubt of the
/// one before.
#[test]
fn the_doubt_belongs_to_the_events_that_the_step_is_in() {
    let find = |after| after_a_step(analysis(Medium), Shot::FurtherStep, after);
    assert_eq!(find(14), Some(Finding::LightSeries), "in the look-back");
    assert_eq!(find(15), Some(Finding::UsualMotion));
}

#[test]
fn a_further_step_that_only_the_detector_sees_is_doubt() {
    for (is_further, expected) in [(true, Finding::LightSeries), (false, Finding::UsualMotion)] {
        let mut stage = Stage::ready(plant_mask());
        open(&mut stage, analysis(Medium));
        stage.play(&plant(8));
        let step = Activity::LightStep(LightStep {
            cause: StepCause::ModeChange,
            changed: block(0, 0, 32, 24),
        });
        let mut report = report(5, step);
        report.is_step_while_settling = is_further;
        stage.show_with(Shot::Cells(plant(1)[0]), Some((&report, Medium)));
        assert_eq!(stage.last(1), Some(expected));
    }
}

// ------------------------------------------------- rules, engine and judge

/// A camera without motion events of its own, wired as the service will do it.
pub(super) struct Chain {
    pub(super) rules: MotionRules,
    pub(super) judge: MotionJudge,
    pub(super) engine: Engine,
    mask: MotionMask,
    sensitivity: Sensitivity,
    pub(super) log: Vec<Transition>,
    findings: Vec<Finding>,
}

impl Chain {
    pub(super) fn new(mask: MotionMask, sensitivity: Sensitivity) -> Self {
        let policy = EnginePolicy::default();
        Self {
            rules: MotionRules::new(policy.hold()),
            judge: MotionJudge::new(),
            engine: Engine::new(policy, id(1)),
            mask,
            sensitivity,
            log: vec![],
            findings: vec![],
        }
    }

    pub(super) fn at(ms: u64) -> Arrival {
        Arrival {
            wall: UnixMs::new(1_700_000_000_000 + i64::try_from(ms).unwrap()).unwrap(),
            mono: MonoMs::from_millis(ms),
        }
    }

    pub(super) fn camera() -> CameraId {
        CameraId::new("cam-a").unwrap()
    }

    pub(super) fn step(&mut self, ms: u64, input: EngineInput) {
        let mut found = vec![];
        let from = self.log.len();
        self.engine.step(input, &mut self.log);
        for transition in &self.log[from..] {
            let event = transition.event.id();
            assert_eq!(
                transition.event.sources(),
                EventSources::of(EventSource::Analysis)
            );
            let raised_by = RaisedBy::of(transition.event.sources(), self.sensitivity);
            match transition.change {
                Change::Opened => {
                    let times = self.engine.open_times(&Self::camera(), event).unwrap();
                    self.judge.open(event, times, raised_by, &mut found);
                }
                Change::Closed => self.judge.close(event, MonoMs::from_millis(ms), &mut found),
                _ => {}
            }
        }
        self.tell(ms, &found);
    }

    pub(super) fn tell(&mut self, ms: u64, found: &[Judgement]) {
        for judgement in found {
            self.findings.push(judgement.finding);
            let input = EngineInput::Judged {
                id: judgement.event,
                camera: Self::camera(),
                verdict: judgement.verdict(),
                complete: judgement.is_complete,
                at: Self::at(ms),
            };
            self.step(ms, input);
        }
    }

    /// One frame: what the average says, and what the raising method says if it is
    /// another one.
    pub(super) fn see(&mut self, ms: u64, average: &Report<'_>, detector: Option<&Report<'_>>) {
        self.step(ms, EngineInput::Tick(Self::at(ms)));
        if !matches!(average.activity, Activity::WarmingUp) {
            let (camera, at) = (Self::camera(), Self::at(ms));
            self.step(ms, EngineInput::Analysis { camera, at });
        }
        // The judge first, then the event that the frame starts.
        let mut found = vec![];
        let at = MonoMs::from_millis(ms);
        let other = detector.map(|report| (report, self.sensitivity));
        self.judge
            .observe(average, other, at, &self.mask, &mut found);
        self.tell(ms, &found);
        let mut signals = vec![];
        let raising = detector.unwrap_or(average);
        self.rules
            .observe(raising, Self::at(ms), self.sensitivity, &mut signals);
        self.send(ms, signals);
    }

    /// Time without a frame.
    pub(super) fn wait(&mut self, ms: u64) {
        self.step(ms, EngineInput::Tick(Self::at(ms)));
        let mut signals = vec![];
        self.rules
            .tick(Self::at(ms), Reports::AllRead, &mut signals);
        self.send(ms, signals);
    }

    fn send(&mut self, ms: u64, signals: Vec<MotionSignal>) {
        for signal in signals {
            let (camera, source) = (Self::camera(), EventSource::Analysis);
            let (state, at) = match signal {
                MotionSignal::Active(at) => (SignalState::Active, at),
                MotionSignal::Inactive(at) => (SignalState::Inactive, at),
                MotionSignal::Lost(at) => {
                    self.step(ms, EngineInput::Lost { camera, source, at });
                    continue;
                }
                MotionSignal::Connected(_) => continue,
            };
            let signal = RawSignal::new(camera, EventKind::Motion, source, state, at);
            self.step(ms, EngineInput::Signal(signal));
        }
    }

    /// The verdicts at the end, by event.
    pub(super) fn verdicts(&self) -> Vec<Verdict> {
        let opened = self.log.iter().filter(|t| t.change == Change::Opened);
        let last = |id| {
            self.log
                .iter()
                .rfind(|t| t.event.id() == id)
                .unwrap()
                .event
                .verdict()
        };
        opened.map(|t| last(t.event.id())).collect()
    }

    /// `average` and `detector` give the cells of each of 160 frames, after a time in
    /// which nothing moves and before one.
    fn play(mut self, average: impl Fn(usize) -> CellSet, detector: Option<Usual<'_>>) -> Self {
        let mut tracker = super::super::track::Tracker::new();
        for number in 0..300_usize {
            let shown = |cells: &dyn Fn(usize) -> CellSet| match number.checked_sub(40) {
                Some(frame) if frame < 160 => cells(frame),
                _ => QUIET,
            };
            let count = u64::try_from(number).unwrap();
            let cells = shown(&average);
            tracker.observe(count, &cells);
            let frame = ValidFrame::for_test(cells, false, tracker.blobs(), tracker.joined());
            let mut seen = report(count, Activity::Valid(frame));
            seen.ended = tracker.ended();
            let other = detector.map(|cells| report(count, valid(shown(cells))));
            self.see(count * FRAME_MS, &seen, other.as_ref());
        }
        self
    }
}

/// A clock text that is learned: 2 cells that change once a second.
fn clock(frame: usize) -> CellSet {
    if frame.is_multiple_of(5) {
        block(1, 1, 2, 1)
    } else {
        QUIET
    }
}

/// Somebody in the dark, whom only the flow sees.
fn walker(frame: usize) -> CellSet {
    match frame.checked_sub(60) {
        Some(since @ 0..40) => block(12 + u8::try_from(since / 4).unwrap(), 8, 2, 4),
        _ => QUIET,
    }
}

type Usual<'a> = &'a dyn Fn(usize) -> CellSet;

#[test]
fn a_person_whom_only_the_flow_sees_is_shown_beside_a_plant_or_a_clock() {
    let swaying = plant(160);
    let sway = |frame: usize| swaying[frame];
    let clock_mask = mask_of(&area(1.0, 1.0, 2, 1), 3);
    let table: [(&str, MotionMask, Usual<'_>); 2] = [
        ("plant", plant_mask(), &sway),
        ("clock", clock_mask, &clock),
    ];
    for (name, mask, usual) in table {
        let both = |frame| union(&[usual(frame), walker(frame)]);
        let chain =
            |detector: Usual<'_>| Chain::new(mask.clone(), Medium).play(usual, Some(detector));
        // Without him it is hidden, if it raises an event at all.
        let alone = chain(usual).verdicts();
        assert!(
            alone.iter().all(|verdict| *verdict == USUAL),
            "{name}: {alone:?}"
        );
        assert_eq!(alone.len(), usize::from(name == "plant"));
        let seen = chain(&both);
        assert!(
            seen.verdicts().contains(&NONE),
            "{name}: {:?}",
            seen.verdicts()
        );
        assert!(!seen.verdicts().contains(&USUAL), "{name}");
        assert!(seen.findings.contains(&Finding::OnlyDetector));
    }
}

#[test]
fn a_plant_of_one_cell_at_high_sensitivity_is_raised_and_filtered() {
    let leaf = |frame: usize| block(6, 11, u8::from(frame % 4 < 2), 1);
    let play = |sensitivity| {
        Chain::new(plant_mask(), sensitivity)
            .play(leaf, None)
            .verdicts()
    };
    assert_eq!(play(High), [USUAL]);
    assert_eq!(play(Medium), []);
}

/// 9 s under a lamp that toggles with every frame: all of them are light steps, so
/// nobody can be told from the light, and it must not be hidden as one.
#[test]
fn a_person_under_a_lamp_that_toggles_with_every_frame_is_shown() {
    let wall = Picture::wall().with_chroma(140);
    let mut lit = wall.clone();
    // Uneven, or the median would take it away.
    for column in 0..32_u8 {
        let lamp: CellSet = block(column, 0, 1, 24);
        lit.fill_cells(&lamp, 250 - 4 * column);
    }
    let mut dice = Dice::new(9);
    let walls = [&wall, &lit].map(|picture| picture.noisy(&mut dice));
    let (mut chain, mut analyser) = (Chain::new(plant_mask(), Medium), MotionAnalyser::new());
    let mut steps = 0;
    for number in 0..160_usize {
        let lamp = number.checked_sub(45).filter(|since| *since < 45);
        let mut picture = walls[lamp.map_or(0, |since| 1 - since % 2)].clone();
        if let Some(since) = lamp {
            picture.fill(40 + since * 5, 80, 25, 90, 20);
        }
        let ms = FRAME_MS * u64::try_from(number).unwrap();
        let time = FrameTime {
            media: DurationMs::from_millis(ms),
            arrival: MonoMs::from_millis(ms),
        };
        let report = analyser.push(picture.frame(), time);
        steps += usize::from(matches!(report.activity, Activity::LightStep(_)));
        chain.see(ms, &report, None);
    }
    assert!(steps >= 45, "{steps}");
    assert_eq!(chain.verdicts(), [NONE]);
    assert_eq!(chain.findings.first(), Some(&Finding::LightSeries));
    let start = chain.log[0].event.started_at().as_i64() - 1_700_000_000_000;
    assert_eq!(start, 46 * 200, "with the first step after the first");
}
