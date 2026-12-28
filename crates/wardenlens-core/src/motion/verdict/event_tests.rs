//! When an event is judged, and by which frames (ADR 0017 sections 5 and 6).
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::grid::CellSet;
use super::super::mask::scenes::{QUIET, area};
use super::stage::*;
use super::*;
use crate::camera::CameraId;
use crate::events::{
    Arrival, Change, Engine, EngineInput, EnginePolicy, EventKind, EventSource, RawSignal,
    SignalState, Transition,
};
use crate::time::UnixMs;

const PENDING: Verdict = Verdict::Pending;

/// Two cells outside of the mask: real in 3 frames, nothing before.
fn person() -> CellSet {
    area(20.0, 5.0, 2, 1)
}

#[test]
fn usual_motion_before_the_open_gives_the_verdict_with_it() {
    let mut stage = Stage::ready(plant_mask());
    stage.play(&plant(3));
    stage.open(1);
    assert_eq!(stage.out.len(), 1);
    assert_eq!(stage.last(1), Some(Finding::UsualMotion));
}

/// The first of the 3 frames is 15 or 16 frames before the open.
#[test]
fn the_3_s_before_the_open_belong_to_the_event_and_no_more() {
    for (quiet, expected) in [(12, REAL), (13, PENDING)] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&[person(); 3]);
        stage.play(&vec![QUIET; quiet]);
        stage.open(1);
        assert_eq!(stage.verdict(1), expected, "{quiet} quiet frames");
    }
}

#[test]
fn an_event_waits_until_the_frames_reach_its_open() {
    for (ahead, expected) in [(200, USUAL), (201, PENDING), (900, PENDING)] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&plant(5));
        // The newest frame arrived 200 ms before `now`.
        stage.open_at(1, stage.now + ahead);
        assert_eq!(stage.verdict(1), expected, "{ahead} ms");
        stage.play(&plant(5));
        assert_eq!(stage.verdict(1), USUAL);
    }
}

/// While the event waits, frames go by. The look-back still ends at the open.
#[test]
fn the_look_back_is_counted_from_the_open_and_not_from_the_newest_frame() {
    let mut stage = Stage::ready(plant_mask());
    stage.play(&[person(); 3]);
    stage.play(&[QUIET; 7]);
    stage.open_at(1, stage.now + 5 * FRAME_MS);
    stage.play(&[QUIET; 3]);
    assert_eq!(stage.verdict(1), PENDING);
    stage.play(&[QUIET]);
    assert_eq!(stage.verdict(1), REAL);
}

#[test]
fn a_new_judge_needs_a_whole_look_back() {
    for (frames, expected) in [(0, NONE), (1, NONE), (15, NONE), (16, USUAL)] {
        let mut stage = Stage::new(plant_mask());
        stage.play(&plant(frames));
        stage.open(1);
        stage.play(&plant(20));
        assert_eq!(stage.verdict(1), expected, "after {frames} frames");
        assert_eq!(
            expected == NONE,
            stage.last(1) == Some(Finding::MissingFrames)
        );
    }
}

/// The judge knows when the last 25 frames arrived.
#[test]
fn an_event_that_is_told_too_late_is_doubt() {
    for (late, expected) in [(24, USUAL), (25, NONE), (30, NONE)] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&plant(40));
        stage.open_at(1, stage.now - late * FRAME_MS);
        assert_eq!(stage.verdict(1), expected, "{late} frames");
    }
}

#[test]
fn an_event_that_is_told_late_has_its_own_look_back() {
    for (quiet, expected) in [(12, REAL), (13, PENDING)] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&[person(); 3]);
        stage.play(&vec![QUIET; quiet + 6]);
        stage.open_at(1, stage.now - 6 * FRAME_MS);
        assert_eq!(stage.verdict(1), expected);
    }
}

