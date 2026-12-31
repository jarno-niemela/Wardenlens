//! Adversarial tests for #859, public API and public policy only: steps of the wall clock in motion
//! that hardly ever stops. Every run is compared with its twin, which gets the same inputs from a
//! clock that never steps (ADR 0017 section 6, "At `max_open`").
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    reason = "adversarial test code"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, EventId, EventKind, EventSource,
    FilterReason, RawSignal, SignalState, Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const DAY: i64 = 86_400_000;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

#[derive(Clone, Copy, Debug)]
enum Op {
    Sig(usize, SignalState),
    Lost(usize),
    Frame,
    Tick,
    /// A verdict on the event `.0` before the newest one of the camera.
    Judge(usize, Verdict),
}

/// `(mono of the arrival, camera, what)`, in the order the engine gets them.
type Fed = (u64, usize, Op);

#[derive(Clone, Debug)]
struct Case {
    max_open: u64,
    /// The most by which a signal comes late.
    lateness: i64,
    fed: Vec<Fed>,
    /// `(from this instant, the offset grows by)`.
    steps: Vec<(u64, i64)>,
}

fn cam(i: usize) -> CameraId {
    CameraId::new(["a", "b"][i]).unwrap()
}

fn wall(ms: i64) -> UnixMs {
    let ms = ms.clamp(UnixMs::MIN.as_i64(), UnixMs::MAX.as_i64());
    UnixMs::new(ms).unwrap()
}

fn ms(n: u64) -> i64 {
    i64::try_from(n).unwrap()
}

impl Case {
    fn offset(&self, mono: u64) -> i64 {
        let past = self.steps.iter().filter(|(from, _)| *from <= mono);
        past.map(|(_, by)| by).sum()
    }

    /// What each input emitted, with the wall time of input `i` given by `clock(i, mono)`.
    fn run(&self, clock: impl Fn(usize, u64) -> UnixMs) -> Vec<Vec<Transition>> {
        let d = DurationMs::from_millis;
        let policy = EnginePolicy::new(d(1000), d(self.max_open)).unwrap();
        let mut e = Engine::new(policy, EventId::new(1).unwrap());
        let mut ids: [Vec<EventId>; 2] = [Vec::new(), Vec::new()];
        let mut all = Vec::new();
        for (i, (mono, c, op)) in self.fed.iter().enumerate() {
            let at = Arrival {
                wall: clock(i, *mono),
                mono: MonoMs::from_millis(*mono),
            };
            let (camera, src) = (cam(*c), |s: usize| EventSource::ALL[s]);
            let input = match *op {
                Op::Sig(s, state) => EngineInput::Signal(RawSignal::new(
                    camera,
                    EventKind::Motion,
                    src(s),
                    state,
                    at,
                )),
                Op::Lost(s) => EngineInput::Lost {
                    camera,
                    source: src(s),
                    at,
                },
                Op::Frame => EngineInput::Analysis { camera, at },
                Op::Tick => EngineInput::Tick(at),
                Op::Judge(back, verdict) => EngineInput::Judged {
                    id: ids[*c]
                        .iter()
                        .rev()
                        .nth(back)
                        .copied()
                        .unwrap_or(EventId::new(9999).unwrap()),
                    camera,
                    verdict,
                    complete: false,
                    at,
                },
            };
            let mut out = Vec::new();
            e.step(input, &mut out);
            for t in out.iter().filter(|t| t.change == Change::Opened) {
                ids[usize::from(*t.event.camera() == cam(1))].push(t.event.id());
            }
            all.push(out);
        }
        assert_eq!(e.counters().invalid_transitions, 0);
        all
    }
}

/// A transition without its times.
fn shape(t: &Transition) -> impl PartialEq + core::fmt::Debug + use<> {
    let e = &t.event;
    (
        (t.seq, t.change, e.id(), e.camera().clone()),
        (e.sources().bits(), e.end_reason(), e.verdict()),
    )
}

fn start(t: &Transition) -> i64 {
    t.event.started_at().as_i64()
}

