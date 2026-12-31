//! Adversarial tests for #815 round 2, public API and public policy only: motion that never stops.
//! An observer that sees the inputs, the output, the open set and the latches checks that whoever
//! moves is never silenced by a hidden event (ADR 0017 section 6, "At `max_open`").
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversarial test code"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, Event, EventId, EventKind,
    EventSource, FilterReason, RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const MAX_OPEN: u64 = 60_000;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

fn cam() -> CameraId {
    CameraId::new("c").unwrap()
}

fn at(mono: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(T0 + i64::try_from(mono).unwrap()).unwrap(),
        mono: MonoMs::from_millis(mono),
    }
}

fn engine(hold: u64) -> Engine {
    let ms = DurationMs::from_millis;
    let p = EnginePolicy::new(ms(hold), ms(MAX_OPEN)).unwrap();
    Engine::new(p, EventId::new(1).unwrap())
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Sig(usize, SignalState),
    Lost(usize),
    /// A verdict on the event `.0` before the newest.
    Judge(u64, Verdict),
}

/// What an observer knows; motion of one camera.
struct Watch {
    e: Engine,
    hold: u64,
    evs: BTreeMap<EventId, Event>,
    /// Who closed as `max_duration` last, per source.
    at_max: [Option<EventId>; 3],
    /// Sources whose last report was active.
    moving: BTreeSet<usize>,
    /// Since when a moving source is in no open event and not latched.
    waiting: Option<u64>,
    /// Since when nothing moves.
    still: Option<u64>,
    last_end: Option<UnixMs>,
    carried: usize,
    released: usize,
    waited: usize,
}

impl Watch {
    fn new(hold: u64) -> Self {
        Self {
            e: engine(hold),
            hold,
            evs: BTreeMap::new(),
            at_max: [None; 3],
            moving: BTreeSet::new(),
            waiting: None,
            still: Some(0),
            last_end: None,
            carried: 0,
            released: 0,
            waited: 0,
        }
    }

    fn hidden(&self, id: EventId) -> bool {
        matches!(self.evs[&id].verdict(), Verdict::Filtered(_))
    }

    fn feed(&mut self, op: Op, now: u64) {
        let on = |s: &mut BTreeSet<usize>, i, moves| if moves { s.insert(i) } else { s.remove(&i) };
        let input = match op {
            Op::Sig(i, state) => {
                let sig = RawSignal::new(
                    cam(),
                    EventKind::Motion,
                    EventSource::ALL[i],
                    state,
                    at(now),
                );
                EngineInput::Signal(sig)
            }
            Op::Lost(i) => EngineInput::Lost {
                camera: cam(),
                source: EventSource::ALL[i],
                at: at(now),
            },
            Op::Judge(back, verdict) => {
                let newest = self.evs.keys().next_back().map_or(1, |id| id.get());
                EngineInput::Judged {
                    id: EventId::new(newest.saturating_sub(back).max(1)).unwrap(),
                    camera: cam(),
                    verdict,
                    complete: false,
                    at: at(now),
                }
            }
        };
        // the timers up to `now` see the reports from before
        self.step(EngineInput::Tick(at(now)), now);
        match op {
            Op::Sig(i, state) => {
                on(&mut self.moving, i, state == SignalState::Active);
                if state != SignalState::Inactive {
                    self.still = None; // the hold starts again
                }
            }
            Op::Lost(i) => _ = on(&mut self.moving, i, false),
            Op::Judge(..) => {}
        }
        self.step(input, now);
    }