/// The engine has given up after 10 s, so the judge does as well.
#[test]
fn usual_motion_that_comes_10_s_after_the_open_does_not_hide_the_event() {
    for (quiet, expected) in [(47, USUAL), (48, NONE)] {
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.play(&vec![QUIET; quiet]);
        assert_eq!(stage.verdict(1), PENDING);
        stage.play(&plant(30));
        assert_eq!(stage.verdict(1), expected, "after {quiet} quiet frames");
        stage.play(&[person(); 3]);
        assert_eq!(stage.verdict(1), REAL, "that is never too late");
    }
}

#[test]
fn an_event_without_evidence_is_given_up_10_s_after_its_open() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&[QUIET; 50]);
    assert_eq!(stage.verdict(1), PENDING, "9.8 s");
    stage.play(&[QUIET]);
    assert_eq!(stage.last(1), Some(Finding::NoEvidence));
}

#[test]
fn somebody_who_comes_during_a_long_filtered_event_makes_it_real_in_the_third_frame() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(3000));
    assert_eq!(stage.verdict(1), USUAL);
    let both = plant_and(3, |_| area(20.0, 5.0, 2, 4));
    stage.play(&both[..1]);
    assert_eq!(stage.verdict(1), NONE, "shown with the first frame");
    stage.play(&both[1..2]);
    assert_eq!(stage.verdict(1), NONE);
    stage.play(&both[2..]);
    assert_eq!(stage.verdict(1), REAL);
    assert_eq!(stage.out.len(), 3, "each change once");
    stage.play(&plant(10));
    stage.show(Shot::WarmUp);
    assert_eq!(stage.out.len(), 3, "real is final");
}

#[test]
fn an_event_without_evidence_ends_with_its_close() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&[QUIET; 10]);
    stage.close(1);
    assert_eq!(stage.verdict(1), PENDING, "the last frames are to come");
    stage.play(&[QUIET]);
    assert_eq!(stage.last(1), Some(Finding::NoEvidence));
}

/// The analysis is behind: the frames of the last 1.6 s come after the close.
#[test]
fn frames_that_arrived_before_the_close_still_count_after_it() {
    let end = |frames: &[CellSet]| {
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.play(&plant(10));
        stage.close_at(1, stage.now + 7 * FRAME_MS);
        stage.play(frames);
        stage.verdict(1)
    };
    let quiet = [QUIET; 5];
    assert_eq!(end(&[&quiet[..], &[person(); 3]].concat()), REAL);
    let after = [&quiet[..], &[QUIET; 3], &[area(20.0, 5.0, 3, 3)]].concat();
    assert_eq!(end(&after), USUAL, "what comes later is another event");
}

#[test]
fn a_filtered_event_whose_last_frames_are_missing_is_shown() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(10));
    stage.close_at(1, stage.now + 5 * FRAME_MS);
    stage.show(Shot::WarmUp);
    assert_eq!(stage.last(1), Some(Finding::MissingFrames));
}

/// The newest frame is 2 s old, or a little older.
#[test]
fn a_close_long_after_the_newest_frame_is_doubt_at_once() {
    for (extra, expected) in [(1800, USUAL), (1801, NONE), (4800, NONE)] {
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.play(&plant(10));
        stage.close_at(1, stage.now + extra);
        assert_eq!(stage.verdict(1), expected, "{extra}");
        // Pending events are the same: here nothing moved.
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.close_at(1, stage.now + extra);
        let is_doubt = stage.last(1) == Some(Finding::MissingFrames);
        assert_eq!(is_doubt, expected == NONE, "{extra}");
    }
}

#[test]
fn an_event_that_is_shown_already_is_not_reported_again_at_its_close() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&vec![person(); 5]);
    assert_eq!(stage.last(1), Some(Finding::MovedOutside));
    let before = stage.out.len();
    stage.close_at(1, stage.now + 9000);
    assert_eq!(stage.out.len(), before);
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.show(Shot::LightStep);
    stage.close_at(1, stage.now + 9000);
    assert_eq!(stage.last(1), Some(Finding::LightChange));
    assert_eq!(stage.out.len(), 1);
}