/// How often each kind of open was checked.
#[derive(Default, Debug)]
struct Seen {
    follow: usize,
    stepped: usize,
    released: usize,
    floored: usize,
    waited: usize,
    late: usize,
    gaps: usize,
}

/// Compares the run with its twin; every open must be on the clock of the input that caused it.
fn compare(c: &Case, seen: &mut Seen) {
    let flat = c.run(|_, mono| wall(T0 + ms(mono)));
    let real = c.run(|_, mono| wall(T0 + ms(mono) + c.offset(mono)));
    // the engine's own clock after each input, and the input that brought it there
    let mut clock: Vec<(u64, u64)> = Vec::new();
    let mut started: BTreeMap<EventId, i64> = BTreeMap::new();
    for (i, (f, r)) in flat.iter().zip(&real).enumerate() {
        let mono = c.fed[i].0;
        let last = clock.last().map_or(0, |x| x.0);
        clock.push((last.max(mono), mono));
        seen.late += usize::from(mono < last && !f.is_empty());
        assert_eq!(
            f.iter().map(shape).collect::<Vec<_>>(),
            r.iter().map(shape).collect::<Vec<_>>(),
            "the wall clock changed more than times"
        );
        for (n, (f0, r0)) in f.iter().zip(r).enumerate() {
            let e = &r0.event;
            assert!(e.updated_at() >= e.started_at());
            if let Some(end) = e.ended_at() {
                let len = end.as_i64() - start(r0);
                // a stop carries its own wall time, so only the cap of ADR 0007 section 3 bounds it
                assert!((0..=3_600_000).contains(&len), "{len}");
            }
            if r0.change != Change::Opened {
                assert_eq!(started[&e.id()], start(r0), "a start moved");
                continue;
            }
            started.insert(e.id(), start(r0));
            let moved = start(r0) - start(f0);
            let before = n.checked_sub(1).map(|p| &r[p]).filter(|t| {
                t.event.camera() == e.camera()
                    && t.event.end_reason() == Some(EndReason::MaxDuration)
                    && matches!(t.event.verdict(), Verdict::Filtered(_))
            });
            match before {
                Some(old) if old.change == Change::Closed => {
                    seen.follow += 1;
                    seen.stepped += usize::from(old.event.ended_at() != Some(e.started_at()));
                    // Without a step it starts where the old one ends. Only if the old one was opened
                    // by a signal that came late does its stored end lie before the close, by as much.
                    let gap = start(f0) - f[n - 1].event.ended_at().unwrap().as_i64();
                    assert!((0..=c.lateness).contains(&gap), "a gap of {gap}");
                    seen.gaps += usize::from(gap > 0);
                    assert_eq!(moved, c.offset(mono), "the step did not heal");
                    let now = T0 + ms(mono) + c.offset(mono);
                    assert!(start(r0) <= now, "starts after its first input");
                }
                Some(old) => {
                    let end = old.event.ended_at().unwrap().as_i64();
                    let now = T0 + ms(mono) + c.offset(mono);
                    seen.released += 1;
                    seen.floored += usize::from(end > now);
                    assert_eq!(start(r0), now.max(end), "late release");
                    assert_eq!(
                        c.max_open, 60_000,
                        "only a tiny maximum can latch a pending event"
                    );
                }
                None => {
                    // a signal, or an event that waited for its token since `at`
                    let at = u64::try_from(start(f0) - T0).unwrap();
                    seen.waited += usize::from(at < mono.saturating_sub(5_000));
                    let cause = clock.iter().find(|x| x.0 >= at).unwrap().1;
                    let ok = [c.offset(at), c.offset(cause)];
                    // a floored release may wait too
                    assert!(
                        ok.contains(&moved) || c.max_open == 60_000 && moved > ok[0].min(ok[1]),
                        "{moved} is on no clock of {ok:?}"
                    );
                }
            }
        }
    }
}

