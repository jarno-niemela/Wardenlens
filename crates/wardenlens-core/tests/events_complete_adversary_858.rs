//! Adversarial tests for #858 (complete evidence, ADR 0019 section 4), public API only.
//!
//! The model has no timers and knows nothing of the engine's order of steps. It walks a 100 ms grid and
//! asks after every instant which events are hidden, and whether the ADR lets them be.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "adversarial test code"
)]

use std::collections::BTreeMap;

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, Engine, EngineInput, EnginePolicy, EventId, EventKind, EventSource,
    EventSources, FilterReason, RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const OURS: EventSource = EventSource::Analysis;

/// xorshift; the runs are the same every time.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
}

fn cam() -> CameraId {
    CameraId::new("c1").unwrap()
}

fn at(mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(T0 + i64::try_from(mono).unwrap()).unwrap(),
        mono: MonoMs::from_millis(mono),
    }
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Signal(EventSource, SignalState),
    Lost(EventSource),
    /// A frame this old.
    Frame(u64),
    /// A word about the event this many before the newest.
    Judge(u64, Verdict, bool),
}

/// Ten minutes of one camera, a step every 100 ms. Video comes and goes.
fn ops(dice: &mut Dice, sources: &[EventSource]) -> Vec<(u64, Op)> {
    let mut ops = vec![];
    let (mut has_video, mut until) = (true, 0);
    for now in (0..600_000).step_by(100) {
        if now >= until {
            has_video = !has_video || dice.roll(8) == 0;
            until = now + 1_000 + dice.roll(20_000);
        }
        if has_video && now % 1_000 == 0 {
            let late = if dice.roll(12) == 0 {
                dice.roll(8) * 1_000
            } else {
                0
            };
            ops.push((now, Op::Frame(late.min(now))));
        }
        let source =
            sources[usize::try_from(dice.roll(u64::try_from(sources.len()).unwrap())).unwrap()];
        match dice.roll(160) {
            0..=3 => ops.push((now, Op::Signal(source, SignalState::Active))),
            4 | 5 => ops.push((now, Op::Signal(source, SignalState::Inactive))),
            6 => ops.push((now, Op::Lost(source))),
            7..=16 => ops.push((now, Op::Judge(dice.roll(3), USUAL, dice.roll(2) == 0))),
            17 => {
                let light = Verdict::Filtered(FilterReason::LightChange);
                let word = [Verdict::None, Verdict::Pending, Verdict::Real, light];
                let word = word[usize::try_from(dice.roll(4)).unwrap()];
                ops.push((now, Op::Judge(dice.roll(3), word, dice.roll(2) == 0)));
            }
            _ => {}
        }
    }
    ops
}

fn engine(hold: u64, max: u64) -> Engine {
    let [hold, max] = [hold, max].map(DurationMs::from_millis);
    Engine::new(
        EnginePolicy::new(hold, max).unwrap(),
        EventId::new(1).unwrap(),
    )
}

fn input(op: Op, now: u64, opened: &[EventId]) -> EngineInput {
    let camera = cam();
    match op {
        Op::Signal(source, state) => {
            let kind = EventKind::Motion;
            EngineInput::Signal(RawSignal::new(camera, kind, source, state, at(now)))
        }
        Op::Lost(source) => EngineInput::Lost {
            camera,
            source,
            at: at(now),
        },
        Op::Frame(late) => EngineInput::Analysis {
            camera,
            at: at(now - late),
        },
        Op::Judge(back, verdict, complete) => {
            let back = usize::try_from(back).unwrap();
            let id = opened.iter().rev().nth(back).copied();
            EngineInput::Judged {
                id: id.unwrap_or(EventId::new(999_999).unwrap()),
                camera,
                verdict,
                complete,
                at: at(now),
            }
        }
    }
}

fn opened(log: &[Transition]) -> Vec<EventId> {
    let opened = log.iter().filter(|t| t.change == Change::Opened);
    opened.map(|t| t.event.id()).collect()
}

