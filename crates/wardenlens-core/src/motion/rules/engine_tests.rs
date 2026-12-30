//! The rules against the real event engine (ADR 0007), wired as the service will
//! do it. The first 15 tests are those of the prototype in
//! `spikes/software-motion/rules`: 6 of the adversary of round 1 of #845, and from
//! round 2 on his too. `Cgi` stands in for the source `analysis` (#849): the engine
//! treats every channel alike.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use std::collections::BTreeSet;

use super::stage::*;
use super::*;
use crate::camera::CameraId;
use crate::events::{
    Change, EndReason, Engine, EngineInput, EnginePolicy, EventKind, EventSource, FilterReason,
    RawSignal, SignalState, Transition, Verdict,
};

const TICK: i64 = 250;
/// The quiet time, or 25 frames without a sight before `Lost`, and then the longest
/// wait for a start.
const LATEST_END: i64 = 5_000 + 120_000;
const HOLD_MS: i64 = 5_000;

/// What becomes of the source when `max_open` closes its event: it is latched, or
/// the event was filtered and its sources start a new one, with the next `Active` or
/// at once. The last two are stand-ins; [`Judge`] has the real thing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AtMax {
    Latches,
    Frees,
    Replaces,
}
const AT_MAX: [AtMax; 3] = [AtMax::Latches, AtMax::Frees, AtMax::Replaces];

struct Random(u64);

impl Random {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % sides
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[usize::try_from(self.roll(u64::try_from(from.len()).unwrap())).unwrap()]
    }
}

fn camera() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

fn signed(ms: u64) -> i64 {
    i64::try_from(ms).unwrap()
}

struct Task {
    at_max: AtMax,
    engine: Engine,
    stage: Stage,
    /// The task hears of a change this much later.
    lag: u64,
    hears: Option<u64>,
    /// Each transition with the time of its step.
    log: Vec<(u64, Transition)>,
    told: usize,
}

impl Task {
    fn new(hold_s: u64, max_open_s: u64) -> Self {
        let hold = DurationMs::from_secs(hold_s);
        let policy = EnginePolicy::new(hold, DurationMs::from_secs(max_open_s)).unwrap();
        let mut stage = Stage::new();
        stage.rules = MotionRules::new(hold);
        Self {
            at_max: AtMax::Latches,
            engine: Engine::new(policy, EventId::new(1).unwrap()),
            stage,
            lag: 0,
            hears: None,
            log: vec![],
            told: 0,
        }
    }

    fn usual() -> Self {
        Self::new(5, 600)
    }

    fn now(&self) -> u64 {
        self.stage.now
    }

    fn step(&mut self, input: EngineInput) {
        let mut out = Vec::new();
        self.engine.step(input, &mut out);
        if !out.is_empty() {
            self.hears = self.hears.or(Some(self.now() + self.lag));
        }
        let is_max = out
            .iter()
            .any(|t| t.change == Change::Closed && reason(t) == Some(EndReason::MaxDuration));
        let now = self.now();
        self.log.extend(out.into_iter().map(|t| (now, t)));
        if is_max && self.at_max != AtMax::Latches {
            self.signal(SignalState::Inactive, at(now));
        }
        if is_max && self.at_max == AtMax::Replaces {
            self.signal(SignalState::Active, at(now));
        }
    }

    fn signal(&mut self, state: SignalState, at: Arrival) {
        let (kind, source) = (EventKind::Motion, EventSource::Cgi);
        self.step(EngineInput::Signal(RawSignal::new(
            camera(),
            kind,
            source,
            state,
            at,
        )));
    }

    /// Sends what the rules said since the last time.
    fn send(&mut self) {
        while let Some(signal) = self.stage.out.get(self.told).copied() {
            self.told += 1;
            match signal {
                MotionSignal::Active(at) => self.signal(SignalState::Active, at),
                MotionSignal::Inactive(at) => self.signal(SignalState::Inactive, at),
                MotionSignal::Lost(at) => self.step(EngineInput::Lost {
                    camera: camera(),
                    source: EventSource::Cgi,
                    at,
                }),
                MotionSignal::Connected(_) => {}
            }
        }
    }

