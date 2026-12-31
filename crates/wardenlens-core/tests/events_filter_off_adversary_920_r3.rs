//! Attacks on the meeting of the filter switch (#831), complete words and a user's "real" (#841), public API only (#920, round 3).
//! As in `events_filter_off_adversary_831.rs` two engines hear the same, one with the filter on. The one difference that is allowed
//! is found in another way here: the engine with the filter on refused that very word for an event that still pends. A user's
//! word comes in between, and every event ends with a verdict.
#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversarial test code"
)]

use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, Engine, EngineInput, EnginePolicy, Event, EventEnd, EventId, EventKind,
    EventParts, EventSource, FilterReason, RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const CASES: u32 = 48;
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Word {
    /// Usual motion: it filters, or only the switch shows it.
    Usual,
    Doubt,
    Real,
    SecondLook,
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Sig(usize, SignalState),
    /// On the event so many before the newest.
    Judge(u64, Word),
    /// A user says "no false alarm" of the event so many before the newest.
    Click(u64),
    /// No frame for so many ms.
    Outage(u64),
}

/// An event as this side told it last, and when that began and ended.
struct Told {
    event: Event,
    opened: u64,
    /// When it closed, and the age of the newest frame then.
    closed: Option<(u64, u64)>,
}

struct Side {
    engine: Engine,
    is_on: bool,
    shape: Vec<String>,
    told: BTreeMap<u64, Told>,
    /// A user or the judge called it real while the engine held it, or it was stored so.
    real: BTreeSet<u64>,
    newest_frame: u64,
}

impl Side {
    fn new(is_on: bool, hold: u64) -> Self {
        let ms = DurationMs::from_millis;
        let policy = EnginePolicy::new(ms(hold), ms(60_000)).unwrap();
        Self {
            engine: Engine::new(policy, EventId::new(1).unwrap()),
            is_on,
            shape: Vec::new(),
            told: BTreeMap::new(),
            real: BTreeSet::new(),
            newest_frame: 0,
        }
    }

    fn hear(&mut self, out: Vec<Transition>, now: u64) {
        for t in out {
            let id = t.event.id().get();
            if t.change != Change::Updated {
                let e = &t.event;
                let end = (e.ended_at(), e.end_reason());
                let what = (id, t.change, e.started_at(), e.sources(), end);
                self.shape.push(format!("{what:?}"));
            }
            let is_real = t.event.verdict() == Verdict::Real;
            assert!(
                is_real || !self.real.contains(&id),
                "{id} is real no more at {now}"
            );
            if is_real {
                self.real.insert(id);
            }
            let old = self.told.get(&id);
            let age = now - self.newest_frame;
            let is_end = t.change == Change::Closed;
            let told = Told {
                opened: old.map_or(now, |old| old.opened),
                closed: old
                    .and_then(|old| old.closed)
                    .or(is_end.then_some((now, age))),
                event: t.event,
            };
            self.told.insert(id, told);
        }
    }

    fn step(&mut self, input: EngineInput, now: u64) {
        let mut out = Vec::new();
        self.engine.step(input, &mut out);
        self.hear(out, now);
    }

    fn judge(&mut self, id: u64, word: Word, now: u64) {
        let (id, camera, at) = (EventId::new(id).unwrap(), cam(), at(now));
        let verdict = match word {
            Word::Usual if !self.is_on => {
                return self.step(EngineInput::FilterOff { id, camera, at }, now);
            }
            Word::Usual => USUAL,
            Word::Doubt => Verdict::None,
            Word::Real => Verdict::Real,
            Word::SecondLook => Verdict::Pending,
        };
        let complete = false;
        self.step(
            EngineInput::Judged {
                id,
                camera,
                verdict,
                complete,
                at,
            },
            now,
        );
    }

    /// The store has it as real now, and the engine hears of that.
    fn click(&mut self, id: u64, now: u64) {
        let Some(told) = self.told.get(&id) else {
            return;
        };
        let e = &told.event;
        let end = e.ended_at().zip(e.end_reason());
        let stored = Event::new(EventParts {
            id: e.id(),
            camera: cam(),
            kind: e.kind(),
            sources: e.sources(),
            started_at: e.started_at(),
            end: end.map_or(EventEnd::Open, |(at, reason)| EventEnd::Closed {
                at,
                reason,
            }),
            updated_at: e.updated_at(),
            verdict: Verdict::Real,
        });
        let mut out = Vec::new();
        let other = self.engine.made_real(stored.unwrap(), at(now), &mut out);
        out.extend(other);
        self.hear(out, now);
        assert_eq!(
            self.verdict(id),
            Verdict::Real,
            "the word of the user counts at {now}"
        );
    }