/// `with_words`: `complete` is passed on; otherwise it is always `false`.
fn play(ops: &[(u64, Op)], policy: (u64, u64), with_words: bool) -> (Vec<Transition>, Engine) {
    let (mut engine, mut log) = (engine(policy.0, policy.1), vec![]);
    for (now, op) in ops {
        let op = match *op {
            Op::Judge(back, verdict, complete) => Op::Judge(back, verdict, complete && with_words),
            op => op,
        };
        let ids = opened(&log);
        engine.step(input(op, *now, &ids), &mut log);
    }
    engine.step(EngineInput::Tick(at(700_000)), &mut log);
    (log, engine)
}

const POLICIES: [(u64, u64); 3] = [(5_000, 600_000), (1_000, 60_000), (0, 60_000)];

/// "Every other event behaves as before": without the analysis among the sources, `complete` is a word
/// that nobody hears, down to every time stamp and counter.
#[test]
fn a_camera_without_our_source_never_notices_the_word_complete() {
    let mut dice = Dice(0x0858_0001);
    let camera = [EventSource::Onvif, EventSource::Cgi, EventSource::Baichuan];
    let mut hidden = 0;
    for run in 0..60 {
        let ops = ops(&mut dice, &camera);
        let policy = POLICIES[run % 3];
        let (with, of_with) = play(&ops, policy, true);
        let (without, of_without) = play(&ops, policy, false);
        assert_eq!(with, without, "run {run}");
        assert_eq!(of_with.counters(), of_without.counters(), "run {run}");
        let is_hidden = |t: &&Transition| t.event.verdict() == USUAL;
        hidden += with.iter().filter(is_hidden).count();
    }
    assert!(hidden > 100, "{hidden}");
}

/// What the ADR asks of a hidden event.
#[derive(Default)]
struct Known {
    verdict: Option<Verdict>,
    sources: Option<EventSources>,
    closed: Option<u64>,
    /// The last word on it was a `complete` that agreed, and no frame came since.
    complete: bool,
}

/// After every instant: whatever is hidden has a lease or complete evidence and no source but ours, and what
/// has those is never shown by time alone.
#[test]
fn an_event_is_hidden_without_a_lease_exactly_if_the_adr_says_so() {
    let mut dice = Dice(0x0858_0002);
    let (mut kept, mut shown, mut joined) = (0, 0, 0);
    for run in 0..90 {
        let sources = [
            &[OURS][..],
            &[OURS, OURS, OURS, EventSource::Onvif],
            &[OURS, EventSource::Cgi],
        ][run % 3];
        let ops = ops(&mut dice, sources);
        let (hold, max) = POLICIES[run / 3 % 3];
        let mut engine = engine(hold, max);
        let mut events = BTreeMap::<EventId, Known>::new();
        let (mut newest, mut ids) = (None::<u64>, vec![]);
        let mut next = ops.iter().peekable();
        for now in (0..600_000).step_by(100) {
            let mut step = |input: Option<Op>, events: &mut BTreeMap<EventId, Known>| {
                let mut out = vec![];
                let word = match input {
                    Some(op) => input_of(op, now, &ids),
                    None => EngineInput::Tick(at(now)),
                };
                let judged = match &word {
                    EngineInput::Judged {
                        id,
                        verdict,
                        complete,
                        ..
                    } => Some((*id, *verdict, *complete)),
                    _ => None,
                };
                engine.step(word, &mut out);
                for t in &out {
                    let known = events.entry(t.event.id()).or_default();
                    let is_timer = input.is_none();
                    let had = known.verdict;
                    if had == Some(USUAL) && t.event.verdict() == Verdict::None && is_timer {
                        let ours = known.sources == Some(EventSources::of(OURS));
                        assert!(!(known.complete && ours), "run {run} at {now}: {t:?}");
                        shown += 1;
                    }
                    known.verdict = Some(t.event.verdict());
                    let sources = t.event.sources();
                    if known.sources.is_some_and(|s| s != sources) && known.complete {
                        joined += 1;
                    }
                    known.sources = Some(sources);
                    match t.change {
                        Change::Opened => ids.push(t.event.id()),
                        Change::Closed => known.closed = Some(now),
                        _ => {}
                    }
                }
                if let Some(Op::Frame(late)) = input {
                    newest = newest.max(Some(now - late));
                    for known in events.values_mut() {
                        known.complete = false;
                    }
                }
                if let Some((id, verdict, complete)) = judged
                    && let Some(known) = events.get_mut(&id)
                {
                    known.complete = complete && known.verdict == Some(verdict);
                }
            };
            step(None, &mut events);
            while let Some((_, op)) = next.next_if(|(when, _)| *when == now) {
                step(Some(*op), &mut events);
            }
            let has_lease = newest.is_some_and(|frame| now < frame + 5_000);
            for (id, known) in &events {
                let is_held = known.closed.is_none_or(|closed| now < closed + 30_000);
                let is_hidden = known.verdict.is_some_and(|v| v.filter_reason().is_some());
                if !is_held || !is_hidden || has_lease {
                    continue;
                }
                let is_ours = known.sources == Some(EventSources::of(OURS));
                assert!(known.complete && is_ours, "run {run} at {now}: {id:?}");
                kept += 1;
            }
        }
        assert_eq!(engine.counters().invalid_transitions, 0);
        assert_eq!(engine.counters().kept_evicted, 0);
    }
    assert!(
        kept > 1_000 && shown > 100 && joined > 10,
        "{kept} {shown} {joined}"
    );
}