    /// The engine ticks before the frame `ms` from now, and the task hears.
    fn before(&mut self, ms: u64) {
        self.stage.now += ms;
        self.step(EngineInput::Tick(at(self.now())));
        if self.hears.is_some_and(|due| due <= self.now()) {
            self.hears = None;
            let open = open_events(&self.engine);
            self.stage.rules.follow(open, &mut self.stage.out);
            self.send();
        }
    }

    fn see(&mut self, picture: Picture) {
        self.before(FRAME_MS);
        self.stage.now -= FRAME_MS; // `Stage::see` adds it
        self.stage.see(picture);
        self.send();
    }

    fn frame(&mut self, moves: bool) {
        self.see(clear(if moves { moving() } else { STILL }));
    }

    fn frames(&mut self, count: u64, moves: bool) {
        for _ in 0..count {
            self.frame(moves);
        }
    }

    fn silence(&mut self, ms: u64) {
        for _ in 0..ms / FRAME_MS {
            self.before(FRAME_MS);
            self.stage.wait(0);
            self.send();
        }
    }

    fn warm_up(&mut self) {
        for _ in 0..25 {
            self.see(clear(Shot::WarmUp));
        }
    }

    fn all(&self, change: Change) -> impl Iterator<Item = &(u64, Transition)> {
        self.log.iter().filter(move |t| t.1.change == change)
    }

    fn opened(&self) -> u64 {
        u64::try_from(self.all(Change::Opened).count()).unwrap()
    }

    fn is_event_open(&self) -> bool {
        self.engine.open_events().next().is_some()
    }

    fn last_reason(&self) -> Option<EndReason> {
        self.all(Change::Closed).last().and_then(|t| reason(&t.1))
    }

    /// The longest time from the stored start of an event to its open.
    fn latest_open(&self) -> i64 {
        let late = |(when, t): &(u64, Transition)| signed(*when) - start(t);
        self.all(Change::Opened).map(late).max().unwrap_or(0)
    }

    /// The same for the end, unless `max_open` closed it.
    fn latest_close(&self) -> i64 {
        let ours = self
            .all(Change::Closed)
            .filter(|t| reason(&t.1) != Some(EndReason::MaxDuration));
        ours.map(|(when, t)| signed(*when) - end(t))
            .max()
            .unwrap_or(0)
    }

    fn empty_bucket(&mut self) {
        for _ in 0..12 {
            self.frames(3, true);
            self.frames(36, false);
        }
        assert!(self.stage.rules.is_limited());
    }

    /// Whatever happens: at most one event at a time, all of them end, and the counters
    /// that must stay 0 are 0.
    fn check(&mut self) {
        let mut open = None;
        for (_, t) in &self.log {
            match t.change {
                Change::Opened => assert_eq!(open.replace(t.event.id()), None),
                Change::Closed => assert_eq!(open.take(), Some(t.event.id())),
                _ => {}
            }
        }
        self.warm_up();
        self.silence(3_000 + 120_000 + 60_000 + 5_000);
        assert!(!self.is_event_open(), "an event hangs open");
        let counters = self.engine.counters();
        assert_eq!(counters.invalid_transitions + counters.kept_evicted, 0);
    }
}

fn reason(t: &Transition) -> Option<EndReason> {
    t.event.end_reason()
}

fn start(t: &Transition) -> i64 {
    t.event.started_at().as_i64() - EPOCH
}

fn end(t: &Transition) -> i64 {
    t.event.ended_at().unwrap().as_i64() - EPOCH
}

#[test]
fn movement_that_never_stops_gets_exactly_one_new_event_per_max_open() {
    for at_max in AT_MAX {
        for (hold, lag) in [(0, 0), (0, 3_000), (5, 0), (5, 3_000)] {
            // 3.2 times max_open
            let mut task = Task::new(hold, 60);
            (task.at_max, task.lag) = (at_max, lag);
            task.frames(960, true);
            assert_eq!(task.opened(), 4, "{at_max:?} hold {hold} lag {lag}");
            assert!(task.is_event_open());
        }
    }
}