    fn step(&mut self, input: EngineInput, now: u64) {
        let latched_before = self.latched();
        let mut out: Vec<Transition> = Vec::new();
        self.e.step(input, &mut out);
        for (i, t) in out.iter().enumerate() {
            let e = &t.event;
            if t.change == Change::Opened {
                assert!(
                    self.last_end.is_none_or(|end| e.started_at() >= end),
                    "two events at one time, at {now}"
                );
                assert!(self.evs.values().all(|e| !e.is_open()), "two open events");
            }
            self.evs.insert(e.id(), e.clone());
            if t.change != Change::Closed {
                continue;
            }
            self.last_end = e.ended_at();
            if e.end_reason() != Some(EndReason::MaxDuration) {
                continue;
            }
            for (s, src) in EventSource::ALL.iter().enumerate() {
                if e.sources().contains(*src) {
                    self.at_max[s] = Some(e.id());
                }
            }
            if !self.hidden(e.id()) {
                continue;
            }
            // the very next thing is the event that follows, with everyone who moves and is not
            // latched by an earlier, shown event
            if let Some(next) = out.get(i + 1).filter(|n| n.change == Change::Opened) {
                self.carried += 1;
                assert_eq!(Some(next.event.started_at()), e.ended_at());
                for (s, src) in EventSource::ALL.iter().enumerate() {
                    let want = self.moving.contains(&s) && !latched_before.contains(&s);
                    assert_eq!(
                        next.event.sources().contains(*src),
                        want,
                        "{src:?} at {now}"
                    );
                }
            }
        }
        if self.latched().len() < latched_before.len()
            && out
                .iter()
                .any(|t| t.change == Change::Updated && !t.event.is_open())
        {
            self.released += 1;
        }
        self.check(now);
    }

    fn latched(&self) -> BTreeSet<usize> {
        let of = |s| EventSource::ALL.iter().position(|x| *x == s).unwrap();
        self.e.latched().map(|l| of(l.2)).collect()
    }

    fn check(&mut self, now: u64) {
        let latched = self.latched();
        for s in &latched {
            assert!(self.moving.contains(s), "{s} latched, but it does not move");
            let cause = self.at_max[*s].unwrap();
            assert!(
                !self.hidden(cause),
                "{s} silenced by hidden {cause:?} at {now}"
            );
        }
        let open = self.evs.values().find(|e| e.is_open());
        let mut uncovered = self.moving.iter().filter(|s| {
            !latched.contains(s)
                && open.is_none_or(|e| !e.sources().contains(EventSource::ALL[**s]))
        });
        if uncovered.next().is_none() {
            self.waiting = None;
        } else {
            // a waiting open gets its token within 40 s: four places in the queue
            let since = *self.waiting.get_or_insert(now);
            self.waited += 1;
            assert!(now - since <= 40_000, "lost since {since}, now {now}");
        }
        if self.moving.iter().any(|s| !latched.contains(s)) {
            self.still = None;
        } else {
            let since = *self.still.get_or_insert(now);
            let over = now >= since + self.hold;
            assert!(!over || open.is_none(), "an event nobody ends, at {now}");
        }
    }
}

fn arb_ops() -> impl Strategy<Value = Vec<(u64, Op)>> {
    let state = prop_oneof![
        6 => Just(SignalState::Active),
        1 => Just(SignalState::Inactive),
        1 => Just(SignalState::Pulse)
    ];
    let verdict = prop_oneof![
        6 => Just(USUAL),
        2 => Just(Verdict::Pending),
        1 => Just(Verdict::None),
        1 => Just(Verdict::Real)
    ];
    let back = prop_oneof![4 => Just(0u64), 1 => 1u64..4];
    let op = prop_oneof![
        3 => (0usize..3, state).prop_map(|(s, st)| Op::Sig(s, st)),
        1 => (0usize..3).prop_map(Op::Lost),
        8 => (back, verdict).prop_map(|(b, v)| Op::Judge(b, v)),
    ];
    (
        prop::collection::vec((0u64..120, op), 10..80),
        prop::option::of((0usize..3, 1u64..200, 0u64..290)),
    )
        .prop_map(|(raw, queue)| {
            let mut t = 0;
            let mut ops = Vec::new();
            if let Some((s, gap, late)) = queue {
                // the open limit is used up, then the last of the queue goes on for ever: it opens
                // 40 s late and can still pend at its maximum
                for _ in 0..14 {
                    ops.push((t, Op::Sig(s, SignalState::Pulse)));
                    t += gap.div_ceil(100) * 100;
                }
                ops.push((t, Op::Sig(s, SignalState::Active)));
                ops.push((42_000, Op::Judge(0, Verdict::Pending)));
                ops.push((60_100 + late * 10 / 100 * 100 * 3, Op::Judge(0, USUAL)));
                t = 62_000;
            }
            for (gap, op) in raw {
                t += gap * 100;
                ops.push((t, op));
            }
            ops.sort_by_key(|o| o.0);
            ops
        })
}

