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

/// The judge knows when the last 225 frames arrived.
#[test]
fn an_event_that_is_told_too_late_is_doubt() {
    for (late, expected) in [(224, USUAL), (225, NONE), (300, NONE)] {
        let mut stage = Stage::ready(plant_mask());
        stage.play(&plant(320));
        stage.open_after(1, stage.now - late * FRAME_MS, stage.now);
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
    stage.play(&[QUIET; 2]);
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
    // The frame that arrives 0.4 s after the close is the last one.
    let shown = |after: usize| [&vec![QUIET; 7 + after][..], &[area(20.0, 5.0, 3, 3)]].concat();
    assert_eq!(end(&shown(2)), NONE);
    assert_eq!(end(&shown(3)), USUAL, "what comes later is another event");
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
    assert_eq!(a.judge.arrivals.len(), 225);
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
                    Change::Opened => {
                        let times = self.engine.open_times(&camera(), id(event)).unwrap();
                        let judge = &mut self.stage.judge;
                        judge.open(id(event), times, CAMERA, &mut self.stage.out);
                    }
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
                    complete: false,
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

    fn lose_source(&mut self, ms: u64) {
        let (camera, source) = (camera(), EventSource::Cgi);
        let at = Self::at(ms);
        self.step(ms, EngineInput::Lost { camera, source, at });
    }

    /// Wind with an event every 5.6 s, until one had to wait for a token and is
    /// over. The next token is 10 s away then, less the frames since.
    fn use_all_tokens(&mut self) {
        let mut signals = 0;
        while self.engine.counters().pending_opens == 0 {
            signals += 1;
            assert!(signals < 100, "the bucket is never empty");
            self.signal(SignalState::Pulse);
            self.play(&plant(28));
        }
        self.play_until_opened(signals);
        self.play(&plant(1));
    }

    fn play_until_opened(&mut self, event: u64) {
        for _ in 0..60 {
            if self.log.iter().any(|t| t.event.id() == id(event)) {
                return;
            }
            self.play(&plant(1));
        }
        panic!("event {event} did not open in 12 s");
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

/// A filtered event of the greatest length is followed by another one at once, and
/// no frame is between them: it starts when the first one closes.
#[test]
fn the_next_event_of_endless_wind_starts_where_the_last_one_closed() {
    let mut service = Service::new(60);
    service.play(&plant(20));
    service.signal(SignalState::Active);
    service.play(&plant(320));
    let times = |event| service.engine.open_times(&camera(), id(event)).unwrap();
    let length = DurationMs::from_secs(60);
    assert_eq!(times(2), at_once(times(1).started.saturating_add(length)));
    assert_eq!(service.engine.open_times(&camera(), id(3)), None);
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

/// The bucket of the engine is empty, so the next event opens over 6 s after
/// its first activity. Only that activity is a person; at the open the plant moves.
/// The activity stops at once, so that the event opens and closes in one step, or
/// it goes on.
#[test]
fn an_event_that_waited_for_a_token_is_judged_from_its_start() {
    for state in [SignalState::Pulse, SignalState::Active] {
        for (person, expected) in [(true, REAL), (false, USUAL)] {
            let mut service = Service::new(60);
            service.use_all_tokens();
            let from = service.log.len();
            let event = service.log.last().unwrap().event.id().get() + 1;
            service.signal(state);
            assert_eq!(service.log.len(), from, "it waits");
            let shown = |_| area(20.0, 5.0, 2, 4);
            service.play(&plant_and(10, |k| if person { shown(k) } else { QUIET }));
            service.play_until_opened(event);
            let waited = service.engine.open_times(&camera(), id(event)).unwrap();
            let wait = waited.opened.saturating_duration_since(waited.started);
            assert!(wait > DurationMs::from_secs(6), "{wait:?}");
            let new = &service.log[from..];
            let is_one_step = new.iter().take(2).any(|t| t.change == Change::Closed);
            assert_eq!(is_one_step, matches!(state, SignalState::Pulse));
            service.play(&plant(20));
            assert_eq!(service.verdict(event), expected, "{state:?}");
        }
    }
}

/// More activity while it waits belongs to the same event, and its start stays.
#[test]
fn activity_that_joins_a_waiting_event_does_not_move_its_start() {
    let mut service = Service::new(60);
    service.use_all_tokens();
    let event = service.log.last().unwrap().event.id().get() + 1;
    let started = service.stage.now;
    service.signal(SignalState::Pulse);
    service.play(&plant_and(5, |_| area(20.0, 5.0, 2, 4)));
    for _ in 0..3 {
        service.play(&plant(8));
        service.signal(SignalState::Pulse);
    }
    service.play(&plant(40));
    let times = service.engine.open_times(&camera(), id(event)).unwrap();
    assert_eq!(times.started, MonoMs::from_millis(started));
    assert_eq!(service.verdict(event), REAL);
}

/// The deadline of 10 s counts from the open, not from the start.
#[test]
fn a_waiting_event_has_10_s_from_its_open() {
    for (after_open, expected) in [(9_800, USUAL), (10_000, NONE)] {
        let mut stage = Stage::ready(plant_mask());
        let opened = stage.now + 30_000;
        stage.play(&[QUIET; 151]);
        stage.open_after(1, opened - 30_000, opened);
        let last = opened + after_open;
        while stage.now + 2 * FRAME_MS < last {
            stage.play(&[QUIET]);
        }
        stage.play(&[plant_frame(); 3]);
        assert_eq!(stage.verdict(1), expected);
    }
}

fn plant_frame() -> CellSet {
    area(5.0, 10.0, 3, 3)
}

/// The connection drops just after the first signal, but the video goes on. A
/// picture can be 0.4 s older than its arrival.
#[test]
fn somebody_who_is_seen_just_after_a_source_was_lost_is_not_hidden() {
    for (frames, expected) in [(2, NONE), (3, USUAL)] {
        let mut service = Service::new(60);
        service.play(&plant(20));
        service.signal(SignalState::Active);
        assert_eq!(service.verdict(1), USUAL);
        service.lose_source(service.stage.now);
        assert_eq!(service.log.last().unwrap().change, Change::Closed);
        service.play(&plant(frames));
        service.play(&plant_and(1, |_| area(20.0, 5.0, 2, 4)));
        assert_eq!(service.verdict(1), expected, "after {frames} frames");
    }
}

/// Usual motion after its start must not decide it before its open is seen.
#[test]
fn a_waiting_event_is_not_judged_before_the_frames_reach_its_open() {
    let mut stage = Stage::ready(plant_mask());
    let started = stage.now;
    stage.play(&plant(20));
    stage.open_after(1, started, stage.now + 2 * FRAME_MS);
    assert_eq!(stage.verdict(1), PENDING);
    stage.play(&plant(1));
    assert_eq!(stage.verdict(1), USUAL);
}

/// Somebody goes through the plant just before the event, so it is shown and
/// latches the source if the camera reports motion without a break. That is what
/// happens without any analysis as well, and it ends in the same way.
#[test]
fn an_event_just_after_a_passer_by_latches_as_without_analysis() {
    let mut service = Service::new(60);
    let policy = EnginePolicy::new(DurationMs::from_secs(5), DurationMs::from_secs(60));
    let mut bare = (Engine::new(policy.unwrap(), id(1)), Vec::new());
    let mut signal = |service: &mut Service, state| {
        let at = Service::at(service.stage.now);
        let signal = RawSignal::new(camera(), EventKind::Motion, EventSource::Cgi, state, at);
        bare.0.step(EngineInput::Signal(signal), &mut bare.1);
        service.signal(state);
        [&service.engine, &bare.0].map(|engine| engine.latched().count())
    };
    let through = |k| area(f64::from(u32::try_from(k).unwrap()) / 2.0, 10.0, 2, 4);
    service.play(&plant(20));
    service.play(&plant_and(18, through));
    service.play(&plant(20));
    assert_eq!(signal(&mut service, SignalState::Active), [0, 0]);
    service.play(&plant(310));
    assert_eq!(service.verdict(1), NONE);
    assert_eq!(signal(&mut service, SignalState::Active), [1, 1]);
    assert_eq!(signal(&mut service, SignalState::Inactive), [0, 0]);
    signal(&mut service, SignalState::Active);
    service.play(&plant(10));
    assert_eq!(service.verdict(2), USUAL);
}
