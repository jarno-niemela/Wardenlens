//! Adversarial tests for #815 (the verdict on events, ADR 0017 section 6), public API only.
//!
//! The reference here has no timers: it walks a 100 ms grid and asks at every instant what the ADR
//! says about each event (lease 5 s, deadlines 10 s and 30 s, 2 s at the close, 30 s kept). The same
//! inputs are then fed without any tick and must give exactly the same transitions.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversarial test code"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, EventId, EventKind, EventSource,
    EventSources, FilterReason, RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const GRID: u64 = 100;
const VERDICTS: [Verdict; 6] = [
    Verdict::None,
    Verdict::Pending,
    Verdict::Real,
    Verdict::Filtered(FilterReason::UsualMotion),
    Verdict::Filtered(FilterReason::Streak),
    Verdict::Filtered(FilterReason::LightChange),
];

fn cam(n: u8) -> CameraId {
    CameraId::new(&format!("c{n}")).unwrap()
}

fn arr(wall: i64, mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(wall).unwrap(),
        mono: MonoMs::from_millis(mono),
    }
}

/// Wall and monotonic clock in step.
fn at(mono: u64) -> Arrival {
    arr(T0 + i64::try_from(mono).unwrap(), mono)
}

fn engine(hold: u64, max: u64) -> Engine {
    let p = EnginePolicy::new(DurationMs::from_millis(hold), DurationMs::from_millis(max)).unwrap();
    Engine::new(p, EventId::new(1).unwrap())
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Sig(u8, EventKind, EventSource, SignalState),
    Lost(u8, EventSource),
    /// A frame that arrived this many grid steps before it is reported.
    Frame(u8, u64),
    /// A verdict for the event `back` before the newest one (all cameras and kinds).
    Judge(u8, Verdict),
    Shutdown,
}

fn input(op: Op, now: u64, opened: &[(EventId, CameraId)]) -> EngineInput {
    match op {
        Op::Sig(c, kind, src, state) => {
            EngineInput::Signal(RawSignal::new(cam(c), kind, src, state, at(now)))
        }
        Op::Lost(c, source) => EngineInput::Lost {
            camera: cam(c),
            source,
            at: at(now),
        },
        Op::Frame(c, late) => EngineInput::Analysis {
            camera: cam(c),
            at: at(now.saturating_sub(late * GRID)),
        },
        Op::Judge(back, verdict) => {
            let hit = opened.iter().rev().nth(usize::from(back)).cloned();
            let (id, camera) = hit.unwrap_or((EventId::new(999_999).unwrap(), cam(0)));
            EngineInput::Judged {
                id,
                camera,
                verdict,
                complete: false,
                at: at(now),
            }
        }
        Op::Shutdown => EngineInput::Shutdown(at(now)),
    }
}

/// What the ADR says about one event, evaluated at each instant.
struct Model {
    cam: CameraId,
    motion: bool,
    v: Verdict,
    opened: u64,
    look: bool,
    closed: Option<u64>,
    /// Rule 2: the newest frame at the close was at most 2 s old.
    fresh: bool,
    /// Rule 1: the sources of an event that ended at `max_open`.
    at_max: Option<EventSources>,
}

#[derive(Default)]
struct World {
    evs: BTreeMap<EventId, Model>,
    frames: BTreeMap<CameraId, u64>,
    late_changes: usize,
    filtered_at_close: usize,
    unfiltered_at_close: usize,
    most_kept: usize,
}

impl World {
    fn leased(&self, c: &CameraId, now: u64) -> bool {
        self.frames.get(c).is_some_and(|f| now < f + 5_000)
    }

    /// The verdict changes that time alone makes at `now`.
    fn timers(&mut self, now: u64) -> Vec<(EventId, Verdict)> {
        let mut want = Vec::new();
        let frames = self.frames.clone();
        for (id, m) in &mut self.evs {
            if m.closed.is_some_and(|c| now >= c + 30_000) && m.v != Verdict::Pending {
                continue;
            }
            let leased = frames.get(&m.cam).is_some_and(|f| now < f + 5_000);
            let limit = m.opened + if m.look { 30_000 } else { 10_000 };
            let gone = match m.v {
                Verdict::Pending => !leased || now >= limit,
                Verdict::Filtered(_) => !leased,
                Verdict::None | Verdict::Real => false,
            };
            if gone {
                m.v = Verdict::None;
                want.push((*id, Verdict::None));
            }
        }
        want
    }

