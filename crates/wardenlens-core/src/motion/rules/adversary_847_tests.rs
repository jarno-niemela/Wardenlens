//! Attacks on the rules (#847) with the real engine: a camera with a source of its own, verdicts
//! that come late, a task that hears of a change late and asks for the event of its own source.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::stage::*;
use super::*;
use crate::camera::CameraId;
use crate::events::{
    Change, EndReason, Engine, EngineInput, EnginePolicy, EventKind, EventSource, FilterReason,
    RawSignal, SignalState, Transition, Verdict,
};

const OURS: EventSource = EventSource::Analysis;

struct Random(u64);

impl Random {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % sides
    }
}

struct World {
    engine: Engine,
    stage: Stage,
    told: usize,
    lag: u64,
    verdict_after: Option<u64>,
    hears: Vec<u64>,
    due: Vec<(u64, EventId)>,
    log: Vec<(u64, Transition)>,
    /// Quiet frames since the last moving one, counted here.
    calm: u32,
    calls: Vec<(u64, u32, MotionSignal)>,
}

impl World {
    fn new(hold: u64, max_open: u64, lag: u64, verdict_after: Option<u64>) -> Self {
        let hold = DurationMs::from_secs(hold);
        let policy = EnginePolicy::new(hold, DurationMs::from_secs(max_open)).unwrap();
        let mut stage = Stage::new();
        stage.rules = MotionRules::new(hold);
        Self {
            engine: Engine::new(policy, EventId::new(1).unwrap()),
            stage,
            told: 0,
            lag,
            verdict_after,
            hears: vec![],
            due: vec![],
            log: vec![],
            calm: 0,
            calls: vec![],
        }
    }

    fn camera() -> CameraId {
        CameraId::new("cam-a").unwrap()
    }

    fn step(&mut self, input: EngineInput) {
        let (now, mut out) = (self.stage.now, vec![]);
        self.engine.step(input, &mut out);
        for t in out {
            // Only the changes of events with our source are heard.
            if t.event.sources().contains(OURS) {
                self.hears.push(now + self.lag);
            }
            if t.change == Change::Opened
                && let Some(after) = self.verdict_after
            {
                self.due.push((now + after, t.event.id()));
            }
            self.log.push((now, t));
        }
    }

    fn signal(&mut self, source: EventSource, state: SignalState, at: Arrival) {
        let signal = RawSignal::new(Self::camera(), EventKind::Motion, source, state, at);
        self.step(EngineInput::Signal(signal));
    }

    fn send(&mut self, is_follow: bool) {
        while let Some(signal) = self.stage.out.get(self.told).copied() {
            self.told += 1;
            if !is_follow {
                self.calls.push((self.stage.now, self.calm, signal));
            }
            match signal {
                MotionSignal::Active(at) => self.signal(OURS, SignalState::Active, at),
                MotionSignal::Inactive(at) => self.signal(OURS, SignalState::Inactive, at),
                MotionSignal::Lost(at) => self.step(EngineInput::Lost {
                    camera: Self::camera(),
                    source: OURS,
                    at,
                }),
                MotionSignal::Connected(_) => {}
            }
        }
    }

    fn ours(&self) -> Option<u64> {
        let mut open = self.engine.open_events();
        open.find(|event| event.sources.contains(OURS))
            .map(|event| event.id.get())
    }

    /// The task takes a snapshot.
    fn follow(&mut self) {
        let open = open_events(&self.engine);
        self.stage.rules.follow(open, &mut self.stage.out);
        self.send(true);
    }

    fn renew_rules(&mut self) {
        self.stage.rules = MotionRules::new(HOLD);
        self.stage.number = 0;
    }

    fn pass(&mut self) {
        self.stage.now += FRAME_MS;
        let now = self.stage.now;
        self.step(EngineInput::Tick(at(now)));
        let due: Vec<_> = self.due.extract_if(.., |due| due.0 <= now).collect();
        for (_, id) in due {
            self.step(EngineInput::Judged {
                id,
                camera: Self::camera(),
                verdict: Verdict::Filtered(FilterReason::UsualMotion),
                complete: false,
                at: at(now),
            });
        }
        let heard = self.hears.len();
        self.hears.retain(|due| *due > now);
        for _ in self.hears.len()..heard {
            self.follow();
        }
    }

