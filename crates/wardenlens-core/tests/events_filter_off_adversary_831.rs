//! Adversarial tests for `EngineInput::FilterOff` (#831), public API only. The oracle is the engine
//! itself with the filter on: whatever happens, the switch may change only whether an event is hidden,
//! never which events there are, when they begin and end, or which sources are silenced (ADR 0017
//! section 12, "with the same conditions").
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversarial test code"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, Engine, EngineInput, EnginePolicy, EventId, EventKind, EventSource,
    FilterReason, RawSignal, SignalState, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
/// The age up to which a frame is fresh (ADR 0017 section 6).
const FRESH_MS: u64 = 2_000;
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

/// What the judge says; `Switch` is what would filter the event.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Word {
    Switch,
    Doubt,
    Real,
    SecondLook,
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Sig(usize, SignalState),
    Lost(usize),
    /// On the event so many before the newest.
    Judge(u64, Word),
    /// No frame for so many ms.
    Outage(u64),
    Stop,
}

/// One engine and what it said so far: per event start, sources, end and its latest verdict.
struct Side {
    engine: Engine,
    is_on: bool,
    shape: Vec<String>,
    verdicts: BTreeMap<u64, Verdict>,
    /// The events that closed, and those of them that closed without a fresh frame.
    closed: BTreeSet<u64>,
    stale: BTreeSet<u64>,
}

impl Side {
    fn new(is_on: bool, hold: u64) -> Self {
        let ms = DurationMs::from_millis;
        let policy = EnginePolicy::new(ms(hold), ms(60_000)).unwrap();
        Self {
            engine: Engine::new(policy, EventId::new(1).unwrap()),
            is_on,
            shape: Vec::new(),
            verdicts: BTreeMap::new(),
            closed: BTreeSet::new(),
            stale: BTreeSet::new(),
        }
    }

    /// Call it before a frame arrives, before a word and at the end of each step of time: `is_stale` is about the newest
    /// frame at the closes since the last call.
    fn note_stale_closes(&mut self, is_stale: bool) {
        for id in std::mem::take(&mut self.closed) {
            if is_stale {
                self.stale.insert(id);
            }
        }
    }

    fn step(&mut self, input: EngineInput) {
        let mut out = Vec::new();
        self.engine.step(input, &mut out);
        for t in out {
            let e = &t.event;
            self.verdicts.insert(e.id().get(), e.verdict());
            if t.change == Change::Closed {
                self.closed.insert(e.id().get());
            }
            if t.change != Change::Updated {
                let end = (e.ended_at(), e.end_reason());
                let what = (e.id(), t.change, e.started_at(), e.sources(), end);
                self.shape.push(format!("{what:?}"));
            }
        }
    }

    fn judge(&mut self, id: u64, word: Word, now: u64) {
        let (id, camera, at) = (EventId::new(id).unwrap(), cam(), at(now));
        let verdict = match word {
            Word::Switch if !self.is_on => {
                return self.step(EngineInput::FilterOff { id, camera, at });
            }
            Word::Switch => USUAL,
            Word::Doubt => Verdict::None,
            Word::Real => Verdict::Real,
            Word::SecondLook => Verdict::Pending,
        };
        self.step(EngineInput::Judged {
            id,
            camera,
            verdict,
            complete: false,
            at,
        });
    }

    fn latched(&self) -> Vec<String> {
        self.engine.latched().map(|l| format!("{l:?}")).collect()
    }
}

/// How many events were hidden with the filter on, and how many came after an unsilenced maximum.
fn compare(hold: u64, ops: &[(u64, Op)]) -> (usize, usize) {
    let (mut on, mut off) = (Side::new(true, hold), Side::new(false, hold));
    let end = ops.last().unwrap().0 + 130_000;
    let mut ops = ops.iter().peekable();
    let (mut dark_until, mut last) = (0, BTreeMap::new());
    // The events that closed without a fresh frame before the word came.
    let (mut newest_frame, mut too_late) = (0, BTreeSet::new());
    let mut hidden = 0;
    for now in (0..end).step_by(100) {
        on.step(EngineInput::Tick(at(now)));
        off.step(EngineInput::Tick(at(now)));
        on.note_stale_closes(now - newest_frame > FRESH_MS); // before the frame of this moment
        if now % 1_000 == 0 && now >= dark_until {
            newest_frame = now;
            let (camera, at) = (cam(), at(now));
            let frame = EngineInput::Analysis { camera, at };
            on.step(frame.clone());
            off.step(frame);
        }
        while let Some((_, op)) = ops.next_if(|o| o.0 == now) {
            let (camera, at) = (cam(), at(now));
            let input = match *op {
                Op::Sig(i, state) => EngineInput::Signal(RawSignal::new(
                    camera,
                    EventKind::Motion,
                    EventSource::ALL[i],
                    state,
                    at,
                )),
                Op::Lost(i) => EngineInput::Lost {
                    camera,
                    source: EventSource::ALL[i],
                    at,
                },
                Op::Stop => EngineInput::Shutdown(at),
                Op::Outage(ms) => {
                    dark_until = now + ms;
                    continue;
                }
                Op::Judge(back, word) => {
                    let newest = on.verdicts.keys().next_back().copied().unwrap_or(1);
                    let id = newest.saturating_sub(back).max(1);
                    // The judge says it once, and asks for a second look only before any verdict.
                    let before = last.get(&id).copied();
                    let is_said = before == Some(Word::Switch) && word == Word::Switch;
                    let is_too_late = before.is_some() && word == Word::SecondLook;
                    if !is_said && !is_too_late {
                        last.insert(id, word);
                        on.note_stale_closes(now - newest_frame > FRESH_MS);
                        if word == Word::Switch && on.stale.contains(&id) {
                            too_late.insert(id);
                        }
                        on.judge(id, word, now);
                        off.judge(id, word, now);
                    }
                    continue;
                }
            };
            on.step(input.clone());
            off.step(input);
        }
        on.note_stale_closes(now - newest_frame > FRESH_MS);
        assert_eq!(on.shape, off.shape, "at {now}");
        assert_eq!(on.latched(), off.latched(), "at {now}");
        for (id, verdict) in &on.verdicts {
            let is_hidden = verdict.filter_reason().is_some();
            hidden += usize::from(is_hidden);
            // Closed without a fresh frame, a pending event can no longer be hidden, so the engine waits for
            // its deadline; the switch shows it at once. Both end as shown.
            let is_too_late = *verdict == Verdict::Pending && too_late.contains(id);
            let expected = if is_hidden || is_too_late {
                Verdict::None
            } else {
                *verdict
            };
            assert_eq!(off.verdicts[id], expected, "event {id} at {now}");
        }
    }
    let count = |s: &Side| s.shape.iter().filter(|s| s.contains("MaxDuration")).count();
    (hidden, count(&off))
}