/// A tick every 100 ms, a frame every second, and `ops`.
fn run(hold: u64, ops: &[(u64, Op)]) -> Watch {
    let mut w = Watch::new(hold);
    let end = ops.last().unwrap().0 + 130_000;
    let mut ops = ops.iter().peekable();
    for now in (0..end).step_by(100) {
        w.step(EngineInput::Tick(at(now)), now);
        if now % 1_000 == 0 {
            let frame = EngineInput::Analysis {
                camera: cam(),
                at: at(now),
            };
            w.step(frame, now);
        }
        while let Some((_, op)) = ops.next_if(|o| o.0 == now) {
            w.feed(*op, now);
        }
    }
    assert_eq!(w.e.counters().invalid_transitions, 0);
    assert_eq!(w.e.counters().kept_evicted, 0);
    w
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    /// With a healthy analysis every moving source is, at every instant, in an open event, waiting
    /// for at most 40 s, or latched by a shown event; events never overlap and never outlive the motion.
    #[test]
    fn whoever_moves_is_never_silenced_by_a_hidden_event(
        hold in prop::sample::select(vec![0u64, 1_000, 5_000]),
        ops in arb_ops(),
    ) {
        run(hold, &ops);
    }
}

/// The runs above carry sources on, release a latch late and wait for tokens (TEST-8).
#[test]
fn the_endless_runs_reach_every_way_on() {
    use proptest::strategy::ValueTree;
    let mut runner = proptest::test_runner::TestRunner::deterministic();
    let mut n = [0; 3];
    for _ in 0..80 {
        let w = run(0, &arb_ops().new_tree(&mut runner).unwrap().current());
        n[0] += w.carried;
        n[1] += w.released;
        n[2] += usize::from(w.waited > 0);
    }
    assert!(n.iter().all(|n| *n > 5), "{n:?}");
}

/// Two days of wind that never stops: one hidden event per `max_open`, without a gap, and a person
/// at the end is still seen. The chain never eats the open limit up.
#[test]
fn two_days_of_wind_leave_no_gap_and_still_show_a_person() {
    let mut e = engine(5_000);
    let mut out = Vec::new();
    let mut judged = 0;
    let mut n = 0u64;
    let mut last_end = None;
    let mut newest = 0;
    let sig = |t| {
        let s = EventSource::ALL[0];
        EngineInput::Signal(RawSignal::new(
            cam(),
            EventKind::Motion,
            s,
            SignalState::Active,
            at(t),
        ))
    };
    let frame = |t| EngineInput::Analysis {
        camera: cam(),
        at: at(t),
    };
    e.step(frame(0), &mut out);
    e.step(sig(0), &mut out);
    let end = 2 * 86_400;
    for s in 0..end {
        let t = s * 1_000;
        e.step(frame(t), &mut out);
        for t in out.drain(..) {
            if t.change == Change::Opened {
                n += 1;
                newest = t.event.id().get();
                assert!(last_end.is_none() || last_end == Some(t.event.started_at()));
            } else if t.change == Change::Closed {
                last_end = t.event.ended_at();
            }
        }
        if newest != judged {
            let id = EventId::new(newest).unwrap();
            let input = EngineInput::Judged {
                id,
                camera: cam(),
                verdict: USUAL,
                complete: false,
                at: at(t),
            };
            e.step(input, &mut out);
            judged = newest;
        }
    }
    assert_eq!(e.counters().latches_set, 0);
    assert_eq!(e.counters().pending_opens, 0);
    assert_eq!(n, end * 1_000 / MAX_OPEN, "one per `max_open`");
    out.clear();
    let id = EventId::new(newest).unwrap();
    let real = EngineInput::Judged {
        id,
        camera: cam(),
        verdict: Verdict::Real,
        complete: false,
        at: at(end * 1_000 - 1),
    };
    e.step(real, &mut out);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].event.verdict(), Verdict::Real);
}