    fn see(&mut self, picture: Picture) {
        self.pass();
        if picture.shot != Shot::WarmUp {
            let (camera, at) = (Self::camera(), at(self.stage.now));
            self.step(EngineInput::Analysis { camera, at });
        }
        match picture.shot {
            Shot::Cells(cells) if cells == CellSet::EMPTY => {
                self.calm += u32::from(picture.spread >= 500);
            }
            Shot::Cells(_) | Shot::FurtherStep => self.calm = 0,
            Shot::WarmUp | Shot::Step => {}
        }
        self.stage.now -= FRAME_MS;
        self.stage.see(picture);
        self.send(false);
    }

    fn silence(&mut self, ms: u64) {
        for _ in 0..ms / FRAME_MS {
            self.pass();
            self.stage.wait(0);
            self.send(false);
        }
    }
}

use super::super::grid::CellSet;

/// Each combination of `hold` and `max_open` once, and each lag.
const RUNS: u64 = 36;

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario with its checks")]
fn a_camera_source_late_verdicts_and_late_news_lose_no_start_and_leave_no_event() {
    let mut dice = Random(0x1234_5678_9ABC_DEF1);
    let (mut checked, mut shared, mut at_max) = (0, 0, 0);
    for run in 0..RUNS {
        let hold = [0, 5, 60][usize::try_from(run % 3).unwrap()];
        let max_open = [60, 120, 600][usize::try_from(run / 3 % 3).unwrap()];
        let lag = [0, 200, 1_000, 3_000][usize::try_from(run / 9 % 4).unwrap()];
        let verdict =
            [None, Some(0), Some(1_000), Some(9_000)][usize::try_from(dice.roll(4)).unwrap()];
        let mut world = World::new(hold, max_open, lag, verdict);
        let mut in_a_row = 0_u64;
        while world.stage.now < 900_000 {
            let share = [0, 2, 30, 70, 100, 100][usize::try_from(dice.roll(6)).unwrap()];
            for _ in 0..dice.roll(500) {
                match dice.roll(1_500) {
                    0..=9 => world.signal(
                        EventSource::Onvif,
                        [
                            SignalState::Active,
                            SignalState::Inactive,
                            SignalState::Pulse,
                        ][usize::try_from(dice.roll(3)).unwrap()],
                        at(world.stage.now),
                    ),
                    10 => {
                        world.silence(dice.roll(9_000));
                        for _ in 0..25 {
                            world.see(clear(Shot::WarmUp));
                        }
                        in_a_row = 0;
                    }
                    11 => {
                        world.see(clear(Shot::Step));
                        in_a_row = 0;
                    }
                    12 => {
                        world.step(EngineInput::Lost {
                            camera: World::camera(),
                            source: EventSource::Onvif,
                            at: at(world.stage.now),
                        });
                    }
                    _ => {}
                }
                let moves = dice.roll(100) < share;
                let spread = [4_000, 4_000, 550, 100][usize::try_from(dice.roll(4)).unwrap()];
                world.see(with_spread(if moves { moving() } else { STILL }, spread));
                in_a_row = if moves { in_a_row + 1 } else { 0 };
                let now = world.stage.now;
                let is_near = |t: &(u64, Transition)| {
                    t.1.change == Change::Closed && t.0 + lag + 1_200 >= now
                };
                if in_a_row >= 6 && !world.log.iter().rev().take(30).any(is_near) {
                    checked += 1;
                    assert!(world.ours().is_some(), "run {run}: no event at {now}");
                }
            }
        }
        for (_, t) in &world.log {
            shared += u32::from(
                t.event.sources().contains(OURS)
                    && t.event.sources() != crate::events::EventSources::of(OURS),
            );
            at_max += u32::from(t.event.end_reason() == Some(EndReason::MaxDuration));
        }
        // Whatever the rules say of themselves as calm was calm.
        for (when, calm, signal) in &world.calls {
            if let MotionSignal::Inactive(_) = signal {
                assert!(*calm >= 10, "run {run}: calm after {calm} at {when}");
            }
        }
        world.signal(
            EventSource::Onvif,
            SignalState::Inactive,
            at(world.stage.now),
        );
        world.silence(200_000);
        assert_eq!(world.ours(), None, "run {run}: hangs open");
        let latched = world.engine.latched().filter(|(_, _, s)| *s == OURS);
        assert_eq!(latched.count(), 0, "run {run}: the source is silenced");
        assert_eq!(world.engine.counters().invalid_transitions, 0);
        if max_open == 600 {
            let ours = |t: &&(u64, Transition)| {
                matches!(t.1.change, Change::Opened) && t.1.event.sources().contains(OURS)
            };
            let count = u64::try_from(world.log.iter().filter(ours).count()).unwrap();
            assert!(
                count <= 10 + world.stage.now / 120_000 + 3,
                "run {run}: {count}"
            );
        }
    }
    assert!(
        checked > 10_000 && shared > 100 && at_max > 50,
        "{checked} {shared} {at_max}"
    );
}

