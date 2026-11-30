//! Adversarial tests for #311 (the pure event engine, ADR 0007 section 4), public API only.
//!
//! The oracle here is written from the ADR appendix B prototype text, independently of the PR's own
//! oracle, and the generator adds what the PR's generator does not: late (out-of-order) monotonic
//! times, `Shutdown` in the middle of a run followed by more input, `client_disconnect`, all three
//! sources, a third kind and the real public policy (burst 10). Every step is also checked against
//! the engine's own open set (`open_events`) and the step bound.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    clippy::doc_markdown,
    clippy::print_stderr,
    clippy::manual_assert,
    reason = "adversarial test code"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, EnginePolicyError, EventId,
    EventKind, EventSource, MAX_ENGINE_KEYS, RawSignal, SignalState, Transition,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const MAX_WALL: i64 = 4_102_444_799_999;

fn cam(c: char) -> CameraId {
    CameraId::new(&c.to_string()).unwrap()
}

fn arr(wall: i64, mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(wall).unwrap(),
        mono: MonoMs::from_millis(mono),
    }
}

fn policy(hold: u64, max: u64) -> EnginePolicy {
    EnginePolicy::new(DurationMs::from_millis(hold), DurationMs::from_millis(max)).unwrap()
}

// ------------------------------------------------------------------ the oracle (ADR appendix B)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Active,
    Inactive,
    Pulse,
}