fn input_of(op: Op, now: u64, ids: &[EventId]) -> EngineInput {
    input(op, now, ids)
}

/// Two cameras: the video of one says nothing about the other.
#[test]
fn the_lease_of_another_camera_does_not_end_complete_evidence() {
    let other = CameraId::new("c2").unwrap();
    let (mut engine, mut out) = (engine(5_000, 600_000), vec![]);
    let active = |camera: CameraId| {
        let (kind, state) = (EventKind::Motion, SignalState::Active);
        EngineInput::Signal(RawSignal::new(camera, kind, OURS, state, at(0)))
    };
    for camera in [cam(), other.clone()] {
        let at = at(0);
        engine.step(
            EngineInput::Analysis {
                camera: camera.clone(),
                at,
            },
            &mut out,
        );
        engine.step(active(camera), &mut out);
    }
    for (id, camera) in [(1, cam()), (2, other.clone())] {
        engine.step(
            EngineInput::Judged {
                id: EventId::new(id).unwrap(),
                camera,
                verdict: USUAL,
                complete: true,
                at: at(1_000),
            },
            &mut out,
        );
    }
    engine.step(
        EngineInput::Analysis {
            camera: other,
            at: at(2_000),
        },
        &mut out,
    );
    out.clear();
    engine.step(EngineInput::Tick(at(60_000)), &mut out);
    let told: Vec<_> = out
        .iter()
        .map(|t| (t.event.id().get(), t.event.verdict()))
        .collect();
    assert_eq!(told, [(2, Verdict::None)]);
}

/// "Every other event behaves as before", round 2: what is said of the video and of the end of the judge changes
/// nothing for a camera without our source.
#[test]
fn a_camera_without_our_source_never_notices_video_or_the_end_of_the_judge() {
    let mut dice = Dice(0x0858_0003);
    let camera = [EventSource::Onvif, EventSource::Cgi, EventSource::Baichuan];
    let (mut hidden, mut told) = (0, 0);
    for run in 0..60 {
        let ops = ops(&mut dice, &camera);
        let policy = POLICIES[run % 3];
        let (plain, of_plain) = play(&ops, policy, true);
        let (mut engine, mut log) = (engine(policy.0, policy.1), vec![]);
        for (now, op) in &ops {
            let ids = opened(&log);
            engine.step(input(*op, *now, &ids), &mut log);
            let (camera, at) = (cam(), at(*now));
            match dice.roll(4) {
                0 => engine.step(EngineInput::VideoArrives { camera, at }, &mut log),
                1 => engine.step(EngineInput::JudgeEnded { camera, at }, &mut log),
                _ => continue,
            }
            told += 1;
        }
        engine.step(EngineInput::Tick(at(700_000)), &mut log);
        assert_eq!(plain, log, "run {run}");
        assert_eq!(of_plain.counters(), engine.counters(), "run {run}");
        hidden += log.iter().filter(|t| t.event.verdict() == USUAL).count();
    }
    assert!(hidden > 100 && told > 1_000, "{hidden} {told}");
}