    fn verdict(&self, id: u64) -> Verdict {
        self.told[&id].event.verdict()
    }

    fn refused(&self) -> u64 {
        self.engine.counters().verdicts_refused
    }

    fn latched(&self) -> Vec<String> {
        self.engine.latched().map(|l| format!("{l:?}")).collect()
    }

    /// No event pends without a lease, or for longer than a second look may take.
    fn pends_for_good(&self, now: u64) -> bool {
        self.told.values().any(|t| {
            let is_over = now >= self.newest_frame + 5_000 || now >= t.opened + 30_000;
            t.event.verdict() == Verdict::Pending && is_over
        })
    }
}

/// How often a run came to each place that matters.
#[derive(Debug, Default, Clone, Copy)]
struct Seen {
    hidden: usize,
    too_late: usize,
    /// Of these, the ones that a person was in after all.
    real_after: usize,
    clicks_on_hidden: usize,
}

/// Both sides tell the same events and silence the same sources; a verdict differs only where one is hidden, or waits for its end.
fn agree(on: &Side, off: &Side, too_late: &BTreeSet<u64>, now: u64, seen: &mut Seen) {
    assert_eq!(on.shape, off.shape, "at {now}");
    assert_eq!(on.latched(), off.latched(), "at {now}");
    assert!(
        !on.pends_for_good(now) && !off.pends_for_good(now),
        "at {now}"
    );
    for id in on.told.keys() {
        let verdict = on.verdict(*id);
        seen.hidden += usize::from(verdict == USUAL);
        assert!(
            !(verdict == USUAL && too_late.contains(id)),
            "{id} is hidden at {now}"
        );
        let is_waiting = verdict == Verdict::Pending && too_late.contains(id);
        let expected = if verdict == USUAL || is_waiting {
            Verdict::None
        } else {
            verdict
        };
        assert_eq!(off.verdict(*id), expected, "event {id} at {now}");
    }
}

fn compare(hold: u64, ops: &[(u64, Op)], seen: &mut Seen) {
    let (mut on, mut off) = (Side::new(true, hold), Side::new(false, hold));
    let end = ops.last().unwrap().0 + 130_000;
    let mut ops = ops.iter().peekable();
    let (mut dark_until, mut last) = (0, BTreeMap::new());
    let mut too_late = BTreeSet::new();
    for now in (0..end).step_by(100) {
        for side in [&mut on, &mut off] {
            side.step(EngineInput::Tick(at(now)), now);
            if now % 1_000 == 0 && now >= dark_until {
                side.newest_frame = now;
                side.step(
                    EngineInput::Analysis {
                        camera: cam(),
                        at: at(now),
                    },
                    now,
                );
            }
        }
        while let Some((_, op)) = ops.next_if(|o| o.0 == now) {
            let newest = on.told.keys().next_back().copied().unwrap_or(1);
            let of = |back: u64| newest.saturating_sub(back).max(1);
            match *op {
                Op::Sig(i, state) => {
                    let (source, kind) = (EventSource::ALL[i], EventKind::Motion);
                    let signal = RawSignal::new(cam(), kind, source, state, at(now));
                    on.step(EngineInput::Signal(signal.clone()), now);
                    off.step(EngineInput::Signal(signal), now);
                }
                Op::Outage(ms) => dark_until = now + ms,
                Op::Click(back) => {
                    let id = of(back);
                    let is_hidden = on.told.get(&id).is_some_and(|t| t.event.verdict() == USUAL);
                    seen.clicks_on_hidden += usize::from(is_hidden);
                    on.click(id, now);
                    off.click(id, now);
                }
                Op::Judge(back, word) => {
                    let id = of(back);
                    let before = last.get(&id).copied();
                    let is_said = before == Some(Word::Usual) && word == Word::Usual;
                    if is_said || before.is_some() && word == Word::SecondLook {
                        continue;
                    }
                    last.insert(id, word);
                    let refused = on.refused();
                    on.judge(id, word, now);
                    off.judge(id, word, now);
                    let Some(told) = on.told.get(&id) else {
                        continue;
                    };
                    let pends = told.event.verdict() == Verdict::Pending;
                    if pends && word == Word::Usual {
                        assert_eq!(on.refused(), refused + 1, "{id} at {now}");
                        let (closed, age) = told.closed.unwrap();
                        assert!(closed <= now && age > 2_000, "{id} at {now}: {age}");
                        too_late.insert(id);
                        seen.too_late += 1;
                    }
                    seen.real_after += usize::from(word == Word::Real && too_late.contains(&id));
                }
            }
        }
        agree(&on, &off, &too_late, now, seen);
    }
    let ended = |side: &Side| {
        side.told
            .keys()
            .all(|id| side.verdict(*id) != Verdict::Pending)
    };
    assert!(ended(&on) && ended(&off));
}

