//! The rules of ADR 0019 section 3 against the real event engine (ADR 0007). `Cgi` stands in for the new source: the engine
//! treats every channel alike. The first six tests are those of the adversary of round 1.
use software_motion_rules::{Rules, Seen, Sight, Signal};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, EventId, EventKind, EventSource, RawSignal, SignalState, Transition};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const FRAME: u64 = 200;
const HOLD: i64 = 5_000;
const TICK: i64 = 250;
/// Section 3: the quiet time, or 25 frames without a sight before `Lost`, and then the longest wait for the bucket.
const LATEST_END: i64 = 5_000 + 120_000;

fn at(wall: i64, mono: u64) -> Arrival { Arrival { wall: UnixMs::new(T0 + wall).unwrap(), mono: MonoMs::from_millis(mono) } }

/// What the engine does with a source that is active when `max_open` closes its event: today it latches it; after #815, for a
/// filtered event, it opens a new one with the next `Active`, or at once.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AtMax { Latches, Frees, Replaces }
const AT_MAX: [AtMax; 3] = [AtMax::Latches, AtMax::Frees, AtMax::Replaces];

struct Task {
    at_max: AtMax,
    engine: Engine,
    rules: Rules,
    now: u64,
    /// The task hears of a close this much later (a lagged feed).
    lag: u64,
    hears: Option<u64>,
    log: Vec<(u64, Transition)>,
}
impl Task {
    fn new() -> Self {
        Self { at_max: AtMax::Latches, engine: Engine::new(EnginePolicy::default(), EventId::new(1).unwrap()), rules: Rules::new(5_000), now: 0, lag: 0, hears: None, log: vec![] }
    }
    fn step(&mut self, input: EngineInput) {
        let mut out = Vec::new();
        self.engine.step(input, &mut out);
        if self.rules.is_open() && out.iter().any(|t| t.change == Change::Closed) { self.hears = Some(self.now + self.lag); }
        let is_max = out.iter().any(|t| t.event.end_reason() == Some(EndReason::MaxDuration));
        self.log.extend(out.into_iter().map(|t| (self.now, t)));
        // stand-in for #815: `Inactive` clears the latch, `Active` opens the next event in the same step
        if is_max && self.at_max != AtMax::Latches { self.send(Some(Signal::Inactive(self.now as i64))); }
        if is_max && self.at_max == AtMax::Replaces { self.send(Some(Signal::Active(self.now as i64))); }
    }
    fn send(&mut self, signal: Option<Signal>) {
        let (state, wall) = match signal {
            None => return,
            Some(Signal::Lost(wall)) => {
                return self.step(EngineInput::Lost { camera: CameraId::new("cam-a").unwrap(), source: EventSource::Cgi, at: at(wall, self.now) });
            }
            Some(Signal::Active(wall)) => (SignalState::Active, wall),
            Some(Signal::Inactive(wall)) => (SignalState::Inactive, wall),
        };
        self.step(EngineInput::Signal(RawSignal::new(CameraId::new("cam-a").unwrap(), EventKind::Motion, EventSource::Cgi, state, at(wall, self.now))));
    }
    fn pass(&mut self) {
        self.now += FRAME;
        self.step(EngineInput::Tick(at(self.now as i64, self.now)));
        if self.hears.is_some_and(|t| t <= self.now) {
            self.hears = None;
            let s = self.rules.closed(self.is_event_open());
            self.send(s);
        }
    }
    fn see(&mut self, seen: Seen) { self.pass(); let s = self.rules.frame(self.now as i64, self.now, seen); self.send(s); }
    fn frame(&mut self, moving: bool) { self.see(Seen::Valid { moving, sight: Sight::Clear }); }
    fn frames(&mut self, n: u32, moving: bool) { for _ in 0..n { self.frame(moving); } }
    fn blind(&mut self, ms: u64) { for _ in 0..ms / FRAME { self.pass(); let s = self.rules.tick(self.now); self.send(s); } }
    fn warm_up(&mut self) { for _ in 0..25 { self.see(Seen::Nothing); } }
    fn opened(&self) -> usize { self.log.iter().filter(|t| t.1.change == Change::Opened).count() }
    fn is_event_open(&self) -> bool { self.engine.open_events().next().is_some() }
    fn latest_open(&self) -> i64 {
        self.log.iter().filter(|t| t.1.change == Change::Opened).map(|(e, t)| *e as i64 - (t.event.started_at().as_i64() - T0)).max().unwrap_or(0)
    }
    fn latest_close(&self) -> i64 {
        self.log.iter().filter(|t| t.1.event.end_reason() != Some(EndReason::MaxDuration)).filter_map(|(e, t)| Some(*e as i64 - (t.event.ended_at()?.as_i64() - T0))).max().unwrap_or(0)
    }
    fn empty_bucket(&mut self) { for _ in 0..12 { self.frames(3, true); self.frames(36, false); } assert!(self.rules.is_limited()); }
}