#[derive(Clone, Copy, Debug)]
enum In {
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

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rec {
    cam: char,
    kind: u8,
    change: u8, // 0 opened, 1 updated, 2 closed
    srcs: u8,
    start: i64,
    end: Option<i64>,
    reason: Option<u8>,
}

struct OOpen {
    seen: u8,
    sw: i64,
    sm: u64,
    hold: Option<(u64, i64)>,
}
struct OPend {
    sw: i64,
    sm: u64,
    srcs: u8,
    stop: Option<(i64, u64)>,
    lost: bool,
}
struct OKey {
    active: u8,
    latched: u8,
    ev: Option<OOpen>,
    pend: Vec<OPend>,
    tokens: u64,
    refill_at: u64,
}
impl OKey {
    fn new() -> Self {
        Self {
            active: 0,
            latched: 0,
            ev: None,
            pend: Vec::new(),
            tokens: 10,
            refill_at: 0,
        }
    }
    fn refill(&mut self, t: u64) {
        let n = t.saturating_sub(self.refill_at) / 10_000;
        if self.tokens + n >= 10 {
            self.tokens = 10;
            self.refill_at = t;
        } else {
            self.tokens += n;
            self.refill_at += n * 10_000;
        }
    }
    fn take(&mut self, t: u64) -> bool {
        self.refill(t);
        if self.tokens > 0 {
            self.tokens -= 1;
            true
        } else {
            false
        }
    }
    fn token_at(&self) -> u64 {
        if self.tokens > 0 {
            self.refill_at
        } else {
            self.refill_at.saturating_add(10_000)
        }
    }
}

struct Oracle {
    keys: BTreeMap<(char, u8), OKey>,
    hold: u64,
    max: u64,
    last: u64,
}

fn clamp(end: i64, start: i64) -> i64 {
    end.max(start)
        .min(start.saturating_add(3_600_000))
        .min(MAX_WALL)
}

impl Oracle {
    fn close(k: &mut OKey, id: (char, u8), end: i64, r: EndReason, out: &mut Vec<Rec>) {
        if let Some(e) = k.ev.take() {
            out.push(Rec {
                cam: id.0,
                kind: id.1,
                change: 2,
                srcs: e.seen,
                start: e.sw,
                end: Some(clamp(end, e.sw)),
                reason: Some(r.code()),
            });
        }
    }
    fn open(k: &mut OKey, id: (char, u8), srcs: u8, sw: i64, sm: u64, out: &mut Vec<Rec>) {
        k.ev = Some(OOpen {
            seen: srcs,
            sw,
            sm,
            hold: None,
        });
        out.push(Rec {
            cam: id.0,
            kind: id.1,
            change: 0,
            srcs,
            start: sw,
            end: None,
            reason: None,
        });
    }
    fn expire(&mut self, m: u64, out: &mut Vec<Rec>) {
        let (max, hold) = (self.max, self.hold);
        for (id, k) in &mut self.keys {
            loop {
                let mut due: Option<(u64, u8)> = None;
                if let Some(e) = &k.ev {
                    if let Some((dl, _)) = e.hold {
                        due = Some((dl, 0));
                    }
                    let mx = (e.sm.saturating_add(max), 1u8);
                    due = Some(due.map_or(mx, |d| d.min(mx)));
                } else if !k.pend.is_empty() {
                    due = Some((k.token_at(), 2));
                }
                let Some((d, ty)) = due else { break };
                if d > m {
                    break;
                }
                let holding = k.ev.as_ref().is_some_and(|e| e.hold.is_some());
                if ty < 2 && holding {
                    let stop = k.ev.as_ref().unwrap().hold.unwrap().1;
                    Self::close(k, *id, stop, EndReason::Stopped, out);
                } else if ty == 1 {
                    let end = k.ev.as_ref().unwrap().sw + max as i64;
                    k.latched |= k.active;
                    k.active = 0;
                    Self::close(k, *id, end, EndReason::MaxDuration, out);
                } else {
                    k.take(d);
                    let p = k.pend.remove(0);
                    Self::open(k, *id, p.srcs, p.sw, p.sm, out);
                    match (p.stop, p.lost) {
                        (Some((sw, _)), true) => {
                            Self::close(k, *id, sw, EndReason::SourceLost, out);
                        }
                        (Some((sw, sm)), false) => {
                            if let Some(e) = &mut k.ev {
                                e.hold = Some((sm.saturating_add(hold), sw));
                            }
                        }
                        (None, _) => {}
                    }
                }
            }
        }
    }
    fn active(&mut self, id: (char, u8), b: u8, wall: i64, m: u64, out: &mut Vec<Rec>) {
        let hold = self.hold;
        let k = self.keys.entry(id).or_insert_with(OKey::new);
        if k.latched & b != 0 {
            return;
        }
        k.active |= b;
        if let Some(e) = &mut k.ev {
            e.hold = None;
            if e.seen & b == 0 {
                e.seen |= b;
                out.push(Rec {
                    cam: id.0,
                    kind: id.1,
                    change: 1,
                    srcs: e.seen,
                    start: e.sw,
                    end: None,
                    reason: None,
                });
            }
        } else if !k.pend.is_empty() {
            let full = k.pend.len() >= 4;
            let last = k.pend.last_mut().unwrap();
            let flap =
                matches!(last.stop, Some((_, sm)) if !last.lost && m.saturating_sub(sm) < hold);
            if last.stop.is_none() {
                last.srcs |= b;
            } else if flap {
                last.srcs |= b;
                last.stop = None;
            } else if !full {
                k.pend.push(OPend {
                    sw: wall,
                    sm: m,
                    srcs: b,
                    stop: None,
                    lost: false,
                });
            } else {
                last.srcs |= b;
                last.stop = None;
                last.lost = false;
            }
        } else if k.take(m) {
            Self::open(k, id, b, wall, m, out);
        } else {
            k.pend.push(OPend {
                sw: wall,
                sm: m,
                srcs: b,
                stop: None,
                lost: false,
            });
        }
    }
    fn inactive(&mut self, id: (char, u8), b: u8, wall: i64, m: u64) {
        let hold = self.hold;
        let k = self.keys.entry(id).or_insert_with(OKey::new);
        if k.latched & b != 0 {
            k.latched &= !b;
            return;
        }
        k.active &= !b;
        if k.active == 0 {
            if let Some(e) = &mut k.ev {
                if e.hold.is_none() {
                    e.hold = Some((m.saturating_add(hold), wall));
                }
            } else if let Some(p) = k.pend.last_mut()
                && p.stop.is_none()
            {
                p.stop = Some((wall, m));
            }
        }
    }
    fn step(&mut self, inp: In, wall: i64, mono: u64, out: &mut Vec<Rec>) {
        if let In::Sig { kind, .. } = inp
            && kind.event_code().is_none()
        {
            return; // rejected before anything (counted drop)
        }
        let m = mono.max(self.last);
        self.last = m;
        self.expire(m, out);
        match inp {
            In::Sig { cam, kind, src, op } => {
                let id = (cam, kind.event_code().unwrap());
                let b = 1u8 << src;
                match op {
                    Op::Active => self.active(id, b, wall, m, out),
                    Op::Inactive => self.inactive(id, b, wall, m),
                    Op::Pulse => {
                        self.active(id, b, wall, m, out);
                        self.inactive(id, b, wall, m);
                    }
                }
            }
            In::Lost { cam, src } => {
                let b = 1u8 << src;
                for (id, k) in self.keys.iter_mut().filter(|(id, _)| id.0 == cam) {
                    k.latched &= !b;
                    if k.ev.as_ref().is_some_and(|e| e.hold.is_some()) {
                        continue;
                    }
                    k.active &= !b;
                    if k.active == 0 {
                        if k.ev.is_some() {
                            Self::close(k, *id, wall, EndReason::SourceLost, out);
                        } else if let Some(p) = k.pend.last_mut()
                            && p.stop.is_none()
                        {
                            p.stop = Some((wall, m));
                            p.lost = true;
                        }
                    }
                }
            }
            In::Tick => {}
            In::Shutdown => {
                for (id, k) in &mut self.keys {
                    Self::close(k, *id, wall, EndReason::Restart, out);
                    k.pend.clear();
                    k.active = 0;
                }
            }
        }
        self.expire(m, out);
    }
}

// ------------------------------------------------------------------ driving the real engine

fn src_of(i: u8) -> EventSource {
    EventSource::ALL[usize::from(i)]
}

fn input(inp: In, wall: i64, mono: u64) -> EngineInput {
    let at = arr(wall, mono);
    match inp {
        In::Sig {
            cam: c,
            kind,
            src,
            op,
        } => EngineInput::Signal(RawSignal::new(
            cam(c),
            kind,
            src_of(src),
            match op {
                Op::Active => SignalState::Active,
                Op::Inactive => SignalState::Inactive,
                Op::Pulse => SignalState::Pulse,
            },
            at,
        )),
        In::Lost { cam: c, src } => EngineInput::Lost {
            camera: cam(c),
            source: src_of(src),
            at,
        },
        In::Tick => EngineInput::Tick(at),
        In::Shutdown => EngineInput::Shutdown(at),
    }
}

fn rec(t: &Transition) -> Rec {
    let e = &t.event;
    Rec {
        cam: e.camera().as_str().chars().next().unwrap(),
        kind: e.kind().event_code().unwrap(),
        change: match t.change {
            Change::Opened => 0,
            Change::Updated => 1,
            _ => 2,
        },
        srcs: e.sources().bits(),
        start: e.started_at().as_i64(),
        end: e.ended_at().map(UnixMs::as_i64),
        reason: e.end_reason().map(EndReason::code),
    }
}

/// Runs the real engine with per-step checks: the step bound, `seq` +1, ids strictly increasing,
/// at most one open event per key, the fold of the transitions equals `open_events()`, no refused
/// transition, `scheduled() <= key_count()`.
fn run_checked(p: EnginePolicy, evs: &[(u64, i64, In)]) -> Vec<Rec> {
    let mut e = Engine::new(p, EventId::new(1).unwrap());
    let mut all = Vec::new();
    let mut seq = 0u64;
    let mut last_id = 0u64;
    // id -> (camera, kind code, sources, started)
    let mut open: BTreeMap<i64, (String, u8, u8, i64)> = BTreeMap::new();
    for (i, (mono, wall, inp)) in evs.iter().enumerate() {
        let mut out = Vec::new();
        e.step(input(*inp, *wall, *mono), &mut out);
        assert!(
            out.len() <= 8 * e.key_count() + 8,
            "step {i}: {} transitions for {} keys",
            out.len(),
            e.key_count()
        );
        for t in &out {
            seq += 1;
            assert_eq!(t.seq, seq, "step {i}: seq skipped or repeated");
            let id = t.event.id().as_i64().unwrap();
            let key = (
                t.event.camera().as_str().to_owned(),
                t.event.kind().event_code().unwrap(),
            );
            match t.change {
                Change::Opened => {
                    assert!(id as u64 > last_id, "step {i}: id not increasing");
                    last_id = id as u64;
                    assert!(
                        !open
                            .values()
                            .any(|v| (v.0.as_str(), v.1) == (key.0.as_str(), key.1)),
                        "step {i}: second open event on {key:?}"
                    );
                    open.insert(
                        id,
                        (
                            key.0,
                            key.1,
                            t.event.sources().bits(),
                            t.event.started_at().as_i64(),
                        ),
                    );
                }
                Change::Updated => {
                    let o = open
                        .get_mut(&id)
                        .expect("Updated of an event that is not open");
                    let s = t.event.sources().bits();
                    assert_eq!(s & o.2, o.2, "step {i}: sources shrank");
                    assert_ne!(s, o.2, "step {i}: Updated without a new source");
                    o.2 = s;
                }
                _ => {
                    let o = open
                        .remove(&id)
                        .expect("Closed of an event that is not open");
                    assert_eq!(
                        t.event.sources().bits() & o.2,
                        o.2,
                        "step {i}: sources shrank"
                    );
                    let end = t.event.ended_at().unwrap().as_i64();
                    assert!(end >= o.3, "step {i}: ended before started");
                }
            }
            all.push(rec(t));
        }
        let view: BTreeMap<i64, (String, u8, u8, i64)> = e
            .open_events()
            .map(|v| {
                (
                    v.id.as_i64().unwrap(),
                    (
                        v.camera.as_str().to_owned(),
                        v.kind.event_code().unwrap(),
                        v.sources.bits(),
                        v.started_at.as_i64(),
                    ),
                )
            })
            .collect();
        assert_eq!(
            view, open,
            "step {i}: open_events() differs from the transitions"
        );
        assert_eq!(e.counters().invalid_transitions, 0, "step {i}");
        assert!(e.scheduled() <= e.key_count(), "step {i}");
    }
    all
}

fn run_oracle(hold: u64, max: u64, evs: &[(u64, i64, In)]) -> Vec<Rec> {
    let mut o = Oracle {
        keys: BTreeMap::new(),
        hold,
        max,
        last: 0,
    };
    let mut out = Vec::new();
    for (mono, wall, inp) in evs {
        o.step(*inp, *wall, *mono, &mut out);
    }
    out
}

fn norm(mut v: Vec<Rec>) -> Vec<Rec> {
    v.sort();
    v
}

// ------------------------------------------------------------------ generator

type Raw = (u8, u64, u8, u8, u8, u8, u8);

fn build(raw: &[Raw], storm: bool) -> Vec<(u64, i64, In)> {
    let mut t = 0u64;
    let mut evs = Vec::new();
    for (class, gap, c, kind, src, act, late) in raw {
        let g = if storm {
            gap % 120
        } else {
            match class % 20 {
                0 => gap % 700_000,
                1..=2 => gap % 70_000,
                3..=9 => gap % 12_000,
                _ => gap % 1500,
            }
        };
        t += g;
        // one input in eight is "late": its mono is up to 9 s before the engine's clock (S8)
        let mono = if late % 8 == 0 {
            t.saturating_sub(u64::from(*late) * 40)
        } else {
            t
        };
        let cam = if c % 4 == 0 { 'b' } else { 'a' };
        let kind = match if storm { kind % 64 } else { kind % 16 } {
            0 => EventKind::ClientDisconnect,
            1..=3 => EventKind::Person,
            4 => EventKind::Tamper,
            _ => EventKind::Motion,
        };
        let src = src % 3;
        // a storm is mostly pulses (each a whole activity) so the bucket empties and the queue fills
        let a = if storm {
            (act % 32).saturating_add(14).min(31)
        } else {
            act % 32
        };
        let op = |op| In::Sig { cam, kind, src, op };
        let inp = match a {
            0..=12 => op(Op::Active),
            13..=23 => op(Op::Inactive),
            24..=27 => op(Op::Pulse),
            28..=29 => In::Lost { cam, src },
            30 => In::Tick,
            _ => In::Shutdown,
        };
        // keep storms from shutting down too often: only one in four of their draws above 27 is a Shutdown
        let inp = if storm && a == 31 && act % 4 != 0 {
            op(Op::Pulse)
        } else {
            inp
        };
        let inp = if storm && (28..31).contains(&a) && act % 2 == 0 {
            op(Op::Pulse)
        } else {
            inp
        };
        // one input in five has its wall clock stepped by up to +-3 hours (NTP, ADR 0007 section 3)
        let skew = if late % 5 == 1 {
            (i64::from(*class) - 128) * 84_000
        } else {
            0
        };
        evs.push((mono, T0 + mono as i64 + skew, inp));
    }
    // far past every deadline, then a final shutdown: every Opened must be Closed
    evs.push((t + 8_000_000, T0 + (t + 8_000_000) as i64, In::Tick));
    evs.push((t + 8_000_001, T0 + (t + 8_000_001) as i64, In::Shutdown));
    evs
}

fn arb() -> impl Strategy<Value = (u64, u64, Vec<(u64, i64, In)>)> {
    let raw = || {
        prop::collection::vec(
            (
                any::<u8>(),
                any::<u64>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
                any::<u8>(),
            ),
            10..160,
        )
    };
    (
        prop::sample::select(vec![0u64, 1, 999, 5000, 60_000]),
        prop::sample::select(vec![60_000u64, 600_000, 3_600_000]),
        raw(),
        any::<bool>(),
    )
        .prop_map(|(hold, max, raw, storm)| {
            // a storm needs short holds so quick activities do not merge and the bucket empties
            let hold = if storm { hold.min(1) } else { hold };
            (hold, max, build(&raw, storm))
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    /// The engine equals an independent port of the ADR prototype on inputs the PR's own generator
    /// never produces (late monos, mid-run Shutdown, client_disconnect, three sources, burst 10), and
    /// every step keeps the per-step invariants.
    #[test]
    fn engine_matches_independent_prototype_with_late_inputs_and_shutdowns(
        (hold, max, evs) in arb()
    ) {
        let got = run_checked(policy(hold, max), &evs);
        let want = run_oracle(hold, max, &evs);
        prop_assert_eq!(norm(got.clone()), norm(want));
        // every Opened was Closed by the final shutdown
        let opened = got.iter().filter(|r| r.change == 0).count();
        let closed = got.iter().filter(|r| r.change == 2).count();
        prop_assert_eq!(opened, closed);
    }
}

// ------------------------------------------------------------------ table-driven boundaries

fn steps(e: &mut Engine, evs: &[(u64, i64, In)]) -> Vec<Rec> {
    let mut out = Vec::new();
    for (mono, wall, inp) in evs {
        e.step(input(*inp, *wall, *mono), &mut out);
    }
    out.iter().map(rec).collect()
}

fn a(op: Op) -> In {
    In::Sig {
        cam: 'a',
        kind: EventKind::Motion,
        src: 0,
        op,
    }
}

#[test]
fn policy_bounds_are_exact() {
    let ms = DurationMs::from_millis;
    assert!(EnginePolicy::new(ms(60_000), ms(60_000)).is_ok());
    assert_eq!(
        EnginePolicy::new(ms(60_001), ms(60_000)),
        Err(EnginePolicyError::HoldTooLong)
    );
    assert_eq!(
        EnginePolicy::new(ms(0), ms(59_999)),
        Err(EnginePolicyError::MaxOpenTooShort)
    );
    assert!(EnginePolicy::new(ms(0), ms(3_600_000)).is_ok());
    assert_eq!(
        EnginePolicy::new(ms(0), ms(3_600_001)),
        Err(EnginePolicyError::MaxOpenTooLong)
    );
    assert_eq!(
        EnginePolicy::new(ms(u64::MAX), ms(u64::MAX)),
        Err(EnginePolicyError::HoldTooLong)
    );
    let d = EnginePolicy::default();
    assert_eq!(
        (d.hold().as_millis(), d.max_open().as_millis()),
        (5000, 600_000)
    );
}

/// hold 60 s with max_open 60 s (both at their bounds): an event held from 1 ms before its max
/// deadline closes `stopped` at the stop, never `max_duration`, and never latches.
#[test]
fn max_hold_with_min_max_open_closes_stopped_at_the_max_deadline() {
    let mut e = Engine::new(policy(60_000, 60_000), EventId::new(1).unwrap());
    let r = steps(
        &mut e,
        &[
            (0, T0, a(Op::Active)),
            (59_999, T0 + 59_999, a(Op::Inactive)),
            (60_000, T0 + 60_000, In::Tick),
        ],
    );
    assert_eq!(r.len(), 2);
    assert_eq!(r[1].end, Some(T0 + 59_999));
    assert_eq!(r[1].reason, Some(EndReason::Stopped.code()));
    assert_eq!(e.latched().count(), 0);
    // the same source opens a new event at once
    let r = steps(&mut e, &[(60_001, T0 + 60_001, a(Op::Active))]);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].change, 0);
}

/// The bucket with the real public policy: burst 10, the 11th open waits until exactly 10,000 ms
/// after the first take (not 9,999), with its original start.
#[test]
fn public_policy_bucket_defers_the_eleventh_to_exactly_ten_seconds() {
    let mut e = Engine::new(policy(0, 600_000), EventId::new(1).unwrap());
    let mut evs = Vec::new();
    for i in 0..11u64 {
        evs.push((i * 10, T0 + (i * 10) as i64, a(Op::Pulse)));
    }
    let r = steps(&mut e, &evs);
    assert_eq!(r.iter().filter(|r| r.change == 0).count(), 10);
    assert_eq!(steps(&mut e, &[(9_999, T0 + 9_999, In::Tick)]), vec![]);
    let r = steps(&mut e, &[(10_000, T0 + 10_000, In::Tick)]);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(r[0].start, T0 + 100);
    assert_eq!(r[1].end, Some(T0 + 100));
}

/// SEC-2: a flood of cameras is capped at MAX_ENGINE_KEYS keys; the rest is counted, a Lost or a
/// Tick for a dropped camera is a no-op, and a key already held keeps working.
#[test]
fn key_flood_is_capped_counted_and_keeps_existing_keys_working() {
    let mut e = Engine::new(policy(0, 600_000), EventId::new(1).unwrap());
    let mut out = Vec::new();
    let kinds = [
        EventKind::Motion,
        EventKind::Person,
        EventKind::Vehicle,
        EventKind::Animal,
        EventKind::Intrusion,
        EventKind::LineCross,
        EventKind::Tamper,
        EventKind::SmartEvent,
    ];
    let mut mono = 0u64;
    for c in 0..1100u32 {
        let id = CameraId::new(&format!("c{c}")).unwrap();
        for k in kinds {
            mono += 1;
            e.step(
                EngineInput::Signal(RawSignal::new(
                    id.clone(),
                    k,
                    EventSource::Onvif,
                    SignalState::Active,
                    arr(T0 + mono as i64, mono),
                )),
                &mut out,
            );
        }
    }
    assert_eq!(e.key_count(), MAX_ENGINE_KEYS);
    assert_eq!(
        e.counters().dropped_keys,
        (1100 * 8 - MAX_ENGINE_KEYS) as u64
    );
    assert_eq!(e.open_events().count(), MAX_ENGINE_KEYS);
    assert!(e.scheduled() <= MAX_ENGINE_KEYS);
    out.clear();
    e.step(
        EngineInput::Lost {
            camera: CameraId::new("c1099").unwrap(),
            source: EventSource::Onvif,
            at: arr(T0 + 100_000, 100_000),
        },
        &mut out,
    );
    assert_eq!(out, vec![]);
    e.step(
        EngineInput::Lost {
            camera: CameraId::new("c0").unwrap(),
            source: EventSource::Onvif,
            at: arr(T0 + 100_001, 100_001),
        },
        &mut out,
    );
    assert_eq!(out.len(), 8, "Lost closes the 8 keys of one camera");
    out.clear();
    e.step(EngineInput::Shutdown(arr(T0 + 200_000, 200_000)), &mut out);
    assert_eq!(out.len(), MAX_ENGINE_KEYS - 8);
    assert!(out.len() <= 8 * e.key_count() + 8);
    assert_eq!(e.scheduled(), 0);
    assert_eq!(e.open_events().count(), 0);
}

/// Long run on one key: a day of flapping under the public policy keeps state bounded (one deadline
/// entry per key, at most 4 pending opens coalesced and counted), and every event closes.
#[test]
fn a_day_of_flapping_keeps_the_state_bounded() {
    let mut e = Engine::new(policy(1000, 600_000), EventId::new(1).unwrap());
    let mut out = Vec::new();
    let mut opened = 0u64;
    let mut closed = 0u64;
    let mut mono = 0u64;
    while mono < 86_400_000 {
        for (src, st) in [
            (EventSource::Onvif, SignalState::Active),
            (EventSource::Baichuan, SignalState::Pulse),
            (EventSource::Onvif, SignalState::Inactive),
        ] {
            mono += 700;
            e.step(
                EngineInput::Signal(RawSignal::new(
                    cam('a'),
                    EventKind::Motion,
                    src,
                    st,
                    arr(T0 + mono as i64, mono),
                )),
                &mut out,
            );
        }
        assert!(e.scheduled() <= 1);
        for t in out.drain(..) {
            match t.change {
                Change::Opened => opened += 1,
                Change::Closed => closed += 1,
                _ => {}
            }
        }
    }
    e.step(
        EngineInput::Tick(arr(T0 + mono as i64 + 10_000_000, mono + 10_000_000)),
        &mut out,
    );
    for t in out.drain(..) {
        if t.change == Change::Closed {
            closed += 1;
        }
    }
    assert_eq!(opened, closed);
    // 360 opens per hour sustained is the ceiling (rule 7), plus the burst
    assert!(opened <= 24 * 360 + 10, "{opened} opens in a day");
    assert_eq!(e.counters().invalid_transitions, 0);
}

/// The step after an id-space exhaustion must not leave a source half-active such that a later
/// stop and a later start lose the activity: the engine counts the refusal and keeps running.
#[test]
fn id_exhaustion_is_counted_and_never_panics() {
    let mut e = Engine::new(policy(0, 600_000), EventId::new(i64::MAX as u64).unwrap());
    let r = steps(
        &mut e,
        &[
            (0, T0, a(Op::Pulse)),
            (10, T0 + 10, a(Op::Pulse)),
            (20, T0 + 20, a(Op::Active)),
            (30, T0 + 30, a(Op::Inactive)),
            (40, T0 + 40, In::Lost { cam: 'a', src: 0 }),
            (900_000, T0 + 900_000, In::Tick),
            (900_001, T0 + 900_001, In::Shutdown),
        ],
    );
    assert_eq!(r.iter().filter(|r| r.change == 0).count(), 1);
    assert_eq!(r.iter().filter(|r| r.change == 2).count(), 1);
    assert_eq!(e.counters().dropped_ids_exhausted, 2);
}

/// End-time saturation for every close path near the end of 2099: restart and source_lost at the
/// largest wall time, max_duration from a start 1 ms before it.
#[test]
fn every_close_path_saturates_at_the_largest_wall_time() {
    for close in [In::Shutdown, In::Lost { cam: 'a', src: 0 }] {
        let mut e = Engine::new(policy(5000, 600_000), EventId::new(1).unwrap());
        let r = steps(
            &mut e,
            &[(0, MAX_WALL - 1, a(Op::Active)), (10, MAX_WALL, close)],
        );
        assert_eq!(r[1].end, Some(MAX_WALL));
    }
    let mut e = Engine::new(policy(5000, 3_600_000), EventId::new(1).unwrap());
    let r = steps(
        &mut e,
        &[
            (0, MAX_WALL - 1, a(Op::Active)),
            (u64::MAX, MAX_WALL, In::Tick),
        ],
    );
    assert_eq!(r[1].end, Some(MAX_WALL));
    assert_eq!(r[1].reason, Some(EndReason::MaxDuration.code()));
}

/// P7: the generator above reaches the branches it is meant to attack.
#[test]
fn the_adversarial_generator_reaches_every_attacked_branch() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = arb();
    let mut seen = BTreeMap::<&str, u32>::new();
    for _ in 0..512 {
        let (hold, max, evs) = strat.new_tree(&mut runner).unwrap().current();
        let mut e = Engine::new(policy(hold, max), EventId::new(1).unwrap());
        let mut out = Vec::new();
        let mut last = 0u64;
        for (i, (mono, wall, inp)) in evs.iter().enumerate() {
            if *mono < last {
                *seen.entry("late").or_default() += 1;
            }
            last = last.max(*mono);
            if matches!(inp, In::Shutdown) && i + 1 < evs.len() {
                *seen.entry("mid_shutdown").or_default() += 1;
            }
            e.step(input(*inp, *wall, *mono), &mut out);
        }
        let k = e.counters();
        for (name, n) in [
            ("pending", k.pending_opens),
            ("coalesced", k.coalesced_opens),
            ("latch", k.latches_set),
            ("discarded", k.discarded_pending),
            ("client_disconnect", k.dropped_client_disconnect),
        ] {
            if n > 0 {
                *seen.entry(name).or_default() += 1;
            }
        }
        for t in &out {
            if let Some(r) = t.event.end_reason() {
                *seen.entry(r.as_str()).or_default() += 1;
            }
            if t.change == Change::Updated {
                *seen.entry("updated").or_default() += 1;
            }
        }
    }
    eprintln!("{seen:?}");
    for b in [
        "late",
        "mid_shutdown",
        "pending",
        "coalesced",
        "latch",
        "discarded",
        "client_disconnect",
        "stopped",
        "max_duration",
        "source_lost",
        "restart",
        "updated",
    ] {
        assert!(
            seen.get(b).copied().unwrap_or(0) > 0,
            "never reached {b}: {seen:?}"
        );
    }
}
