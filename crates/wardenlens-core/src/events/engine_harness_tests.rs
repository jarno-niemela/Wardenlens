//! Shared test harness for the engine tests: a compact input language, the drive loop that
//! interleaves periodic ticks, normalised records, and the invariant check.

use std::collections::BTreeMap;

use super::{Engine, EngineInput, EnginePolicy};
use crate::camera::CameraId;
use crate::events::{
    Arrival, Change, EndReason, EventId, EventKind, EventSource, FilterReason, RawSignal,
    SignalState, Transition, Verdict,
};
use crate::time::{MonoMs, UnixMs};

/// 2023-11-14, a valid `UnixMs`: `wall = T0 + mono` unless an offset is given.
pub(super) const T0: i64 = 1_700_000_000_000;
pub(super) const A: u8 = 0;
pub(super) const B: u8 = 1;
pub(super) const C: u8 = 2;
pub(super) const ANALYSIS: u8 = 3;
pub(super) const MOTION: EventKind = EventKind::Motion;
pub(super) const PERSON: EventKind = EventKind::Person;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Op {
    Active,
    Inactive,
    Pulse,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum In {
    Sig {
        cam: char,
        kind: EventKind,
        src: u8,
        op: Op,
    },
    Lost {
        cam: char,
        src: u8,
    },
    Tick,
    Shutdown,
}

/// `(mono, wall offset from T0 or None for = mono, input)`.
pub(super) type Ev = (u64, Option<i64>, In);

pub(super) fn act(src: u8) -> In {
    sig('a', MOTION, src, Op::Active)
}
pub(super) fn ina(src: u8) -> In {
    sig('a', MOTION, src, Op::Inactive)
}
pub(super) fn sig(cam: char, kind: EventKind, src: u8, op: Op) -> In {
    In::Sig { cam, kind, src, op }
}
pub(super) fn lost(src: u8) -> In {
    In::Lost { cam: 'a', src }
}
pub(super) fn at(mono: u64, input: In) -> Ev {
    (mono, None, input)
}

pub(super) fn source(i: u8) -> EventSource {
    EventSource::ALL
        .get(usize::from(i))
        .copied()
        .unwrap_or(EventSource::Onvif)
}

pub(super) fn bit(i: u8) -> u8 {
    source(i).source_bit()
}

pub(super) fn camera(c: char) -> CameraId {
    CameraId::new(&c.to_string()).unwrap()
}

pub(super) fn arrival(wall_ms: i64, mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(wall_ms).unwrap(),
        mono: MonoMs::from_millis(mono),
    }
}

/// Wall time of a tick at monotonic `n`. It is stored only as the start of an event that follows a
/// filtered one, so any valid value will do for runs without verdict inputs.
fn tick_wall(n: u64) -> i64 {
    T0 + i64::try_from(n.min(1_000_000_000_000)).unwrap()
}

pub(super) fn engine_input(inp: In, wall_off: i64, mono: u64) -> EngineInput {
    let a = arrival(T0 + wall_off, mono);
    match inp {
        In::Sig { cam, kind, src, op } => EngineInput::Signal(RawSignal::new(
            camera(cam),
            kind,
            source(src),
            match op {
                Op::Active => SignalState::Active,
                Op::Inactive => SignalState::Inactive,
                Op::Pulse => SignalState::Pulse,
            },
            a,
        )),
        In::Lost { cam, src } => EngineInput::Lost {
            camera: camera(cam),
            source: source(src),
            at: a,
        },
        In::Tick => EngineInput::Tick(a),
        In::Shutdown => EngineInput::Shutdown(a),
    }
}

/// A normalised record: no ids and no `seq`, times relative to `T0`, so runs with different tick
/// phases compare equal.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Rec {
    pub(super) cam: char,
    pub(super) kind: u8,
    pub(super) change: u8,
    pub(super) start: i64,
    pub(super) srcs: u8,
    pub(super) end: Option<i64>,
    pub(super) reason: Option<u8>,
    /// Verdict code and filter reason code.
    pub(super) verdict: (u8, Option<u8>),
}

pub(super) fn codes(v: Verdict) -> (u8, Option<u8>) {
    (v.code(), v.filter_reason().map(FilterReason::code))
}

pub(super) const OPENED: u8 = 0;
pub(super) const UPDATED: u8 = 1;
pub(super) const CLOSED: u8 = 2;

pub(super) fn rec(t: &Transition) -> Rec {
    Rec {
        cam: t.event.camera().as_str().chars().next().unwrap(),
        kind: t.event.kind().event_code().unwrap(),
        change: match t.change {
            Change::Opened => OPENED,
            Change::Updated => UPDATED,
            Change::Closed => CLOSED,
        },
        start: t.event.started_at().as_i64() - T0,
        srcs: t.event.sources().bits(),
        end: t.event.ended_at().map(|e| e.as_i64() - T0),
        reason: t.event.end_reason().map(EndReason::code),
        verdict: codes(t.event.verdict()),
    }
}