#[test]
fn movement_that_never_stops_gets_exactly_one_new_event_per_max_open() {
    for at_max in AT_MAX { for hold in [0, 5] { for lag in [0, 3_000] {
        let mut task = Task::new();
        (task.at_max, task.lag) = (at_max, lag);
        task.engine = Engine::new(EnginePolicy::new(DurationMs::from_secs(hold), DurationMs::from_secs(600)).unwrap(), EventId::new(1).unwrap());
        task.rules = Rules::new(hold * 1_000);
        task.frames(9_500, true); // 1,900 s: closes at about 600, 1,200 and 1,800 s
        assert_eq!(task.opened(), 4, "{at_max:?} hold {hold} lag {lag}");
        assert!(task.is_event_open());
    } } }
}
#[test]
fn a_person_after_max_open_during_a_delayed_end_has_an_event() {
    // only with the shortest max_open: in 600 s the bucket gets five starts back
    let mut task = Task::new();
    task.engine = Engine::new(EnginePolicy::new(DurationMs::from_secs(5), DurationMs::from_secs(60)).unwrap(), EventId::new(1).unwrap());
    task.empty_bucket();
    // the next start back is taken at once by a gust; then stillness, and the end waits past max_open
    while task.is_event_open() { task.frame(false); }
    task.frames(3, true);
    task.frames(15, false);
    while task.is_event_open() { assert!(task.rules.is_limited(), "the end still waits"); task.frame(false); }
    assert_eq!(task.log.last().unwrap().1.event.end_reason(), Some(EndReason::MaxDuration));
    assert!(!task.is_event_open());
    task.frames(100, true);
    assert!(task.is_event_open(), "20 s of movement and no event");
}
#[test]
fn a_still_frame_at_max_open_does_not_blind_the_camera() {
    for at_max in AT_MAX { for lag in [0, 3_000] {
        let mut task = Task::new();
        (task.at_max, task.lag) = (at_max, lag);
        while task.now < 700_000 { let still = (600_000..=601_000).contains(&task.now); task.frame(!still); }
        assert!(task.is_event_open(), "almost 100 s of movement and no event, {at_max:?} lag {lag}");
    } }
}
#[test]
fn a_kept_event_is_inside_the_widened_crash_window() {
    let mut task = Task::new();
    task.empty_bucket();
    task.frames(700, false);
    assert!(task.latest_close() > 5_000 + TICK, "the old window was too short");
    assert!(task.latest_close() <= HOLD + LATEST_END + TICK, "{}", task.latest_close());
}
#[test]
fn a_flaky_camera_with_a_tree_stays_within_the_hourly_limit() {
    let mut task = Task::new();
    while task.now < 3_600_000 { task.blind(5_000); task.warm_up(); task.frames(50, true); task.blind(1_000); }
    assert!(task.opened() <= 40, "{} events in an hour, burst 10 plus 30", task.opened());
}
#[test]
fn a_flaky_camera_does_not_delay_events_beyond_r7() {
    let mut task = Task::new();
    for _ in 0..100 { task.blind(5_000); task.frames(10, true); task.blind(1_000); assert!(task.is_event_open(), "movement without an event"); }
    assert!(task.latest_open() <= 2_000, "opened {} ms after its start", task.latest_open());
}
#[test]
fn a_series_of_light_steps_starts_an_event_and_one_lamp_does_not() {
    let step = |settling| Seen::Step { settling };
    let mut task = Task::new();
    task.see(step(false)); task.frames(4, false); task.see(step(true)); // on and off again
    task.frames(30, false);
    assert_eq!(task.opened(), 0);
    task.see(step(false)); for _ in 0..3 { task.see(step(true)); }
    assert_eq!(task.opened(), 1);
    assert!(task.rules.is_doubt(), "R3 must not hide it");
}
#[test]
fn a_plain_picture_is_lost_not_calm_and_movement_in_it_still_counts() {
    let mut task = Task::new();
    task.frames(10, true);
    for _ in 0..30 { task.see(Seen::Valid { moving: false, sight: Sight::Blind }); }
    assert!(task.rules.is_blind() && !task.is_event_open());
    assert_eq!(task.log.last().unwrap().1.event.end_reason(), Some(EndReason::SourceLost));
    task.frames(3, true);
    assert!(task.is_event_open());
}
/// Random wind, calm, light, lost video and dark pictures; the close is heard at once or 3 s late.
#[test]
fn every_seen_movement_has_an_event_and_the_limits_hold() {
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut dice = move |n: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 20) % n };
    for run in 0..400 {
        let mut task = Task::new();
        task.lag = if run % 2 == 0 { 0 } else { 3_000 };
        task.at_max = AT_MAX[run % 3];
        let busy = 1 + dice(6);
        while task.now < 5_400_000 / 4 {
            match dice(10) {
                0 => { task.blind(200 + dice(20_000)); task.warm_up(); }
                1 => { task.see(Seen::Step { settling: false }); for _ in 0..dice(3) { task.see(Seen::Step { settling: true }); } }
                2 => for _ in 0..dice(60) { task.see(Seen::Valid { moving: false, sight: Sight::Blind }); },
                n if n < 3 + busy => {
                    let n = 3 + dice(400) as u32;
                    task.frames(n, true);
                    // a close is heard `lag` later, and then 3 frames start the next event
                    let heard = task.log.last().is_none_or(|t| t.0 + task.lag + 1_000 < task.now);
                    if n > 5 && heard { assert!(task.is_event_open(), "run {run}: {n} moving frames at {} and no event", task.now); }
                }
                _ => task.frames(dice(80) as u32, false),
            }
        }
        let limit = 10 + task.now / 120_000 + 1;
        assert!(task.opened() as u64 <= limit, "run {run}: {} opened, limit {limit}", task.opened());
        assert!(task.latest_open() <= 2_000, "run {run}: opened {} ms late", task.latest_open());
        assert!(task.latest_close() <= HOLD + LATEST_END + TICK, "run {run}: closed {} ms late", task.latest_close());
    }
}
/// The adversary of round 2 wrote the tests from here on.
fn valid(moving: bool, plain: bool) -> Seen { Seen::Valid { moving, sight: if plain { Sight::Blind } else { Sight::Clear } } }