    /// Applies the opens and closes of the engine and checks the verdict each carries; the rest are
    /// the changes of a verdict.
    fn follow(&mut self, now: u64, out: &[Transition]) -> Vec<(EventId, Verdict)> {
        let mut changes = Vec::new();
        for t in out {
            let (id, v) = (t.event.id(), t.event.verdict());
            let motion = t.event.kind() == EventKind::Motion;
            match t.change {
                Change::Opened => {
                    let want = if motion && self.leased(t.event.camera(), now) {
                        Verdict::Pending
                    } else {
                        Verdict::None
                    };
                    assert_eq!(v, want, "{id:?} opened at {now}");
                    let m = Model {
                        cam: t.event.camera().clone(),
                        motion,
                        v,
                        opened: now,
                        look: false,
                        closed: None,
                        fresh: false,
                        at_max: None,
                    };
                    assert!(self.evs.insert(id, m).is_none());
                }
                Change::Closed => {
                    let m = self.evs.get_mut(&id).unwrap();
                    let fresh = self.frames.get(&m.cam).is_some_and(|f| now <= f + 2_000);
                    m.fresh = fresh;
                    if t.event.end_reason() == Some(EndReason::MaxDuration) {
                        m.at_max = Some(t.event.sources());
                    }
                    let was_filtered = matches!(m.v, Verdict::Filtered(_));
                    if was_filtered && !fresh {
                        m.v = Verdict::None;
                        self.unfiltered_at_close += 1;
                    } else if was_filtered {
                        self.filtered_at_close += 1;
                    }
                    assert_eq!(v, m.v, "{id:?} closed at {now}");
                    assert!(m.closed.replace(now).is_none(), "closed twice");
                    let kept = self.evs.values().filter(|m| {
                        m.motion
                            && m.cam == *t.event.camera()
                            && m.closed.is_some_and(|c| now < c + 30_000)
                    });
                    self.most_kept = self.most_kept.max(kept.count());
                }
                Change::Updated => {
                    if !t.event.is_open() {
                        self.late_changes += 1;
                        assert!(self.evs[&id].closed.is_some());
                    }
                    changes.push((id, v));
                }
                _ => panic!("an unknown change"),
            }
        }
        changes
    }
}

/// Rule 1: only an event that is shown may have latched a source.
fn no_hidden_latch(e: &Engine, w: &World, now: u64) {
    for (camera, _, source) in e.latched().filter(|l| l.1 == EventKind::Motion) {
        let cause =
            w.evs.values().rev().find(|m| {
                m.motion && m.cam == *camera && m.at_max.is_some_and(|s| s.contains(source))
            });
        // none after a stop, which forgets the events but not the latches
        assert!(
            cause.is_none_or(|m| !matches!(m.v, Verdict::Filtered(_))),
            "{source:?} is silenced by a hidden event at {now}"
        );
    }
}

fn allowed(from: Verdict, to: Verdict) -> bool {
    use Verdict::{Filtered, None, Pending, Real};
    match from {
        Pending => to != Pending,
        None => to == Real,
        Filtered(_) => matches!(to, None | Real),
        Real => false,
    }
}