/// A person at the end of the first event is also in the look-back of the next.
#[test]
fn two_events_after_each_other_share_the_frames_between_them() {
    for (quiet, second) in [(5, REAL), (12, REAL), (13, PENDING), (40, PENDING)] {
        let mut stage = Stage::ready(plant_mask());
        stage.open(1);
        stage.play(&plant(20));
        stage.play(&[person(); 3]);
        assert_eq!(stage.verdict(1), REAL);
        stage.close(1);
        stage.play(&vec![QUIET; quiet]);
        stage.open(2);
        assert_eq!(stage.verdict(2), second, "{quiet} frames between");
    }
}

/// At `max_open` the engine closes an event and opens the next at once.
#[test]
fn a_person_at_the_change_from_one_event_to_the_next_makes_both_real() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(20));
    let change = stage.now + 2 * FRAME_MS;
    stage.close_at(1, change);
    stage.open_at(2, change);
    stage.play(&plant_and(1, |_| person()));
    assert_eq!((stage.verdict(1), stage.verdict(2)), (USUAL, USUAL));
    stage.play(&plant_and(2, |_| person()));
    assert_eq!((stage.verdict(1), stage.verdict(2)), (REAL, REAL));
}

#[test]
fn an_event_whose_close_was_not_told_ends_with_the_next_one() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.play(&plant(10));
    stage.open(2);
    stage.play(&plant(2));
    stage.play(&[person(); 3]);
    assert_eq!((stage.verdict(1), stage.verdict(2)), (USUAL, REAL));
}

#[test]
fn closing_an_unknown_event_does_nothing() {
    let mut stage = Stage::ready(plant_mask());
    stage.open(1);
    stage.close(7);
    stage.close_at(7, stage.now + 9000);
    stage.play(&plant(5));
    assert_eq!(stage.verdict(1), USUAL);
}

/// The frames stop, and the events do not. The 16th has no place.
#[test]
fn more_than_15_events_at_a_time_are_doubt() {
    let mut stage = Stage::ready(plant_mask());
    let at = stage.now + 900;
    for event in 1..=16 {
        stage.open_at(event, at);
    }
    for event in 1..=15 {
        assert_eq!(stage.verdict(event), PENDING, "{event}");
    }
    assert_eq!(stage.last(16), Some(Finding::MissingFrames));
    assert_eq!(stage.judge.events.capacity(), 15);
}

#[test]
fn cameras_do_not_share_anything() {
    let mut quiet = Stage::ready(plant_mask());
    let mut busy = Stage::ready(plant_mask());
    quiet.open(1);
    busy.open(1);
    for cells in plant_and(20, |_| person()) {
        busy.play(&[cells]);
        quiet.play(&plant(1));
    }
    assert_eq!((quiet.verdict(1), busy.verdict(1)), (USUAL, REAL));
}

/// Up to 115 single cells in changing places.
#[test]
fn the_memory_is_fixed_and_the_same_input_gives_the_same_result() {
    let run = || {
        let mut stage = Stage::ready(plant_mask());
        let mut dice = super::super::scene::Dice::new(8);
        for event in 1..10 {
            stage.open(event);
            for _ in 0..30 {
                let (x, y) = (dice.roll(2), dice.roll(2));
                let grid = (0..115_u32).filter_map(|n| {
                    let (column, row) = (n % 16 * 2 + x, n / 16 * 2 + y);
                    super::super::grid::Cell::new(
                        u8::try_from(column).ok()?,
                        u8::try_from(row).ok()?,
                    )
                });
                stage.play(&[grid.filter(|_| dice.roll(3) > 0).collect()]);
            }
        }
        stage
    };
    let (a, b) = (run(), run());
    assert_eq!(a.out, b.out);
    assert_eq!(a.judge.arrivals.len(), 25);
    let mut stage = a;
    assert_eq!(stage.judge.evidence.tracks().1, 460);
    stage.play(&[QUIET; 3]);
    assert_eq!(stage.judge.evidence.tracks(), (0, 460), "all have ended");
}