/// Section 4: the close comes at most 2 s + 120 s + hold after the stored end. A picture at the edge of the blind limit
/// (dusk) is blind in most frames; those are not quiet, so the 10 quiet frames take far longer than 2 s.
#[test]
fn a_picture_at_the_blind_limit_stays_inside_the_crash_window() {
    let mut task = Task::new();
    task.empty_bucket();
    for _ in 0..12 {
        task.frames(3, true);
        for i in 0..260 { task.see(valid(false, i % 24 != 23)); }
    }
    assert!(task.latest_close() <= HOLD + LATEST_END + TICK, "closed {} ms after its stored end", task.latest_close());
}
/// The same without the limit in play: the time an event outlives its movement.
#[test]
fn an_event_ends_soon_after_the_movement_in_a_picture_at_the_blind_limit() {
    let mut task = Task::new();
    task.frames(3, true);
    for i in 0..400 { task.see(valid(false, i % 24 != 23)); }
    assert!(task.latest_close() <= HOLD + 5_000 + TICK, "closed {} ms after its stored end", task.latest_close());
}
/// A lamp that fades in gives one step after another. The adversary expected no event; the ADR keeps this false event, because
/// no rule told it from a person at the lens without delay. It is doubt, so it is shown.
#[test]
fn one_lamp_that_fades_in_starts_an_event_that_is_doubt() {
    let mut task = Task::new();
    task.see(Seen::Step { settling: false });
    for _ in 0..3 { task.see(Seen::Step { settling: true }); }
    assert!(task.rules.is_doubt());
    task.frames(30, false);
    assert_eq!(task.opened(), 1);
}
/// `Lost` waits for the bucket and goes out in the middle of a short movement: the frames before it must still count.
#[test]
fn an_end_that_goes_out_during_a_movement_does_not_swallow_it() {
    let mut missed = 0;
    for shift in 0..700 {
        let mut task = Task::new();
        while !task.rules.is_limited() { task.frames(3, true); task.frames(36, false); }
        task.frames(3, true); // stays open
        task.blind(3_000);
        task.warm_up();
        task.frames(shift, false);
        let from = task.now as i64;
        task.frames(3, true); // 0.6 s of movement
        task.frames(5, false);
        let covered = task.is_event_open() || task.log.iter().any(|t| t.1.event.ended_at().is_some_and(|e| e.as_i64() - T0 > from));
        missed += u32::from(!covered);
    }
    assert_eq!(missed, 0, "start positions of 700 at which 3 moving frames have no event");
}
/// Everything at random, single frames too, all policies: 3 of 5 moving frames always have an event, starts are prompt, the
/// limit holds, events of the camera do not overlap, and an end never waits for ever.
#[test]
fn random_frames_keep_the_promises() {
    let mut seed = 0xD1B5_4A32_D192_ED03_u64;
    let mut dice = move |n: u64| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; (seed >> 20) % n };
    let (mut checked, mut worst) = (0, 0);
    for run in 0..600 {
        let hold = [0, 5, 60][run % 3];
        let mut task = Task::new();
        task.at_max = AT_MAX[(run / 3) % 3];
        let max_open = 120 + dice(481);
        task.engine = Engine::new(EnginePolicy::new(DurationMs::from_secs(hold), DurationMs::from_secs(max_open)).unwrap(), EventId::new(1).unwrap());
        task.rules = Rules::new(hold * 1_000);
        let mut recent: Vec<bool> = vec![];
        while task.now < 1_800_000 {
            let share = [1, 5, 20, 50, 80, 97][dice(6) as usize];
            for _ in 0..1 + dice(300) {
                let kind = dice(1000);
                if kind == 0 { let ms = 200 + dice(9_000); task.blind(ms); task.warm_up(); recent.clear(); continue; }
                if kind == 1 { task.see(Seen::Step { settling: false }); recent.clear(); continue; }
                let moving = dice(100) < share;
                let before = task.log.len();
                task.see(valid(moving, dice(3) == 0));
                let closed = task.log[before..].iter().any(|t| t.1.event.end_reason() == Some(EndReason::MaxDuration) || t.1.event.end_reason() == Some(EndReason::SourceLost));
                if closed { recent.clear(); }
                recent.push(moving);
                if recent.len() > 5 { recent.remove(0); }
                if !closed && moving && recent.iter().filter(|m| **m).count() >= 3 && recent.len() == 5 {
                    checked += 1;
                    assert!(task.is_event_open(), "run {run} hold {hold} max {max_open} {:?}: 3 of 5 moving at {} and no event", task.at_max, task.now);
                }
            }
        }
        let limit = 10 + task.now / 120_000 + 3;
        assert!(task.opened() as u64 <= limit, "run {run} hold {hold} max {max_open} {:?}: {} opened, limit {limit}", task.at_max, task.opened());
        assert!(task.latest_open() <= 2_000, "run {run}: opened {} ms late", task.latest_open());
        let mut end = i64::MIN;
        for (_, t) in &task.log {
            if t.change == Change::Opened { assert!(t.event.started_at().as_i64() >= end, "run {run} hold {hold}: starts {} ms before the last end", end - t.event.started_at().as_i64()); }
            if let Some(e) = t.event.ended_at() { end = e.as_i64(); }
        }
        worst = worst.max(task.latest_close() - hold as i64 * 1_000);
    }
    println!("{checked} checks, latest close less hold {worst} ms");
    assert!(checked > 10_000);
}
/// A clock text moves all the time in a covered picture: blind all the same, and the state is left only above the second limit.
#[test]
fn movement_does_not_hide_that_the_picture_is_blind() {
    let mut task = Task::new();
    for _ in 0..25 { task.see(Seen::Valid { moving: true, sight: Sight::Blind }); }
    assert!(task.rules.is_blind() && task.is_event_open());
    for _ in 0..50 { task.see(Seen::Valid { moving: false, sight: Sight::Edge }); }
    assert!(task.rules.is_blind() && !task.is_event_open());
    task.frame(false);
    assert!(!task.rules.is_blind());
    for _ in 0..50 { task.see(Seen::Valid { moving: false, sight: Sight::Edge }); }
    assert!(!task.rules.is_blind());
}