/// Only with the shortest `max_open`: in 600 s the bucket gets five starts back.
#[test]
fn a_person_after_max_open_during_a_delayed_end_has_an_event() {
    let mut task = Task::new(5, 60);
    task.empty_bucket();
    // The next start back is taken at once by a gust; then stillness, and the end
    // waits past max_open.
    while task.is_event_open() {
        task.frame(false);
    }
    task.frames(3, true);
    task.frames(15, false);
    while task.is_event_open() {
        assert!(task.stage.rules.is_limited(), "the end still waits");
        task.frame(false);
    }
    assert_eq!(task.last_reason(), Some(EndReason::MaxDuration));
    task.frames(100, true);
    assert!(task.is_event_open(), "20 s of movement and no event");
}

#[test]
fn a_still_frame_at_max_open_does_not_blind_the_camera() {
    for at_max in AT_MAX {
        for lag in [0, 3_000] {
            let mut task = Task::usual();
            (task.at_max, task.lag) = (at_max, lag);
            while task.now() < 700_000 {
                let is_still = (600_000..=601_000).contains(&task.now());
                task.frame(!is_still);
            }
            assert!(task.is_event_open(), "{at_max:?} lag {lag}");
        }
    }
}

#[test]
fn a_kept_event_is_inside_the_widened_crash_window() {
    let mut task = Task::usual();
    task.empty_bucket();
    task.frames(700, false);
    let latest = task.latest_close();
    assert!(latest > 5_000 + TICK, "the old window was too short");
    assert!(latest <= HOLD_MS + LATEST_END + TICK, "{latest}");
}

#[test]
fn a_flaky_camera_with_a_tree_stays_within_the_hourly_limit() {
    let mut task = Task::usual();
    while task.now() < 3_600_000 {
        task.silence(5_000);
        task.warm_up();
        task.frames(50, true);
        task.silence(1_000);
    }
    assert!((35..=40).contains(&task.opened()), "{}", task.opened());
}

#[test]
fn a_flaky_camera_does_not_delay_events_beyond_r7() {
    let mut task = Task::usual();
    for _ in 0..100 {
        task.silence(5_000);
        task.frames(10, true);
        task.silence(1_000);
        assert!(task.is_event_open(), "movement without an event");
    }
    assert!(task.latest_open() <= 2_000, "{}", task.latest_open());
}

/// That the second one is doubt is tested with the judge.
#[test]
fn a_series_of_light_steps_starts_an_event_and_one_lamp_does_not() {
    let mut task = Task::usual();
    task.see(clear(Shot::Step)); // on and off again
    task.frames(4, false);
    task.see(clear(Shot::FurtherStep));
    task.frames(30, false);
    assert_eq!(task.opened(), 0);
    task.see(clear(Shot::Step));
    for _ in 0..3 {
        task.see(clear(Shot::FurtherStep));
    }
    assert_eq!(task.opened(), 1);
}

#[test]
fn a_plain_picture_is_lost_not_calm_and_movement_in_it_still_counts() {
    let mut task = Task::usual();
    task.frames(10, true);
    for _ in 0..30 {
        task.see(with_spread(STILL, 100));
    }
    let blind = Watch::NotWatching(NotWatching::PicturePlain);
    assert_eq!(task.stage.rules.watch(), blind);
    assert!(!task.is_event_open());
    assert_eq!(task.last_reason(), Some(EndReason::SourceLost));
    task.frames(3, true);
    assert!(task.is_event_open());
}