fn arb() -> impl Strategy<Value = Case> {
    let op = (0u64..9_000, 0usize..2, 0usize..3, any::<u8>(), any::<u8>());
    let by = prop_oneof![
        Just(DAY),
        Just(-DAY),
        Just(3_600_000i64),
        Just(-3_600_000i64),
        -2_000i64..2_000,
        -90_000i64..90_000
    ];
    (
        prop::sample::select(vec![60_000u64, 60_000, 600_000]),
        any::<bool>(),
        prop::collection::vec(op, 60..200),
        prop::collection::vec((prop_oneof![0u64..900_000, 0u64..80_000], by), 0..6),
        any::<bool>(),
    )
        .prop_map(|(max_open, flood, ops, steps, late)| {
            let mut fed: Vec<(u64, Fed)> = Vec::new();
            let mut put = |delay: u64, x: Fed| fed.push((x.0 + delay, x));
            let mut t = 0;
            if flood {
                // the queue of waiting events is full, and the last one goes on
                for n in 0..14 {
                    put(0, (n * 1001, 0, Op::Sig(0, SignalState::Pulse)));
                }
                put(0, (14_014, 0, Op::Sig(0, SignalState::Active)));
                for at in [51_000, 55_000] {
                    put(0, (at, 0, Op::Judge(0, Verdict::Pending)));
                }
                put(0, (76_000, 0, Op::Judge(0, USUAL)));
                t = if max_open == 60_000 { 74_020 } else { 58_000 };
            }
            for (gap, c, src, what, v) in ops {
                t += if max_open == 60_000 { gap } else { gap * 3 };
                let late = if late { u64::from(v) * 9 } else { 0 };
                let op = match what % 32 {
                    0..=9 => Op::Sig(src, SignalState::Active),
                    10 => Op::Sig(src, SignalState::Inactive),
                    11 => Op::Lost(src),
                    12 => Op::Sig(src, SignalState::Pulse),
                    13 => Op::Tick,
                    14 => Op::Judge(0, Verdict::Pending),
                    15 => Op::Judge(1, Verdict::Real),
                    16..=18 => Op::Judge(1, USUAL),
                    _ => Op::Judge(0, USUAL),
                };
                put(late, (t, c, op));
            }
            for at in (0..t + 30_000).step_by(1_000) {
                put(at * 7 % 900, (at, 0, Op::Frame));
                put(at * 3 % 700, (at + 333, 1, Op::Frame));
            }
            put(0, (t + 2_000_000, 0, Op::Tick));
            fed.sort_by_key(|x| x.0);
            Case {
                max_open,
                lateness: if late { 255 * 9 } else { 0 },
                fed: fed.into_iter().map(|x| x.1).collect(),
                steps,
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, ..ProptestConfig::default() })]

    /// Any number of steps, on two cameras with three sources each and inputs that come out of order:
    /// only times change, and every open is on the clock of its own cause.
    #[test]
    fn every_open_is_on_the_clock_of_the_input_that_causes_it(c in arb()) {
        compare(&c, &mut Seen::default());
    }

    /// Wall times that have nothing to do with the monotonic clock, the two limits included, change no
    /// decision and build no invalid event.
    #[test]
    fn senseless_wall_times_change_only_times(
        c in arb(),
        walls in prop::collection::vec(
            prop_oneof![Just(i64::MIN), Just(i64::MAX), UnixMs::MIN.as_i64()..=UnixMs::MAX.as_i64()],
            1..40,
        ),
    ) {
        let flat = c.run(|_, mono| wall(T0 + ms(mono)));
        let wild = c.run(|i, _| wall(walls[i % walls.len()]));
        for (f, w) in flat.iter().flatten().zip(wild.iter().flatten()) {
            prop_assert_eq!(shape(f), shape(w));
        }
        prop_assert_eq!(flat.iter().flatten().count(), wild.iter().flatten().count());
    }
}

/// P7: the generator reaches every kind of open, with a step before it.
#[test]
fn the_generator_reaches_every_kind_of_open() {
    let mut runner = TestRunner::deterministic();
    let mut seen = Seen::default();
    for _ in 0..200 {
        compare(&arb().new_tree(&mut runner).unwrap().current(), &mut seen);
    }
    let all = [
        seen.follow,
        seen.stepped,
        seen.released,
        seen.floored,
        seen.waited,
        seen.late,
        seen.gaps,
    ];
    assert!(all.iter().all(|n| *n > 3), "{seen:?}");
}