fn arb_ops() -> impl Strategy<Value = Vec<(u64, Op)>> {
    let state = prop_oneof![
        5 => Just(SignalState::Active),
        3 => Just(SignalState::Inactive),
        3 => Just(SignalState::Pulse)
    ];
    let word = prop_oneof![
        8 => Just(Word::Usual),
        1 => Just(Word::Doubt),
        2 => Just(Word::Real),
        3 => Just(Word::SecondLook)
    ];
    let back = || prop_oneof![4 => Just(0_u64), 1 => 1_u64..4];
    let op = prop_oneof![
        6 => (0_usize..3, state).prop_map(|(s, state)| Op::Sig(s, state)),
        10 => (back(), word).prop_map(|(back, word)| Op::Judge(back, word)),
        1 => back().prop_map(Op::Click),
        3 => (0_u64..9_000).prop_map(Op::Outage),
    ];
    // Close together mostly, so that a word comes between a close and the end of the lease.
    let gap = prop_oneof![4 => 0_u64..12, 1 => 0_u64..200];
    prop::collection::vec((gap, op), 10..90).prop_map(|raw| {
        let mut t = 0;
        let timed = raw.into_iter().map(|(gap, op)| {
            t += gap * 100;
            (t, op)
        });
        timed.collect()
    })
}

#[test]
fn the_switch_and_a_users_word_change_only_what_is_hidden() {
    let seen = std::cell::RefCell::new(Seen::default());
    let config = Config {
        cases: CASES,
        failure_persistence: None,
        ..Config::default()
    };
    let hold = prop_oneof![Just(0_u64), Just(5_000)];
    let mut runner = TestRunner::new(config);
    let result = runner.run(&(hold, arb_ops()), |(hold, ops)| {
        compare(hold, &ops, &mut seen.borrow_mut());
        Ok(())
    });
    result.unwrap();
    let seen = seen.borrow();
    assert!(seen.hidden > 0 && seen.clicks_on_hidden > 0, "{seen:?}");
}

/// Every moment of the word around a close, and every age of the last frame, with a person or a user after it.
#[test]
fn a_late_word_is_only_late_and_whoever_comes_after_it_is_real() {
    let mut seen = Seen::default();
    for age in [1_900, 2_000, 2_100, 4_800, 4_900, 5_000] {
        for wait in [0, 100, 1_000, 2_900, 6_000] {
            for after in [None, Some(Op::Judge(0, Word::Real)), Some(Op::Click(0))] {
                for is_looking in [false, true] {
                    // The last frame is at 90,000.
                    let close = 90_000 + age;
                    let look = is_looking.then_some((90_000, Op::Judge(0, Word::SecondLook)));
                    let mut ops = vec![(90_000, Op::Sig(0, SignalState::Active))];
                    ops.extend(look);
                    ops.push((90_100, Op::Outage(9_000)));
                    ops.push((close, Op::Sig(0, SignalState::Inactive)));
                    ops.push((close + wait, Op::Judge(0, Word::Usual)));
                    ops.extend(after.map(|op| (close + wait + 100, op)));
                    compare(0, &ops, &mut seen);
                }
            }
        }
    }
    assert!(seen.hidden > 0 && seen.too_late > 0, "{seen:?}");
    assert!(seen.real_after > 0 && seen.clicks_on_hidden > 0, "{seen:?}");
}