/// Random wind, calm, light, lost video and dark pictures; the close is heard at once
/// or 3 s late.
#[test]
fn every_seen_movement_has_an_event_and_the_limits_hold() {
    let mut dice = Random(0x9E37_79B9_7F4A_7C15);
    for run in 0..18 {
        let mut task = Task::usual();
        task.lag = [0, 3_000][run % 2];
        task.at_max = AT_MAX[run % 3];
        let busy = 1 + dice.roll(6);
        while task.now() < 1_350_000 {
            match dice.roll(10) {
                0 => {
                    task.silence(200 + dice.roll(20_000));
                    task.warm_up();
                }
                1 => {
                    task.see(clear(Shot::Step));
                    for _ in 0..dice.roll(3) {
                        task.see(clear(Shot::FurtherStep));
                    }
                }
                2 => {
                    for _ in 0..dice.roll(60) {
                        task.see(with_spread(STILL, 100));
                    }
                }
                n if n < 3 + busy => {
                    let count = 3 + dice.roll(400);
                    task.frames(count, true);
                    // A close is heard `lag` later, and then 3 frames start the next event.
                    let last = task.log.last();
                    let is_heard = last.is_none_or(|t| t.0 + task.lag + 1_000 < task.now());
                    if count > 5 && is_heard {
                        assert!(task.is_event_open(), "run {run}: at {}", task.now());
                    }
                }
                _ => task.frames(dice.roll(80), false),
            }
        }
        let limit = 10 + task.now() / 120_000 + 1;
        assert!(
            task.opened() <= limit,
            "run {run}: {} of {limit}",
            task.opened()
        );
        assert!(
            task.latest_open() <= 2_000,
            "run {run}: {}",
            task.latest_open()
        );
        let latest = task.latest_close();
        assert!(latest <= HOLD_MS + LATEST_END + TICK, "run {run}: {latest}");
        task.check();
    }
}

fn valid(moves: bool, is_blind: bool) -> Picture {
    let shot = if moves { moving() } else { STILL };
    with_spread(shot, if is_blind { 100 } else { 4_000 })
}

/// ADR 0019 section 4: the close comes at most 2 s + 120 s + hold after the stored
/// end. A picture at the edge of the blind limit (dusk) is blind in most frames;
/// those are not quiet, so the 10 quiet frames take far longer than 2 s.
#[test]
fn a_picture_at_the_blind_limit_stays_inside_the_crash_window() {
    let mut task = Task::usual();
    task.empty_bucket();
    for _ in 0..12 {
        task.frames(3, true);
        for frame in 0..260 {
            task.see(valid(false, frame % 24 != 23));
        }
    }
    let latest = task.latest_close();
    assert!(latest <= HOLD_MS + LATEST_END + TICK, "{latest}");
}

/// The same without the limit in play: the time an event outlives its movement.
#[test]
fn an_event_ends_soon_after_the_movement_in_a_picture_at_the_blind_limit() {
    let mut task = Task::usual();
    task.frames(3, true);
    for frame in 0..400 {
        task.see(valid(false, frame % 24 != 23));
    }
    let latest = task.latest_close();
    assert!(latest <= HOLD_MS + 5_000 + TICK, "{latest}");
    assert!(!task.is_event_open());
}

/// A lamp that fades in gives one step after another. The adversary expected no event;
/// the ADR keeps this false event, because no rule told it from a person at the lens
/// without delay. It is doubt, so it is shown (tested with the judge).
#[test]
fn one_lamp_that_fades_in_starts_an_event() {
    let mut task = Task::usual();
    task.see(clear(Shot::Step));
    for _ in 0..3 {
        task.see(clear(Shot::FurtherStep));
    }
    task.frames(40, false);
    assert_eq!(task.opened(), 1);
    assert_eq!(task.last_reason(), Some(EndReason::Stopped));
}