fn arb_ops() -> impl Strategy<Value = Vec<(u64, Op)>> {
    let state = prop_oneof![
        7 => Just(SignalState::Active),
        1 => Just(SignalState::Inactive),
        1 => Just(SignalState::Pulse)
    ];
    let word = prop_oneof![
        8 => Just(Word::Switch),
        1 => Just(Word::Doubt),
        1 => Just(Word::Real),
        2 => Just(Word::SecondLook)
    ];
    let op = prop_oneof![
        6 => (0usize..3, state).prop_map(|(s, st)| Op::Sig(s, st)),
        1 => (0usize..3).prop_map(Op::Lost),
        12 => (prop_oneof![4 => Just(0u64), 1 => 1u64..4], word).prop_map(|(b, w)| Op::Judge(b, w)),
        2 => (0u64..9_000).prop_map(Op::Outage),
    ];
    let stop = prop::option::weighted(0.2, Just(Op::Stop));
    (
        prop::collection::vec((0u64..150, op), 10..80),
        any::<bool>(),
        stop,
    )
        .prop_map(|(raw, is_queued, stop)| {
            let mut ops = Vec::new();
            let mut t = 0;
            if is_queued {
                // The tokens are used up, so an event opens 40 s late and can pend at its maximum.
                for _ in 0..14 {
                    ops.push((t, Op::Sig(0, SignalState::Pulse)));
                    t += 100;
                }
                ops.push((t, Op::Sig(0, SignalState::Active)));
                ops.push((42_000, Op::Judge(0, Word::SecondLook)));
                t = 58_000;
            }
            for (gap, op) in raw {
                t += gap * 100;
                ops.push((t, op));
            }
            ops.extend(stop.map(|stop| (t, stop)));
            ops
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 48, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn the_switch_changes_only_what_is_hidden(hold in prop_oneof![Just(0u64), Just(5_000)], ops in arb_ops()) {
        compare(hold, &ops);
    }
}

/// Found by the property: the event closes 2.1 s after the last frame and the word comes after that. With
/// the filter on it stays pending until the lease ends, with it off it is shown at once.
#[test]
fn a_word_after_a_close_without_a_fresh_frame_hides_nothing() {
    for (close, hides) in [(92_000, 1), (92_100, 0)] {
        let ops = [
            (90_100, Op::Outage(9_000)),
            (close, Op::Sig(0, SignalState::Pulse)),
            (close, Op::Judge(0, Word::Switch)),
        ];
        let (hidden, _) = compare(0, &ops);
        assert_eq!(usize::from(hidden > 0), hides, "{close}");
    }
}

/// The runs above are worth something only if they get there.
#[test]
fn an_endless_wind_is_the_same_with_a_word_at_any_moment() {
    let active = (0, Op::Sig(0, SignalState::Active));
    let (mut hidden, mut most) = (0, 0);
    for said in [0, 100, 9_900, 10_000, 55_000, 59_900, 60_000, 60_100] {
        for (dark, long) in [(0, 0), (54_000, 5_900), (56_000, 6_000), (57_100, 9_000)] {
            let mut ops = vec![
                active,
                (dark, Op::Outage(long)),
                (said, Op::Judge(0, Word::Switch)),
                (125_000, Op::Judge(0, Word::Switch)),
            ];
            ops.sort_by_key(|o| o.0);
            let (h, m) = compare(0, &ops);
            hidden += h;
            most = most.max(m);
        }
    }
    assert!(hidden > 0);
    assert!(most > 1, "an event followed one that ended at its maximum");
}