/// Frames that wait in a queue for a little over 2 s are late, not lost: the movement in them still
/// starts an event, however often the clock ticks and whatever is said about the queue.
#[test]
fn movement_in_frames_that_arrive_late_still_starts_an_event() {
    for reports in [Reports::AllRead, Reports::Waiting] {
        for (ticks_every, delay) in [(5, 1_800), (5, 2_200), (2, 1_800), (2, 2_200), (1, 2_200)] {
            let mut stage = Stage::new();
            for frame in 0..100_u64 {
                stage.see(clear(moving()));
                if frame % ticks_every == 0 {
                    let now = at(stage.now + delay);
                    stage.rules.tick(now, reports, &mut stage.out);
                }
            }
            let case = format!("{reports:?}, a tick every {ticks_every}, {delay} ms late");
            assert_eq!(
                stage.out.first(),
                Some(&MotionSignal::Active(at(200))),
                "{case}"
            );
            assert_eq!(stage.out.len(), 1, "{case}");
        }
    }
}

/// The rules are made anew while an event is open (a changed setting, a task that failed). They
/// release the source themselves, so the next person has an event.
#[test]
fn rules_made_anew_leave_no_source_latched() {
    let mut world = World::new(5, 60, 0, None);
    for _ in 0..10 {
        world.see(clear(moving()));
    }
    assert!(world.ours().is_some());
    world.renew_rules();
    world.see(clear(STILL));
    assert_eq!(world.ours(), None);
    let last = world.log.last().and_then(|(_, t)| t.event.end_reason());
    assert_eq!(last, Some(EndReason::SourceLost));
    for _ in 0..400 {
        world.see(clear(STILL)); // 80 s, past `max_open`
    }
    for _ in 0..100 {
        world.see(clear(moving()));
    }
    assert!(world.ours().is_some(), "the person after it");
}

/// The engine shows nothing for the `Lost` of new rules if the source was never active: not in an
/// event that the camera reports, not while that one holds or waits, and not without any.
#[test]
fn the_first_lost_of_new_rules_does_not_show_in_the_engine() {
    use SignalState::{Active, Inactive, Pulse};
    let onvif = |world: &mut World, states: &[SignalState]| {
        for state in states {
            world.signal(EventSource::Onvif, *state, at(world.stage.now));
        }
    };
    let waiting = [[Pulse; 12].as_slice(), &[Active]].concat();
    let cases = [
        &[][..],
        &[Active],
        &[Active, Inactive],
        &[Pulse; 12],
        &waiting,
    ];
    for states in cases {
        let [mut with, mut without] = [0, 1].map(|_| World::new(5, 60, 0, None));
        for world in [&mut with, &mut without] {
            world.stage.now = 1_000;
            onvif(world, states);
        }
        with.stage.wait(0);
        assert!(matches!(with.stage.out[..], [MotionSignal::Lost(_)]));
        with.send(false);
        for world in [&mut with, &mut without] {
            // Past the hold, the wait for a start of the engine and `max_open`.
            for _ in 0..1_000 {
                world.pass();
            }
        }
        assert_eq!(with.log, without.log, "{states:?}");
    }
}