/// `Lost` waits for a start and goes out in the middle of a short movement: the
/// frames before it must still count.
#[test]
fn an_end_that_goes_out_during_a_movement_does_not_swallow_it() {
    let mut task = Task::usual();
    task.empty_bucket();
    task.frames(3, true); // stays open
    task.silence(3_000);
    task.warm_up();
    let (mut waits, mut goes_out) = (task.stage, 0);
    for shift in 0..700 {
        // The engine has nothing to do with it: what counts is that movement of
        // 3 frames is in an event or starts one.
        let mut stage = waits.clone();
        waits.play(clear(STILL), 1);
        let from = stage.now;
        stage.out.clear();
        stage.play(clear(moving()), 3);
        assert!(stage.is_open(), "after {shift} still frames");
        let is_lost = matches!(stage.out.first(), Some(MotionSignal::Lost(_)));
        let start = Some(&MotionSignal::Active(at(from + FRAME_MS)));
        if is_lost {
            assert_eq!(stage.out.last(), start, "after {shift} still frames");
            goes_out += 1;
        }
    }
    assert!(goes_out > 1, "it never went out in time");
}

/// Everything at random, single frames too, all policies: 3 of 5 moving frames always
/// have an event, starts are prompt, the limit holds, events do not overlap, and an
/// end never waits for ever.
#[test]
fn random_frames_keep_the_promises() {
    let mut dice = Random(0xD1B5_4A32_D192_ED03);
    let mut checked = 0;
    for run in 0..18 {
        let hold = [0, 5, 60][run % 3];
        let max_open = 120 + dice.roll(481);
        let mut task = Task::new(hold, max_open);
        task.at_max = AT_MAX[(run / 3) % 3];
        let mut recent: Vec<bool> = vec![];
        while task.now() < 1_500_000 {
            let share = dice.pick(&[1, 5, 20, 50, 80, 97]);
            for _ in 0..=dice.roll(300) {
                match dice.roll(1000) {
                    0 => {
                        task.silence(200 + dice.roll(9_000));
                        task.warm_up();
                        recent.clear();
                        continue;
                    }
                    1 => {
                        task.see(clear(Shot::Step));
                        recent.clear();
                        continue;
                    }
                    _ => {}
                }
                let moves = dice.roll(100) < share;
                let before = task.log.len();
                task.see(valid(moves, dice.roll(3) == 0));
                let is_closed = task.log[before..].iter().any(|t| {
                    matches!(
                        reason(&t.1),
                        Some(EndReason::MaxDuration | EndReason::SourceLost)
                    )
                });
                if is_closed {
                    recent.clear();
                }
                recent.push(moves);
                if recent.len() > 5 {
                    recent.remove(0);
                }
                let is_start = recent.iter().filter(|moves| **moves).count() >= 3;
                if !is_closed && moves && is_start && recent.len() == 5 {
                    checked += 1;
                    assert!(task.is_event_open(), "run {run}: at {}", task.now());
                }
            }
        }
        let limit = 10 + task.now() / 120_000 + 3;
        assert!(
            task.opened() <= limit,
            "run {run}: {} of {limit}",
            task.opened()
        );
        assert!(
            task.latest_open() <= 2_000,
            "run {run}: {}",
            task.latest_open()
        );
        let mut last_end = i64::MIN;
        for (_, t) in &task.log {
            match t.change {
                Change::Opened => assert!(start(t) >= last_end, "run {run}: an overlap"),
                Change::Closed => last_end = end(t),
                _ => {}
            }
        }
        let latest = task.latest_close() - signed(hold) * 1_000;
        assert!(latest <= LATEST_END + TICK, "run {run}: {latest}");
        task.check();
    }
    assert!(checked > 10_000, "{checked}");
}

/// A clock text moves all the time in a covered picture: blind all the same, and the
/// state is left only above the second limit.
#[test]
fn movement_does_not_hide_that_the_picture_is_blind() {
    let blind = Watch::NotWatching(NotWatching::PicturePlain);
    let mut task = Task::usual();
    for _ in 0..25 {
        task.see(with_spread(moving(), 100));
    }
    assert!(task.stage.rules.watch() == blind && task.is_event_open());
    for _ in 0..50 {
        task.see(with_spread(STILL, 550));
    }
    assert!(task.stage.rules.watch() == blind && !task.is_event_open());
    task.frame(false);
    assert_eq!(task.stage.rules.watch(), Watch::Watching);
    for _ in 0..50 {
        task.see(with_spread(STILL, 550));
    }
    assert_eq!(task.stage.rules.watch(), Watch::Watching);
}