/// Runs `ops` on a tick at every grid step, checking the engine against the model.
fn dense(hold: u64, ops: &[(u64, Op)], end: u64) -> (Vec<Transition>, Vec<EngineInput>, World) {
    let mut e = engine(hold, 60_000);
    let mut w = World::default();
    let mut all = Vec::new();
    let mut fed = Vec::new();
    let mut opened: Vec<(EventId, CameraId)> = Vec::new();
    let mut ops = ops.iter().peekable();
    for now in (0..=end).step_by(usize::try_from(GRID).unwrap()) {
        let mut out = Vec::new();
        e.step(EngineInput::Tick(at(now)), &mut out);
        let want = w.timers(now);
        let mut got = w.follow(now, &out);
        got.sort_by_key(|c| c.0);
        assert_eq!(got, want, "timers at {now}");
        let note = |opened: &mut Vec<_>, out: &[Transition]| {
            for t in out.iter().filter(|t| t.change == Change::Opened) {
                opened.push((t.event.id(), t.event.camera().clone()));
            }
        };
        note(&mut opened, &out);
        all.append(&mut out);
        while let Some((_, op)) = ops.next_if(|(t, _)| *t == now) {
            let i = input(*op, now, &opened);
            fed.push(i.clone());
            e.step(i.clone(), &mut out);
            let mut want = Vec::new();
            match &i {
                EngineInput::Analysis { camera, at } => {
                    let f = w.frames.entry(camera.clone()).or_default();
                    *f = (*f).max(at.mono.as_millis());
                }
                EngineInput::Judged { id, verdict, .. } => {
                    if let Some(m) = w.evs.get_mut(id)
                        && m.motion
                        && m.closed.is_none_or(|c| now < c + 30_000)
                    {
                        m.look |= m.v == Verdict::Pending && *verdict == Verdict::Pending;
                        let hides = matches!(verdict, Verdict::Filtered(_));
                        if allowed(m.v, *verdict) && !(hides && m.closed.is_some() && !m.fresh) {
                            m.v = *verdict;
                            want.push((*id, *verdict));
                        }
                    }
                }
                EngineInput::Shutdown(_) => {
                    // like a lost lease, before the closes that end in `None` too
                    w.frames.clear();
                    want = w.timers(now);
                    want.retain(|(id, _)| w.evs[id].closed.is_some());
                }
                _ => {}
            }
            let got = w.follow(now, &out);
            if matches!(i, EngineInput::Signal(_)) {
                // a source joined: no verdict changes
                assert!(got.iter().all(|(id, v)| w.evs[id].v == *v));
            } else {
                let mut got = got;
                if let EngineInput::Judged { id, .. } = &i {
                    // rule 1: a released source may join the open event, whose verdict stays
                    got.retain(|(other, v)| other == id || w.evs[other].v != *v);
                }
                got.sort_by_key(|c| c.0);
                assert_eq!(got, want, "{i:?} at {now}");
            }
            if matches!(i, EngineInput::Shutdown(_)) {
                // nothing is held any more, so nothing may be left to change
                assert!(w.evs.values().all(|m| m.v != Verdict::Pending));
                w.evs.clear();
                opened.clear();
            }
            note(&mut opened, &out);
            all.append(&mut out);
            no_hidden_latch(&e, &w, now);
        }
        no_hidden_latch(&e, &w, now);
    }
    assert_eq!(e.counters().invalid_transitions, 0);
    assert_eq!(e.counters().kept_evicted, 0);
    (all, fed, w)
}

fn arb_op() -> impl Strategy<Value = Op> {
    let kind = prop_oneof![5 => Just(EventKind::Motion), 1 => Just(EventKind::Person)];
    let src = prop::sample::select(EventSource::ALL.to_vec());
    let state = prop_oneof![
        2 => Just(SignalState::Active),
        2 => Just(SignalState::Inactive),
        2 => Just(SignalState::Pulse)
    ];
    let judge = (
        prop_oneof![3 => Just(0u8), 1 => 0u8..8],
        prop::sample::select(VERDICTS.to_vec()),
    );
    prop_oneof![
        8 => (0u8..2, kind, src.clone(), state).prop_map(|(c, k, s, st)| Op::Sig(c, k, s, st)),
        1 => (0u8..2, src).prop_map(|(c, s)| Op::Lost(c, s)),
        8 => judge.prop_map(|(b, v)| Op::Judge(b, v)),
    ]
}