/// The camera opens an event by itself after `max_open` closed ours. The task gives all events, and
/// the movement that goes on joins that event.
#[test]
fn an_event_that_the_camera_opened_does_not_silence_the_analysis() {
    let mut world = World::new(5, 60, 0, None);
    while world.stage.now < 20_000 {
        world.see(clear(moving()));
    }
    world.follow();
    world.lag = 1_000_000; // from here on by hand
    world.hears.clear();
    while world.ours().is_some() {
        world.see(clear(moving()));
    }
    world.signal(EventSource::Onvif, SignalState::Active, at(world.stage.now));
    assert_eq!(world.ours(), None);
    world.follow();
    for _ in 0..50 {
        world.see(clear(moving()));
    }
    assert!(world.ours().is_some());
    assert_eq!(world.engine.open_events().count(), 1);
}

mod round_2 {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Piece {
        Moves,
        Still,
        /// Reports that are missing, as many as the frames around them allow within 1 s.
        Short,
        /// One more.
        Long,
    }

    /// Every order of 7 pieces: an event is open after a moving frame exactly if 3 of the last 5
    /// frames that were heard since the last long hole move, or if it was open before.
    #[test]
    fn every_pattern_with_holes_starts_exactly_as_the_rule_says() {
        use Piece::{Long, Moves, Short, Still};
        let mut starts = 0;
        for pattern in 0..4_usize.pow(7) {
            let pieces: Vec<_> = (0..7)
                .map(|place| [Moves, Still, Short, Long][pattern / 4_usize.pow(place) % 4])
                .collect();
            let mut stage = Stage::new();
            stage.play(clear(STILL), 5);
            let (mut heard, mut hole) = (vec![], 0);
            let mut is_started = false;
            for piece in &pieces {
                match piece {
                    Short => hole += 4,
                    Long => hole += 5,
                    Moves | Still => {
                        if hole > 4 {
                            heard.clear();
                        }
                        stage.miss(hole);
                        hole = 0;
                        let moves = *piece == Moves;
                        heard.push(moves);
                        stage.see(clear(if moves { moving() } else { STILL }));
                        let last = heard.iter().rev().take(5);
                        is_started |= last.filter(|moves| **moves).count() >= 3;
                    }
                }
            }
            let has_start = stage
                .out
                .iter()
                .any(|signal| matches!(signal, MotionSignal::Active(_)));
            assert_eq!(has_start, is_started, "{pieces:?}");
            starts += u32::from(is_started);
        }
        assert!(starts > 1_000, "{starts}");
    }