// ----------------------------------------------- kept from round 3 of #845

/// The real way of a verdict (#815): a lease with every valid frame, and `filtered`
/// some frames after the open, so sometimes only after `max_open` closed the event.
struct Judge {
    task: Task,
    delay: u64,
    due: Vec<(u64, EventId)>,
    told: usize,
}

impl Judge {
    fn new(task: Task, delay: u64) -> Self {
        Self {
            task,
            delay,
            due: vec![],
            told: 0,
        }
    }

    fn feed(&mut self, picture: Option<Picture>) {
        match picture {
            None => self.task.silence(FRAME_MS),
            Some(picture) => {
                if picture.shot != Shot::WarmUp {
                    let at = at(self.task.now() + FRAME_MS);
                    self.task.step(EngineInput::Analysis {
                        camera: camera(),
                        at,
                    });
                }
                self.task.see(picture);
            }
        }
        for (when, t) in &self.task.log[self.told..] {
            if t.change == Change::Opened {
                self.due.push((when + self.delay, t.event.id()));
            }
        }
        self.told = self.task.log.len();
        let now = self.task.now();
        let (go, wait): (Vec<_>, Vec<_>) = std::mem::take(&mut self.due)
            .into_iter()
            .partition(|due| due.0 <= now);
        self.due = wait;
        for (_, id) in go {
            self.task.step(EngineInput::Judged {
                id,
                camera: camera(),
                verdict: Verdict::Filtered(FilterReason::UsualMotion),
                at: at(now),
            });
        }
    }
}

#[test]
fn the_rules_hold_with_the_real_verdicts() {
    let mut dice = Random(0xA076_1D64_78BD_642F);
    let (mut checked, mut at_max, mut replaced) = (0, 0, BTreeSet::new());
    for run in 0..27 {
        let [hold, max_open] = [[0, 5, 60][run % 3], [60, 120, 600][(run / 3) % 3]];
        let mut task = Task::new(hold, max_open);
        task.lag = [0, 1_000, 0][(run / 9) % 3];
        let lag = task.lag;
        let mut judge = Judge::new(task, [0, 1_000, 9_000][(run / 3 + run) % 3]);
        let mut in_a_row = 0;
        while judge.task.now() < 900_000 {
            let share = dice.pick(&[2, 30, 70, 99, 100, 100]);
            for _ in 0..=dice.roll(900) {
                if dice.roll(3000) == 0 {
                    for _ in 0..dice.roll(30) {
                        judge.feed(None);
                    }
                    for _ in 0..25 {
                        judge.feed(Some(clear(Shot::WarmUp)));
                    }
                    in_a_row = 0;
                    continue;
                }
                let moves = dice.roll(100) < share;
                let shot = if moves { moving() } else { STILL };
                judge.feed(Some(with_spread(
                    shot,
                    dice.pick(&[4_000, 4_000, 550, 100]),
                )));
                in_a_row = if moves { in_a_row + 1 } else { 0 };
                let task = &judge.task;
                let is_near = |t: &(u64, Transition)| {
                    t.1.change == Change::Closed && t.0 + lag + 1_000 >= task.now()
                };
                if in_a_row >= 6 && !task.log.iter().rev().take(12).any(is_near) {
                    checked += 1;
                    assert!(task.is_event_open(), "run {run}: at {}", task.now());
                    assert!(task.stage.is_open());
                }
            }
        }
        let task = &mut judge.task;
        let closed = task.all(Change::Closed);
        at_max += closed
            .filter(|t| reason(&t.1) == Some(EndReason::MaxDuration))
            .count();
        for pair in task.log.windows(2) {
            if pair[0].1.change == Change::Closed && pair[1].1.change == Change::Opened {
                replaced.insert(pair[0].0 == pair[1].0);
            }
        }
        if max_open == 600 {
            assert!(task.opened() <= 10 + task.now() / 120_000 + 2, "run {run}");
        }
        assert!(
            task.latest_open() <= 2_000,
            "run {run}: {}",
            task.latest_open()
        );
        task.check();
    }
    assert!(checked > 10_000 && at_max > 50, "{checked} {at_max}");
    assert_eq!(
        replaced.len(),
        2,
        "the engine replaced some events, and some not"
    );
}