// ------------------------------------------------------------- with the engine

/// The judge and the engine of a camera, wired as the service will do it.
struct Service {
    stage: Stage,
    engine: Engine,
    told: usize,
    log: Vec<Transition>,
}

impl Service {
    fn new(max_open_s: u64) -> Self {
        let policy = EnginePolicy::new(DurationMs::from_secs(5), DurationMs::from_secs(max_open_s));
        Self {
            stage: Stage::ready(plant_mask()),
            engine: Engine::new(policy.unwrap(), id(1)),
            told: 0,
            log: Vec::new(),
        }
    }

    fn at(ms: u64) -> Arrival {
        Arrival {
            wall: UnixMs::new(1_700_000_000_000 + i64::try_from(ms).unwrap()).unwrap(),
            mono: MonoMs::from_millis(ms),
        }
    }

    /// One engine step at `ms`; the judge hears of opens and closes, and the
    /// engine of the judgements.
    fn step(&mut self, ms: u64, input: EngineInput) {
        let mut next = Some(input);
        while let Some(input) = next {
            let from = self.log.len();
            self.engine.step(input, &mut self.log);
            for transition in &self.log[from..] {
                let event = transition.event.id().get();
                match transition.change {
                    Change::Opened => self.stage.open_at(event, ms),
                    Change::Closed => self.stage.close_at(event, ms),
                    _ => {}
                }
            }
            next = self.stage.out.get(self.told).map(|judgement| {
                self.told += 1;
                EngineInput::Judged {
                    id: judgement.event,
                    camera: camera(),
                    verdict: judgement.verdict(),
                    at: Self::at(ms),
                }
            });
        }
    }

    fn signal(&mut self, state: SignalState) {
        let ms = self.stage.now;
        let (kind, source) = (EventKind::Motion, EventSource::Cgi);
        let signal = RawSignal::new(camera(), kind, source, state, Self::at(ms));
        self.step(ms, EngineInput::Signal(signal));
    }

    fn play(&mut self, frames: &[CellSet]) {
        for cells in frames {
            let ms = self.stage.now;
            self.stage.play(&[*cells]);
            let camera = camera();
            let at = Self::at(ms);
            self.step(ms, EngineInput::Analysis { camera, at });
            self.step(ms, EngineInput::Tick(at));
        }
    }

    fn verdict(&self, event: u64) -> Verdict {
        let mut log = self.log.iter().rev();
        let found = log.find(|t| t.event.id() == id(event)).unwrap();
        found.event.verdict()
    }
}

fn camera() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

#[test]
fn wind_that_never_stops_gives_filtered_events_until_somebody_comes() {
    let mut service = Service::new(60);
    service.play(&plant(20));
    service.signal(SignalState::Active);
    service.play(&plant(1000));
    for event in 1..=4 {
        assert_eq!(service.verdict(event), USUAL, "{event}");
    }
    service.play(&plant_and(3, |_| area(20.0, 5.0, 2, 4)));
    assert_eq!((service.verdict(3), service.verdict(4)), (USUAL, REAL));
    assert_eq!(service.engine.counters().verdicts_refused, 0);
    assert_eq!(service.engine.counters().verdicts_unknown_event, 0);
}

/// The engine keeps it as pending for 10 s and does not look at the frames; when
/// video comes back with usual motion, nothing may hide it.
#[test]
fn an_event_that_closed_while_the_frames_stood_still_is_shown() {
    let mut service = Service::new(60);
    service.signal(SignalState::Active);
    service.play(&[QUIET; 5]);
    service.signal(SignalState::Inactive);
    service.play(&[QUIET; 10]);
    // The frames stop. The close comes 5 s after the signal: 3.2 s later.
    let close = service.stage.now + 3000;
    service.step(close, EngineInput::Tick(Service::at(close)));
    assert_eq!(service.verdict(1), NONE);
    service.stage.now = close + 200;
    service.play(&plant(20));
    assert_eq!(service.verdict(1), NONE);
}