    /// Lost reports, new rules at any moment and a camera with a source of its own.
    #[test]
    fn holes_and_new_rules_lose_no_start_and_leave_nothing_open() {
        let mut dice = Random(0x0DDB_A115_EED5_0847);
        let (mut checked, mut renewed, mut calm_ends) = (0, 0, 0);
        for run in 0..24_u64 {
            let at = |ms| super::at(ms);
            let max_open = [60, 600][usize::try_from(run % 2).unwrap()];
            let lag = [0, 1_000, 3_000][usize::try_from(run % 3).unwrap()];
            let verdict = [None, Some(1_000)][usize::try_from(run / 2 % 2).unwrap()];
            let loss = [0, 10, 40, 70][usize::try_from(run / 4 % 4).unwrap()];
            let mut world = World::new(5, max_open, lag, verdict);
            // Heard since the last long hole or new rules; the numbers of quiet ones in a row.
            let (mut heard, mut quiet, mut in_a_row): (Vec<bool>, u32, u32) = (vec![], 0, 0);
            let mut gap = 0;
            while world.stage.now < 600_000 {
                let share = [0, 5, 50, 100, 100][usize::try_from(dice.roll(5)).unwrap()];
                for _ in 0..dice.roll(300) {
                    if dice.roll(100) < loss {
                        world.pass();
                        world.stage.number += 1;
                        (gap, quiet) = (gap + 1, 0);
                        continue;
                    }
                    if gap > 4 {
                        heard.clear();
                        in_a_row = 0;
                    }
                    gap = 0;
                    match dice.roll(900) {
                        0 => {
                            world.renew_rules();
                            heard.clear();
                            (quiet, in_a_row) = (0, 0);
                            renewed += 1;
                        }
                        1..=5 => {
                            let state = [SignalState::Active, SignalState::Inactive]
                                [usize::try_from(dice.roll(2)).unwrap()];
                            world.signal(EventSource::Onvif, state, at(world.stage.now));
                        }
                        _ => {}
                    }
                    let moves = dice.roll(100) < share;
                    quiet = if moves { 0 } else { quiet + 1 };
                    let from = world.calls.len();
                    world.see(clear(if moves { moving() } else { STILL }));
                    for (_, _, signal) in &world.calls[from..] {
                        if matches!(signal, MotionSignal::Inactive(_)) {
                            calm_ends += 1;
                        }
                    }
                    heard.push(moves);
                    in_a_row = if moves { in_a_row + 1 } else { 0 };
                    let now = world.stage.now;
                    let is_near = |t: &(u64, Transition)| {
                        t.1.change == Change::Closed && t.0 + lag + 5_000 >= now
                    };
                    if in_a_row >= 5 && !world.log.iter().rev().take(30).any(is_near) {
                        checked += 1;
                        assert!(world.ours().is_some(), "run {run}: no event at {now}");
                    }
                }
            }
            world.signal(
                EventSource::Onvif,
                SignalState::Inactive,
                at(world.stage.now),
            );
            world.silence(200_000);
            assert_eq!(world.ours(), None, "run {run}: hangs open");
            assert_eq!(world.engine.latched().count(), 0, "run {run}");
        }
        assert!(
            checked > 5_000 && renewed > 20 && calm_ends > 50,
            "{checked} {renewed} {calm_ends}"
        );
    }

    /// The host is behind: each frame reaches the rules a constant time after its arrival, and none
    /// waits at any tick.
    fn behind(delay: u64) -> Vec<(i64, Option<i64>)> {
        let mut engine = Engine::new(EnginePolicy::default(), EventId::new(1).unwrap());
        let mut stage = Stage::new();
        let (mut log, mut told) = (vec![], 0);
        for frame in 0..150_u64 {
            // One person for 20 s, then nothing.
            stage.see(clear(if frame < 100 { moving() } else { STILL }));
            if frame % 5 == 0 {
                stage
                    .rules
                    .tick(at(stage.now + delay), Reports::AllRead, &mut stage.out);
            }
            engine.step(EngineInput::Tick(at(stage.now + delay)), &mut log);
            for signal in &stage.out[told..] {
                let (active, at) = match *signal {
                    MotionSignal::Active(at) => (SignalState::Active, at),
                    MotionSignal::Inactive(at) => (SignalState::Inactive, at),
                    MotionSignal::Lost(at) => {
                        let camera = World::camera();
                        let source = OURS;
                        engine.step(EngineInput::Lost { camera, source, at }, &mut log);
                        continue;
                    }
                    MotionSignal::Connected(_) => continue,
                };
                let signal = RawSignal::new(World::camera(), EventKind::Motion, OURS, active, at);
                engine.step(EngineInput::Signal(signal), &mut log);
            }
            told = stage.out.len();
        }
        let closed = log.iter().filter(|t| t.change == Change::Closed);
        let since = |time: UnixMs| time.as_i64() - EPOCH;
        closed
            .map(|t| {
                let event = &t.event;
                (since(event.started_at()), event.ended_at().map(since))
            })
            .collect()
    }