fn arb_ops(late: u64) -> impl Strategy<Value = (Vec<(u64, Op)>, u64)> {
    let gap = prop_oneof![4 => 0u64..8, 2 => 8u64..60, 1 => 60u64..250];
    (
        prop::collection::vec((gap, arb_op()), 5..90),
        prop::collection::vec((any::<u32>(), 20u64..80), 0..12),
        prop::option::weighted(0.2, any::<prop::sample::Index>()),
        0..=late,
        // dense runs use up the open limit
        prop::bool::ANY,
    )
        .prop_map(|(raw, outages, stop, late, dense)| {
            let mut t = 0;
            let mut ops: Vec<(u64, Op)> = Vec::new();
            for (gap, op) in raw {
                t += if dense { gap % 5 } else { gap } * GRID;
                ops.push((t, op));
            }
            if let Some(i) = stop {
                let when = ops[i.index(ops.len())].0;
                ops.push((when, Op::Shutdown));
            }
            for s in (0..t + 20_000).step_by(1_000) {
                let out = outages.iter().any(|(from, len)| {
                    let from = u64::from(*from) % (t + 1);
                    (from..from + len * GRID).contains(&s)
                });
                if !out {
                    for c in 0..2 {
                        ops.push((s + late * GRID, Op::Frame(c, late)));
                    }
                }
            }
            ops.sort_by_key(|o| o.0);
            (ops, t + 120_000)
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    /// The engine agrees at every instant with a reference that has no timers, and without a single
    /// tick it gives the very same transitions, `seq` and times included.
    #[test]
    fn verdicts_equal_a_reference_without_timers_and_need_no_tick(
        hold in prop::sample::select(vec![0u64, 1_000, 5_000, 20_000]),
        (ops, end) in arb_ops(0),
    ) {
        let (want, fed, _) = dense(hold, &ops, end);
        let mut e = engine(hold, 60_000);
        let mut got = Vec::new();
        for i in fed {
            e.step(i, &mut got);
        }
        e.step(EngineInput::Tick(at(end)), &mut got);
        prop_assert_eq!(got, want);
    }

    /// The same reference with frames that are reported up to 3 s after they arrived.
    #[test]
    fn verdicts_equal_the_reference_with_late_frames(
        hold in prop::sample::select(vec![0u64, 5_000]),
        (ops, end) in arb_ops(30),
    ) {
        dense(hold, &ops, end);
    }

    /// Clocks that jump anywhere, in both directions: every step ends, within its bound, and once
    /// the analysis is silent nothing is pending and nothing open is hidden.
    #[test]
    fn hostile_clocks_end_in_shown_events(
        raw in prop::collection::vec((arb_op(), any::<bool>(), 0u8..8, any::<u64>(), any::<u64>()), 1..120),
        late_start in any::<bool>(),
    ) {
        let mut e = engine(1_000, 60_000);
        let mut all: Vec<Transition> = Vec::new();
        let mut mono: u64 = if late_start { u64::MAX - 500_000 } else { 0 };
        let mut last: BTreeMap<EventId, (bool, Verdict)> = BTreeMap::new();
        for (op, frame, jump, r, wall) in raw {
            let t = match jump {
                0 if late_start => r,
                0 => mono.saturating_add(r % 10_000_000),
                1 => mono.saturating_sub(r % 40_000),
                _ => mono.saturating_add(r % 4_000),
            };
            if jump != 1 && !(jump == 0 && late_start) {
                mono = t;
            }
            let wall = i64::try_from(946_684_800_000 + wall % 3_155_760_000_000).unwrap();
            let now = arr(wall, t);
            let opened: Vec<_> = all
                .iter()
                .filter(|t| t.change == Change::Opened)
                .map(|t| (t.event.id(), t.event.camera().clone()))
                .collect();
            let i = match op {
                Op::Sig(c, k, s, st) => EngineInput::Signal(RawSignal::new(cam(c), k, s, st, now)),
                Op::Lost(c, source) => EngineInput::Lost { camera: cam(c), source, at: now },
                Op::Judge(back, verdict) => {
                    let hit = opened.iter().rev().nth(usize::from(back)).cloned();
                    let (id, camera) = hit.unwrap_or((EventId::new(77).unwrap(), cam(0)));
                    EngineInput::Judged { id, camera, verdict, complete: false, at: now }
                }
                Op::Frame(..) | Op::Shutdown => EngineInput::Tick(now),
            };
            if frame {
                for c in 0..2 {
                    e.step(EngineInput::Analysis { camera: cam(c), at: now }, &mut all);
                }
            }
            let from = all.len();
            e.step(i, &mut all);
            prop_assert!(all.len() - from <= 8 * e.key_count() + 8 + 2 * 22);
            prop_assert!(e.scheduled() <= e.key_count());
        }
        e.step(EngineInput::Tick(arr(T0, u64::MAX)), &mut all);
        for (i, t) in all.iter().enumerate() {
            prop_assert_eq!(t.seq, u64::try_from(i).unwrap() + 1);
            let v = t.event.verdict();
            if let Some((_, old)) = last.insert(t.event.id(), (t.event.is_open(), v)) {
                prop_assert!(old == v || allowed(old, v), "{:?} to {:?}", old, v);
            }
        }
        for (id, (open, v)) in &last {
            prop_assert!(!open, "{:?} never closed", id);
            prop_assert_ne!(*v, Verdict::Pending, "{:?} hangs", id);
        }
        prop_assert_eq!(e.counters().invalid_transitions, 0);
        prop_assert_eq!(e.counters().kept_evicted, 0);
    }
}

/// The reference above is only worth something if the runs reach the branches (TEST-8).
#[test]
fn the_reference_runs_reach_the_late_and_the_closing_rules() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut n = [0; 3];
    let mut kept = 0;
    // 60 were enough for the three sources of a camera; `analysis` thins them out.
    for i in 0..200 {
        let (ops, end) = arb_ops(0).new_tree(&mut runner).unwrap().current();
        let w = dense(if i % 2 == 0 { 0 } else { 1_000 }, &ops, end).2;
        n[0] += w.late_changes;
        n[1] += w.filtered_at_close;
        n[2] += w.unfiltered_at_close;
        kept = kept.max(w.most_kept);
    }
    assert!(n.iter().all(|n| *n > 5) && kept > 5, "{n:?} {kept}");
}

/// The densest activity the open limit lets through, over 6 h and with every phase of the pulses
/// against the token clock: 14 kept events are always enough (`kept_evicted` "must stay 0").
#[test]
fn the_kept_events_never_overflow_under_the_densest_activity() {
    let mut most = 0;
    for (hold, on, off, rest) in [
        (0u64, 1u64, 1u64, 100_000u64),
        (0, 1, 1, 99_999),
        (0, 9_999, 1, 90_000),
        (0, 1, 3_333, 0),
        (1, 1, 1, 110_001),
        (5_000, 1, 5_001, 100_000),
        (999, 1_000, 1_001, 70_001),
        (60_000, 1, 60_001, 0),
    ] {
        let mut e = engine(hold, 60_000);
        let mut t = 0;
        let mut out = Vec::new();
        let mut closes: Vec<u64> = Vec::new();
        while t < 6 * 3_600_000 {
            // one event is open before the burst
            let sig = |state, t| {
                EngineInput::Signal(RawSignal::new(
                    cam(0),
                    EventKind::Motion,
                    EventSource::ALL[0],
                    state,
                    at(t),
                ))
            };
            e.step(sig(SignalState::Active, t), &mut out);
            t += rest.min(59_000);
            for _ in 0..40 {
                e.step(sig(SignalState::Inactive, t), &mut out);
                t += off;
                e.step(sig(SignalState::Active, t), &mut out);
                t += on;
            }
            e.step(sig(SignalState::Inactive, t), &mut out);
            t += rest;
            for c in out.drain(..).filter(|c| c.change == Change::Closed) {
                closes.push(u64::try_from(c.event.ended_at().unwrap().as_i64() - T0).unwrap());
            }
        }
        for (i, c) in closes.iter().enumerate() {
            most = most.max(
                closes[..=i]
                    .iter()
                    .rev()
                    .take_while(|x| c - **x < 30_000)
                    .count(),
            );
        }
        assert_eq!(
            e.counters().kept_evicted,
            0,
            "hold {hold}, {on} on, {off} off, {rest} rest"
        );
    }
    assert!(most >= 11, "the pattern is dense enough: {most}");
}

/// A real verdict survives everything that can follow it, in every order of two.
#[test]
fn nothing_takes_a_real_verdict_back() {
    let follow: [fn(u64) -> EngineInput; 5] = [
        |t| EngineInput::Tick(at(t + 60_000)),
        |t| EngineInput::Shutdown(at(t)),
        |t| EngineInput::Lost {
            camera: cam(0),
            source: EventSource::ALL[0],
            at: at(t),
        },
        |t| EngineInput::Judged {
            id: EventId::new(1).unwrap(),
            camera: cam(0),
            verdict: Verdict::Filtered(FilterReason::Streak),
            complete: false,
            at: at(t),
        },
        |t| EngineInput::Analysis {
            camera: cam(0),
            at: at(t),
        },
    ];
    for a in follow {
        for b in follow {
            let mut e = engine(0, 60_000);
            let mut out = Vec::new();
            e.step(follow[4](0), &mut out);
            let on = SignalState::Active;
            let sig = RawSignal::new(cam(0), EventKind::Motion, EventSource::ALL[0], on, at(0));
            e.step(EngineInput::Signal(sig), &mut out);
            e.step(
                EngineInput::Judged {
                    id: EventId::new(1).unwrap(),
                    camera: cam(0),
                    verdict: Verdict::Real,
                    complete: false,
                    at: at(1),
                },
                &mut out,
            );
            let from = out.len();
            e.step(a(2), &mut out);
            e.step(b(100_000), &mut out);
            e.step(EngineInput::Tick(at(300_000)), &mut out);
            assert!(out.len() > from);
            assert!(
                out[from..]
                    .iter()
                    .all(|t| t.event.verdict() == Verdict::Real)
            );
        }
    }
}