/// An expected record on camera `a`, kind motion.
pub(super) fn opened(start: i64, srcs: u8) -> Rec {
    Rec {
        cam: 'a',
        kind: 1,
        change: OPENED,
        start,
        srcs,
        end: None,
        reason: None,
        verdict: (0, None),
    }
}
pub(super) fn updated(start: i64, srcs: u8) -> Rec {
    Rec {
        change: UPDATED,
        ..opened(start, srcs)
    }
}
pub(super) fn closed(start: i64, end: i64, reason: EndReason, srcs: u8) -> Rec {
    Rec {
        change: CLOSED,
        end: Some(end),
        reason: Some(reason.code()),
        ..opened(start, srcs)
    }
}
impl Rec {
    pub(super) fn on(mut self, cam: char, kind: EventKind) -> Self {
        self.cam = cam;
        self.kind = kind.event_code().unwrap();
        self
    }
}

pub(super) fn norm(mut v: Vec<Rec>) -> Vec<Rec> {
    v.sort();
    v
}

pub(super) fn policy(hold: u64, max: u64, burst: u64) -> EnginePolicy {
    EnginePolicy::unchecked(hold, max, burst)
}

pub(super) fn engine(p: EnginePolicy) -> Engine {
    Engine::new(p, EventId::new(1).unwrap())
}

/// The input loop every run shares: events and periodic ticks in time order, then a final tick at
/// `end`. `first` is the tick phase; periodic ticks stop after `stop`.
pub(super) fn drive(
    evs: &[Ev],
    period: Option<u64>,
    first: Option<u64>,
    stop: u64,
    end: u64,
    feed: &mut dyn FnMut(EngineInput, u64),
) {
    let mut next = first;
    let mut idx = 0;
    loop {
        let next_ev = evs.get(idx).map(|x| x.0);
        match (next_ev, next, period) {
            (Some(due), Some(tick), Some(gap)) if tick < due => {
                feed(engine_input(In::Tick, tick_wall(tick) - T0, tick), tick);
                next = Some(tick + gap);
            }
            (Some(_), _, _) => {
                let (m, w, inp) = evs[idx];
                feed(
                    engine_input(inp, w.unwrap_or_else(|| i64::try_from(m).unwrap()), m),
                    m,
                );
                idx += 1;
            }
            (None, Some(tick), Some(gap)) if tick <= end.min(stop) => {
                feed(engine_input(In::Tick, tick_wall(tick) - T0, tick), tick);
                next = Some(tick + gap);
            }
            _ => break,
        }
    }
    feed(engine_input(In::Tick, tick_wall(end) - T0, end), end);
}

/// Runs one engine over `evs`; returns every transition in order.
pub(super) fn run_raw(
    p: EnginePolicy,
    evs: &[Ev],
    period: Option<u64>,
    first: Option<u64>,
    stop: u64,
    end: u64,
) -> Vec<Transition> {
    let mut e = engine(p);
    let mut out = Vec::new();
    drive(evs, period, first, stop, end, &mut |inp, _| {
        e.step(inp, &mut out);
    });
    assert_eq!(
        e.counters().invalid_transitions,
        0,
        "the engine built an event the model refused"
    );
    out
}

pub(super) fn run(p: EnginePolicy, evs: &[Ev], period: Option<u64>, end: u64) -> Vec<Rec> {
    let raw = run_raw(p, evs, period, period, u64::MAX, end);
    // seq strictly increases from 1 without gaps (the service folds the log by seq).
    for (i, t) in raw.iter().enumerate() {
        assert_eq!(
            t.seq,
            u64::try_from(i).unwrap() + 1,
            "seq must count 1, 2, 3 ..."
        );
    }
    raw.iter().map(rec).collect()
}

/// Per-key invariants on one run's un-normalised output: at most one open event, no overlap,
/// `ended >= started`, duration `<= max_open`, sources never shrink, every `Opened` is `Closed`.
pub(super) fn check(out: &[Rec], max: u64, ctx: &str) {
    check_with(out, max, ctx, true);
}

/// `wall_sane` false skips the wall-time overlap test: after a wall step an event may start (in wall time)
/// before the previous one's recorded end; exclusivity in output order is still checked.
pub(super) fn check_with(out: &[Rec], max: u64, ctx: &str, wall_sane: bool) {
    let mut open: BTreeMap<(char, u8), (i64, u8)> = BTreeMap::new();
    let mut last_end: BTreeMap<(char, u8), i64> = BTreeMap::new();
    for r in out {
        let k = (r.cam, r.kind);
        match r.change {
            OPENED => {
                assert!(!open.contains_key(&k), "{ctx}: two open events on {k:?}");
                assert!(
                    !wall_sane || r.start >= *last_end.get(&k).unwrap_or(&i64::MIN),
                    "{ctx}: overlap on {k:?}"
                );
                open.insert(k, (r.start, r.srcs));
            }
            UPDATED => {
                let c = open
                    .get_mut(&k)
                    .unwrap_or_else(|| panic!("{ctx}: update without open"));
                assert_eq!(r.srcs & c.1, c.1, "{ctx}: sources shrank");
                assert_ne!(r.srcs, c.1, "{ctx}: an Updated that changed nothing");
                c.1 = r.srcs;
            }
            _ => {
                let c = open
                    .remove(&k)
                    .unwrap_or_else(|| panic!("{ctx}: close without open"));
                let end = r.end.unwrap();
                assert!(end >= c.0, "{ctx}: ended before started");
                assert!(
                    end - c.0 <= i64::try_from(max).unwrap(),
                    "{ctx}: duration {} > max_open {max}",
                    end - c.0
                );
                last_end.insert(k, end);
            }
        }
    }
    assert!(
        open.is_empty(),
        "{ctx}: an Opened was never Closed: {open:?}"
    );
}