    use crate::time::UnixMs;

    #[test]
    fn a_host_that_is_behind_shows_one_person_as_one_event() {
        let expected = behind(1_800);
        assert_eq!(expected.len(), 1);
        assert_eq!(behind(2_200), expected);
    }
}

mod round_3 {
    use super::*;

    /// The signals of `frames` (when each arrives and what it shows), each read `delay` after its
    /// arrival or right after the one before it. The clock ticks at random, at least once a second,
    /// and says whether a frame that has arrived still waits: the truth if `is_told`, else always no. Also the tick of the first
    /// silence.
    fn read(
        frames: &[(u64, Shot)],
        mut delay: impl FnMut(usize) -> u64,
        is_told: bool,
        dice: &mut Random,
        until: u64,
    ) -> (Vec<MotionSignal>, Option<u64>) {
        let (mut rules, mut out, mut silent) = (MotionRules::new(HOLD), vec![], None);
        let (mut next, mut tick) = (0, 0);
        let mut due = frames[0].0 + delay(0);
        while tick <= until {
            if next < frames.len() && due <= tick {
                let (arrived, shot) = frames[next];
                let report = clear(shot).report(u64::try_from(next).unwrap());
                rules.observe(&report, at(arrived), Sensitivity::Medium, &mut out);
                next += 1;
                if let Some((arrives, _)) = frames.get(next) {
                    due = due.max(arrives + delay(next));
                }
                continue;
            }
            let waits = frames
                .get(next)
                .is_some_and(|(arrived, _)| *arrived <= tick);
            let reports = if waits && is_told {
                Reports::Waiting
            } else {
                Reports::AllRead
            };
            rules.tick(at(tick), reports, &mut out);
            if next > 0 && rules.watch() == Watch::NotWatching(NotWatching::NoFrames) {
                silent = silent.or(Some(tick));
            }
            tick += 1 + dice.roll(1_000);
        }
        // The first `Lost` has the time of the first call.
        (out.split_off(1), silent)
    }

    /// A few events, too few for the hourly limit, and then no more video.
    fn video(dice: &mut Random) -> Vec<(u64, Shot)> {
        let mut shots = vec![];
        for _ in 0..4 {
            for (most, share) in [(40, 0), (40, 90), (12, 40)] {
                for _ in 0..5 + dice.roll(most) {
                    let moves = dice.roll(100) < share;
                    shots.push(if moves { moving() } else { STILL });
                }
            }
        }
        let arrivals = (1..).map(|frame| frame * FRAME_MS);
        arrivals.zip(shots).collect()
    }

    #[test]
    fn however_late_frames_are_read_the_signals_stay_the_same() {
        let mut dice = Random(0x0847_0003_ADE5_A12B);
        let (mut starts, mut losses) = (0, 0);
        for run in 0..100 {
            let frames = video(&mut dice);
            let last = frames.last().unwrap().0;
            let (expected, on_time) = read(&frames, |_| 0, true, &mut dice, last + 40_000);
            assert!((last + 2_000..=last + 3_000).contains(&on_time.unwrap()));
            // Constant, and nobody notices, or changing with every stretch of 20 frames.
            let is_constant = run % 2 == 0;
            let mut behind = 0;
            let mut other = Random(run + 1);
            let delay = |frame: usize| {
                if frame == 0 || (!is_constant && frame.is_multiple_of(20)) {
                    behind = other.roll(9_000);
                }
                behind
            };
            let (signals, silent) = read(&frames, delay, !is_constant, &mut dice, last + 40_000);
            assert_eq!(signals, expected, "run {run}");
            let limit = last + 9_000 + 3_000;
            assert!(silent.is_some_and(|tick| (last + 1_000..=limit).contains(&tick)));
            for signal in &signals {
                starts += u32::from(matches!(signal, MotionSignal::Active(_)));
                losses += u32::from(matches!(signal, MotionSignal::Lost(_)));
            }
        }
        assert!(starts > 200 && losses > 7, "{starts} {losses}");
    }
}