// --------------------------------------------------------- not from the spike

/// As many events as there can be. The limit is 40 in the first hour, then 30.
#[test]
fn a_flood_gives_39_events_in_the_first_hour_and_then_30() {
    let (mut task, mut limited) = (Task::usual(), 0);
    while task.now() < 3 * 3_600_000 {
        task.frames(3, true);
        task.frames(36, false);
        limited += u32::from(task.stage.rules.is_limited());
    }
    let within = |from: u64| {
        let hour = from * 3_600_000..(from + 1) * 3_600_000;
        task.all(Change::Opened)
            .filter(|t| hour.contains(&t.0))
            .count()
    };
    // The 40th comes 120 s after the 39th, which is just after the end of the hour.
    assert_eq!([0, 1, 2].map(within), [39, 30, 30]);
    assert!(limited > 1_000, "{limited}");
}

/// The longest time without a sight before an end is due: 24 blind frames and then
/// 2 s without any, so 7 s. With 120 s for the next start these are the 127 s of the
/// crash window (ADR 0019 section 4).
#[test]
fn blind_and_then_silence_ends_within_the_crash_window() {
    for is_limited in [false, true] {
        let mut task = Task::usual();
        if is_limited {
            task.empty_bucket();
            while task.is_event_open() {
                task.frame(false);
            }
        }
        task.frames(3, true);
        for _ in 0..24 {
            task.see(with_spread(STILL, 100));
        }
        task.silence(130_000);
        assert_eq!(task.last_reason(), Some(EndReason::SourceLost));
        let ends = task.all(Change::Closed).last().unwrap();
        let late = signed(ends.0) - end(&ends.1);
        let expected = if is_limited {
            110_000..=127_000
        } else {
            6_800..=6_800
        };
        assert!(expected.contains(&late), "{late}");
        assert!(!task.is_event_open());
    }
}

/// Half of the reports are lost in a picture without a sight. The missing ones count,
/// or it would take twice as long.
#[test]
fn a_blind_picture_with_holes_ends_within_the_crash_window() {
    for is_limited in [false, true] {
        let mut task = Task::usual();
        if is_limited {
            task.empty_bucket();
            while task.is_event_open() {
                task.frame(false);
            }
        }
        task.frames(3, true);
        for _ in 0..330 {
            task.before(FRAME_MS);
            task.stage.number += 1;
            task.see(with_spread(STILL, 100));
        }
        assert_eq!(task.last_reason(), Some(EndReason::SourceLost));
        let ends = task.all(Change::Closed).last().unwrap();
        let late = signed(ends.0) - end(&ends.1);
        let expected = if is_limited {
            110_000..=LATEST_END
        } else {
            5_200..=5_200
        };
        assert!(expected.contains(&late), "{late}");
        assert!(!task.is_event_open());
    }
}

/// The camera has events of its own as well, and its source joins and leaves.
#[test]
fn an_event_shared_with_another_source_stays_one_event() {
    let mut task = Task::usual();
    let onvif = |task: &mut Task, state| {
        let source = EventSource::Onvif;
        let signal = RawSignal::new(camera(), EventKind::Motion, source, state, at(task.now()));
        task.step(EngineInput::Signal(signal));
    };
    task.frames(5, true);
    onvif(&mut task, SignalState::Active);
    task.frames(20, false);
    assert!(!task.stage.is_open() && task.is_event_open());
    task.frames(5, true);
    onvif(&mut task, SignalState::Inactive);
    assert!(task.is_event_open());
    task.frames(40, false);
    assert_eq!(
        (task.opened(), task.last_reason()),
        (1, Some(EndReason::Stopped))
    );
}
