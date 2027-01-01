//! Random operations with verdict inputs (ADR 0017 section 6): signals, losses and stops mixed with
//! frames, outages and verdicts. The engine equals the naive oracle, always ends in a shown event
//! when the analysis fails, and its events are the ones it has without the verdict inputs.

use std::collections::BTreeMap;

use proptest::prelude::*;

use super::harness::*;
use super::oracle::Oracle;
use super::*;
use crate::events::{Change, FilterReason};

#[derive(Clone, Copy, Debug)]
enum Op2 {
    Base(In),
    Frame {
        cam: char,
    },
    /// Video arrives again after a silence.
    Video {
        cam: char,
    },
    /// Nobody judges any more.
    NoJudge {
        cam: char,
    },
    /// A verdict on the event `back` before the newest one of the key.
    Judge {
        cam: char,
        kind: EventKind,
        back: usize,
        verdict: Verdict,
        complete: bool,
    },
}

#[derive(Clone, Debug)]
struct Case {
    burst: u64,
    hold: u64,
    max: u64,
    evs: Vec<(u64, Op2)>,
    /// After every deadline.
    end: u64,
    /// From this instant on the wall clock is off by so much.
    step: (u64, i64),
}

impl Case {
    /// The wall time at `mono`, relative to `T0`.
    fn wall(&self, mono: u64) -> i64 {
        let off = if mono < self.step.0 { 0 } else { self.step.1 };
        i64::try_from(mono).unwrap() + off
    }
}

const ANALYSIS_ONLY: EventSources = EventSources::of(EventSource::Analysis);

const VERDICTS: [Verdict; 6] = [
    Verdict::None,
    Verdict::Pending,
    Verdict::Real,
    Verdict::Filtered(FilterReason::UsualMotion),
    Verdict::Filtered(FilterReason::Streak),
    Verdict::Filtered(FilterReason::LightChange),
];

/// `(gap, camera, kind, source, action, back, verdict)`.
type Raw = (u16, u8, u8, u8, u8, u8, u8);

/// The two sources of a case: those of two cameras, or the analysis, which another source joins now
/// and then.
fn pick(src: u8, ours: bool) -> u8 {
    match (ours, src % 4) {
        (true, 0..=2) => ANALYSIS,
        (true, _) => B,
        (false, src) => src % 2,
    }
}

/// Frames come every second on both cameras, except in the outages. With `late` they are reported up
/// to 900 ms after their arrival, as a decoder does.
fn build(
    policy: (u64, u64, u64),
    raw: &[Raw],
    outages: &[(u16, u16)],
    (late, ours): (bool, bool),
) -> Case {
    let (burst, hold, max) = policy;
    let mut t = 0u64;
    // (when it is fed, the time it carries, what)
    let mut evs: Vec<(u64, u64, Op2)> = Vec::new();
    for (gap, cam, kind, src, action, back, verdict) in raw {
        t += u64::from(*gap) % if gap % 7 == 0 { 20_000 } else { 2_000 };
        let cam = if cam % 4 == 0 { 'b' } else { 'a' };
        let kind = if kind % 8 == 0 { PERSON } else { MOTION };
        let src = pick(*src, ours);
        let op = match action % 32 {
            0..=8 => Op2::Base(sig(cam, kind, src, Op::Active)),
            9..=15 => Op2::Base(sig(cam, kind, src, Op::Inactive)),
            16..=17 => Op2::Base(sig(cam, kind, src, Op::Pulse)),
            18 => Op2::Base(In::Lost { cam, src }),
            20 if verdict % 2 == 0 => Op2::Video { cam },
            20 if verdict % 3 == 0 => Op2::NoJudge { cam },
            19 if verdict % 3 == 0 => Op2::Base(In::Shutdown),
            _ => Op2::Judge {
                cam,
                kind,
                back: usize::from(back % 8) / 4,
                // two of three are filtered, the verdict with the most rules
                verdict: VERDICTS[match usize::from(*verdict) % 9 {
                    n if n < 6 => n,
                    n => n - 3,
                }],
                complete: *verdict >= 64,
            },
        };
        evs.push((t, t, op));
    }
    for (cam, shift) in [('a', 0), ('b', 333)] {
        for s in 0..t / 1000 + 20 {
            let at = s * 1000 + shift;
            let out = outages.iter().any(|(from, len)| {
                let from = u64::from(*from) % (t + 1);
                (from..from + 1500 + u64::from(*len) % 9000).contains(&at)
            });
            if !out {
                let delay = if late { (s * 377) % 901 } else { 0 };
                evs.push((at + delay, at, Op2::Frame { cam }));
            }
        }
    }
    evs.sort_by_key(|e| e.0);
    Case {
        burst,
        hold,
        max,
        evs: evs.into_iter().map(|(_, at, op)| (at, op)).collect(),
        end: t + 2 * max + 200_000,
        step: (0, 0),
    }
}

/// Motion that hardly ever stops, on camera `a`, with a healthy analysis that keeps filtering: events
/// reach `max_open`, some of them after a long wait for their token.
fn arb_endless() -> impl Strategy<Value = Case> {
    let op = (any::<u16>(), 0u8..2, any::<u8>(), any::<u8>());
    (
        1u64..=2,
        prop::sample::select(vec![0u64, 1000]),
        prop::collection::vec(op, 30..70),
        prop::option::weighted(0.3, any::<u16>()),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(|(burst, hold, raw, outage, queued, ours)| {
            let mut t = 0u64;
            let mut evs: Vec<(u64, Op2)> = Vec::new();
            if queued {
                // the last of a full queue opens so late that it may still pend at its maximum
                let pulse = |t| (t, Op2::Base(sig('a', MOTION, pick(0, ours), Op::Pulse)));
                evs.extend((0..burst + 3).map(|n| pulse(n * (hold + 1))));
                t = (burst + 3) * (hold + 1);
                evs.push((t, Op2::Base(sig('a', MOTION, pick(0, ours), Op::Active))));
                let judge = Op2::Judge {
                    cam: 'a',
                    kind: MOTION,
                    back: 0,
                    verdict: Verdict::Pending,
                    complete: false,
                };
                evs.push((41_000, judge));
                t += 58_000;
            }
            for (n, (gap, src, action, verdict)) in raw.into_iter().enumerate() {
                // a flood first, which uses the tokens up
                t += u64::from(gap) % if n < 12 && !queued { 300 } else { 9_000 };
                let src = pick(src, ours);
                let op = match action % 16 {
                    0..=3 => Op2::Base(sig('a', MOTION, src, Op::Active)),
                    4..=5 if n < 12 => Op2::Base(sig('a', MOTION, src, Op::Pulse)),
                    4 => Op2::Base(sig('a', MOTION, src, Op::Inactive)),
                    5 if verdict % 4 == 0 => Op2::Base(In::Lost { cam: 'a', src }),
                    _ => Op2::Judge {
                        cam: 'a',
                        kind: MOTION,
                        back: usize::from(verdict % 4 == 3),
                        verdict: VERDICTS[[1, 1, 1, 3, 3, 3, 0, 2][usize::from(verdict / 4) % 8]],
                        complete: verdict >= 64,
                    },
                };
                evs.push((t, op));
            }
            let out = outage.map_or(u64::MAX, |o| u64::from(o) % (t + 1));
            let frames = (0..t / 1000 + 70).map(|s| s * 1000);
            evs.extend(
                frames
                    .filter(|at| !(out..out.saturating_add(4000)).contains(at))
                    .map(|at| (at, Op2::Frame { cam: 'a' })),
            );
            evs.sort_by_key(|e| e.0);
            Case {
                burst,
                hold,
                max: 60_000,
                evs,
                end: t + 400_000,
                step: (0, 0),
            }
        })
}

/// Events of the analysis on camera `a` that are filtered, and then its video is lost again and again. The
/// judge mostly says in time that the evidence is complete; what else happens meanwhile is by chance. With
/// `late`, some frames are read long after their arrival.
fn arb_lost(late: bool) -> impl Strategy<Value = Case> {
    let round = (0u64..12_000, 0u64..14_000, any::<bool>(), 0u8..8);
    let other = (0u64..20_000, any::<u8>(), any::<u8>());
    let rounds = prop::collection::vec((round, prop::collection::vec(other, 0..4)), 2..8);
    let policy = (prop::sample::select(vec![0u64, 1000, 5000]), 1u64..=10);
    (policy, rounds).prop_map(move |((hold, burst), rounds)| {
        let judge = |back, verdict, complete| Op2::Judge {
            cam: 'a',
            kind: MOTION,
            back,
            verdict,
            complete,
        };
        let ours = |op| Op2::Base(sig('a', MOTION, ANALYSIS, op));
        let usual = VERDICTS[3];
        let mut t = 0u64;
        // as in `build`
        let mut evs: Vec<(u64, u64, Op2)> = Vec::new();
        for ((run, gap, stops, word), others) in rounds {
            let last = t + run / 1000 * 1000;
            let mut add = |at: u64, op| evs.push((at, at, op));
            add(t + 100, ours(Op::Active));
            add(t + 500, judge(0, usual, false));
            if stops {
                add(last, ours(Op::Inactive));
            }
            if word > 0 {
                add(last + 1500, judge(usize::from(word == 1), usual, true));
            }
            if word % 2 == 0 {
                let loss = In::Lost {
                    cam: 'a',
                    src: ANALYSIS,
                };
                add(last + 1000 + u64::from(word) * 400, Op2::Base(loss));
            }
            for (after, action, verdict) in others {
                let op = match action % 8 {
                    0..=1 => Op2::Base(sig('a', MOTION, B, Op::Active)),
                    2 => Op2::Base(sig('a', MOTION, B, Op::Inactive)),
                    3 => ours(Op::Pulse),
                    4 if verdict % 4 == 0 => Op2::Base(In::Shutdown),
                    4 if verdict % 4 == 1 => Op2::NoJudge { cam: 'a' },
                    _ => {
                        let word = VERDICTS[usize::from(verdict) % 6];
                        judge(usize::from(action) / 128, word, verdict >= 128)
                    }
                };
                add(t + after, op);
            }
            for s in 0..=(last - t) / 1000 {
                let at = t + s * 1000;
                let delay = if late {
                    s * 377 % 901 + s % 7 / 6 * 6000
                } else {
                    0
                };
                evs.push((at + delay, at, Op2::Frame { cam: 'a' }));
            }
            t = last + 1000 + gap;
            // Mostly it is heard that the video is back, and sometimes long before a frame is judged.
            if word != 7 {
                let early = if word % 3 == 0 { gap } else { 0 };
                evs.push((t - early, t - early, Op2::Video { cam: 'a' }));
            }
        }
        evs.sort_by_key(|e| e.0);
        Case {
            burst,
            hold,
            max: 60_000,
            evs: evs.into_iter().map(|(_, at, op)| (at, op)).collect(),
            end: t + 400_000,
            step: (0, 0),
        }
    })
}

fn arb(late: bool) -> impl Strategy<Value = Case> {
    let raw = (
        any::<u16>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
        any::<u8>(),
    );
    (
        (
            prop_oneof![1 => 1u64..=3, 2 => Just(10u64)],
            prop::sample::select(vec![0u64, 1000, 5000]),
            prop::sample::select(vec![60_000u64, 600_000]),
        ),
        prop::collection::vec(raw, 10..60),
        prop::collection::vec(any::<(u16, u16)>(), 0..4),
        any::<bool>(),
    )
        .prop_map(move |(policy, raw, outages, ours)| build(policy, &raw, &outages, (late, ours)))
}

fn to_input(c: &Case, op: Op2, mono: u64, out: &[Transition]) -> EngineInput {
    let at = arrival(T0 + c.wall(mono), mono);
    match op {
        Op2::Base(input) => engine_input(input, c.wall(mono), mono),
        Op2::Frame { cam } => EngineInput::Analysis {
            camera: camera(cam),
            at,
        },
        Op2::Video { cam } => EngineInput::VideoArrives {
            camera: camera(cam),
            at,
        },
        Op2::NoJudge { cam } => EngineInput::JudgeEnded {
            camera: camera(cam),
            at,
        },
        Op2::Judge {
            cam,
            kind,
            back,
            verdict,
            complete,
        } => {
            let camera = camera(cam);
            let id = out
                .iter()
                .rev()
                .filter(|t| t.change == Change::Opened)
                .filter(|t| *t.event.camera() == camera && t.event.kind() == kind)
                .nth(back)
                .map_or(EventId::new(1_000_000).unwrap(), |t| t.event.id());
            EngineInput::Judged {
                id,
                camera,
                verdict,
                complete,
                at,
            }
        }
    }
}

/// Puts periodic ticks between the inputs, and a last one at the end.
fn with_ticks(c: &Case, period: Option<u64>) -> Vec<(u64, Op2)> {
    let mut evs = c.evs.clone();
    if let Some(p) = period {
        let last = evs.iter().map(|e| e.0).max().unwrap_or(0) + 40_000;
        evs.extend((1..=last / p).map(|n| (n * p, Op2::Base(In::Tick))));
        evs.sort_by_key(|e| e.0);
    }
    evs.push((c.end, Op2::Base(In::Tick)));
    evs
}

/// What an observer of the output alone knows about an event.
struct Watched {
    verdict: Verdict,
    motion: bool,
    cam: char,
    sources: EventSources,
    /// The time of the step that opened it: at or after the open.
    opened: u64,
    /// The time of the step before the one that closed it (at or before the close, which may be a
    /// deadline between the two), and the close.
    closed: Option<(u64, Transition)>,
}

/// The events that may stay filtered without analysis: only it reported them, and since the judge
/// said that their evidence is complete it said nothing else, no frame came, and no video for 10 s.
#[derive(Default)]
struct Vouched {
    ids: std::collections::BTreeSet<EventId>,
    /// Since when there is video again.
    video: BTreeMap<char, u64>,
    /// How often an event was hidden after a step only because of that.
    used: u32,
}

impl Vouched {
    fn note(&mut self, input: &EngineInput, seen: &BTreeMap<EventId, Watched>, now: u64) {
        let of = |camera: &CameraId| camera.as_str().chars().next().unwrap();
        match input {
            EngineInput::VideoArrives { camera, .. } => {
                self.video.entry(of(camera)).or_insert(now);
            }
            EngineInput::JudgeEnded { camera, .. } => {
                self.ids.retain(|id| seen[id].cam != of(camera));
            }
            EngineInput::Judged {
                id,
                complete,
                verdict,
                ..
            } => {
                self.ids.remove(id);
                let is_so = seen.get(id).is_some_and(|w| w.verdict == *verdict);
                if *complete && is_so {
                    self.ids.insert(*id);
                }
            }
            EngineInput::Analysis { camera, .. } => {
                self.ids.retain(|id| seen[id].cam != of(camera));
                self.video.remove(&of(camera));
            }
            EngineInput::Shutdown(_) => {
                *self = Self {
                    used: self.used,
                    ..Self::default()
                }
            }
            _ => {}
        }
        let video = &self.video;
        let is_judged = |id: &EventId| video.get(&seen[id].cam).is_none_or(|v| now < v + 10_000);
        self.ids.retain(is_judged);
    }
}

/// Runs the engine and checks, after every step, what must hold whatever the inputs are.
fn run_checked(c: &Case, evs: &[(u64, Op2)]) -> (Vec<Transition>, EngineCounters) {
    let (out, counters, _) = run_counted(c, evs);
    (out, counters)
}

/// The same, and how often complete evidence was all that hid an event.
fn run_counted(c: &Case, evs: &[(u64, Op2)]) -> (Vec<Transition>, EngineCounters, u32) {
    let mut vouched = Vouched::default();
    let mut e = engine(policy(c.hold, c.max, c.burst));
    let mut out: Vec<Transition> = Vec::new();
    let mut seen: BTreeMap<EventId, Watched> = BTreeMap::new();
    let mut frames: BTreeMap<char, u64> = BTreeMap::new();
    let mut reports = Reports::default();
    let mut now = 0;
    for (mono, op) in evs {
        let before = now;
        now = now.max(*mono);
        let from = out.len();
        let input = to_input(c, *op, *mono, &out);
        e.step(input.clone(), &mut out);
        assert!(out.len() - from <= 8 * e.key_count() + 8 + 2 * 22);
        if let Op2::Frame { cam } = op {
            let f = frames.entry(*cam).or_insert(*mono);
            *f = (*f).max(*mono);
        }
        if matches!(op, Op2::Base(In::Shutdown)) {
            frames.clear();
        }
        for (i, t) in out.iter().enumerate().skip(from) {
            assert_eq!(t.seq, u64::try_from(i).unwrap() + 1);
            watch(&mut seen, t, before, now);
        }
        vouched.note(&input, &seen, now);
        for (id, w) in &seen {
            let kept = w.closed.as_ref().is_none_or(|(at, _)| now < at + 30_000);
            let leased = frames.get(&w.cam).is_some_and(|f| now < f + 5000);
            match w.verdict {
                Verdict::Pending => {
                    assert!(leased && now < w.opened + 30_000, "{id:?} hangs: {c:?}");
                }
                Verdict::Filtered(_) if leased || !kept => {}
                Verdict::Filtered(_) => {
                    let is_ours = w.sources == ANALYSIS_ONLY && vouched.ids.contains(id);
                    assert!(is_ours, "{id:?} hidden: {c:?}");
                    vouched.used += 1;
                }
                Verdict::None | Verdict::Real => {}
            }
        }
        reports.note(*op);
        reports.check(&e, &seen);
        let open: Vec<EventId> = e.open_events().map(|v| v.id).collect();
        let mut want: Vec<EventId> = seen
            .iter()
            .filter(|(_, w)| w.closed.is_none())
            .map(|(id, _)| *id)
            .collect();
        want.sort_by_key(|id| open.iter().position(|o| o == id));
        assert_eq!(open, want, "the open set");
    }
    let counters = e.counters();
    assert_eq!(counters.invalid_transitions, 0);
    assert_eq!(counters.kept_evicted, 0, "the open limit bounds them");
    (out, counters, vouched.used)
}

/// The motion that the cameras report right now, as `(camera, source bit)`.
#[derive(Default)]
struct Reports(std::collections::BTreeSet<(char, u8)>);

impl Reports {
    fn note(&mut self, op: Op2) {
        match op {
            Op2::Base(In::Sig { cam, kind, src, op }) if kind == MOTION => match op {
                Op::Active => _ = self.0.insert((cam, bit(src))),
                Op::Inactive | Op::Pulse => _ = self.0.remove(&(cam, bit(src))),
            },
            Op2::Base(In::Lost { cam, src }) => _ = self.0.remove(&(cam, bit(src))),
            Op2::Base(In::Shutdown) => self.0.clear(),
            _ => {}
        }
    }

    /// Whoever moves is never silently ignored: his source is in an open event or in one that waits
    /// for its token, or it is latched by an event that is shown.
    fn check(&self, e: &Engine, seen: &BTreeMap<EventId, Watched>) {
        for (cam, src) in &self.0 {
            let k = &e.keys[&camera(*cam)][&MOTION];
            if k.latched & src != 0 {
                let cause = seen.values().rev().find(|w| {
                    w.cam == *cam
                        && w.closed.as_ref().is_some_and(|(_, t)| {
                            t.event.end_reason() == Some(EndReason::MaxDuration)
                                && t.event.sources().bits() & src != 0
                        })
                });
                let v = cause.unwrap().verdict;
                assert!(
                    !matches!(v, Verdict::Filtered(_)),
                    "silenced by a hidden event"
                );
            } else {
                let open = k.ev.as_ref().is_some_and(|e| e.seen.bits() & src != 0);
                let waiting = k.pending.iter().any(|p| p.sources.bits() & src != 0);
                assert!(open || waiting, "{cam} {src} is lost");
            }
        }
    }
}

/// Checks one transition against what was known about its event, and remembers it.
fn watch(seen: &mut BTreeMap<EventId, Watched>, t: &Transition, before: u64, now: u64) {
    let v = t.event.verdict();
    let motion = t.event.kind() == MOTION;
    assert!(motion || v == Verdict::None);
    if t.change == Change::Opened {
        assert!(matches!(v, Verdict::None | Verdict::Pending));
        let w = Watched {
            verdict: v,
            motion,
            cam: t.event.camera().as_str().chars().next().unwrap(),
            sources: t.event.sources(),
            opened: now,
            closed: None,
        };
        assert!(seen.insert(t.event.id(), w).is_none(), "an id twice");
        return;
    }
    let w = seen.get_mut(&t.event.id()).unwrap();
    assert!(v == w.verdict || w.verdict.may_become(v), "{t:?}");
    if let Some((_, close)) = &w.closed {
        assert!(w.motion && t.change == Change::Updated && v != w.verdict);
        assert_eq!(t.event.end(), close.event.end());
        assert_eq!(t.event.sources(), close.event.sources());
        assert_eq!(t.event.started_at(), close.event.started_at());
        assert!(Some(t.event.updated_at()) >= t.event.ended_at());
    } else if t.change == Change::Closed {
        w.closed = Some((before, t.clone()));
    } else {
        assert!(t.event.is_open());
    }
    w.verdict = v;
    w.sources = t.event.sources();
}

fn run_oracle(c: &Case, evs: &[(u64, Op2)]) -> (Vec<Rec>, [u64; 3]) {
    let mut o = Oracle::new(c.hold, c.max, c.burst);
    let mut out = Vec::new();
    for (mono, op) in evs {
        let at = (c.wall(*mono), *mono);
        match *op {
            Op2::Base(input) => o.step(input, at.0, at.1, &mut out),
            Op2::Frame { cam } => o.frame(cam, at, &mut out),
            Op2::Video { cam } => o.video(cam, at, &mut out),
            Op2::NoJudge { cam } => o.no_judge(cam, at, &mut out),
            Op2::Judge {
                cam,
                kind,
                back,
                verdict,
                complete,
            } => {
                let key = (cam, kind.event_code().unwrap());
                o.judge(key, back, (codes(verdict), complete), at, &mut out);
            }
        }
    }
    (out, o.ignored)
}

/// The records per camera and kind, each in output order.
fn per_key(v: impl IntoIterator<Item = Rec>) -> BTreeMap<(char, u8), Vec<Rec>> {
    let mut m: BTreeMap<_, Vec<Rec>> = BTreeMap::new();
    for r in v {
        m.entry((r.cam, r.kind)).or_default().push(r);
    }
    m
}

fn recs(out: &[Transition]) -> BTreeMap<(char, u8), Vec<Rec>> {
    per_key(out.iter().map(rec))
}

/// A hidden event that ended at `max_open`: its sources go on in a new event.
fn follows_or_releases(t: &Transition) -> bool {
    let v = t.event.verdict();
    t.event.end_reason() == Some(EndReason::MaxDuration) && matches!(v, Verdict::Filtered(_))
}

/// The output without everything that is about the verdict.
fn without_verdicts(out: &[Transition]) -> BTreeMap<(char, u8), Vec<Rec>> {
    let mut srcs = BTreeMap::new();
    let kept = out.iter().filter(|t| {
        let id = t.event.id();
        let old = srcs.insert(id, t.event.sources().bits());
        t.change != Change::Updated || old != Some(t.event.sources().bits())
    });
    per_key(kept.map(|t| Rec {
        verdict: (0, None),
        ..rec(t)
    }))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

    /// The engine equals the oracle, in output and in what it counted, also with frames that are
    /// reported late or a wall clock that steps once; after every step no verdict hangs and nothing
    /// stays hidden without analysis.
    #[test]
    fn the_engine_with_verdicts_equals_the_naive_oracle(
        mut c in prop_oneof![arb(false), arb(true), arb_endless(), arb_lost(false), arb_lost(true)],
        step in (0u64..300_000, prop_oneof![Just(0i64), -5_000i64..5_000, -86_400_000i64..86_400_000]),
    ) {
        c.step = step;
        let evs = with_ticks(&c, None);
        let (out, counters) = run_checked(&c, &evs);
        let (want, ignored) = run_oracle(&c, &evs);
        prop_assert_eq!(recs(&out), per_key(want));
        prop_assert_eq!(
            [counters.verdicts_unknown_event, counters.verdicts_wrong_kind, counters.verdicts_refused],
            ignored
        );
    }

    /// When a tick runs changes no verdict (a frame reported late is an input older than the engine
    /// clock, so only frames reported at once are compared here).
    #[test]
    fn verdicts_do_not_depend_on_the_tick_schedule(mut c in prop_oneof![2 => arb(false), 1 => arb_endless(), 2 => arb_lost(false)]) {
        // Which event is the newest is read from the output, so a delayed open that is due must be
        // in it before a verdict is addressed, in every schedule.
        c.evs = c.evs.iter().flat_map(|(at, op)| {
            let tick = matches!(op, Op2::Judge { .. }).then_some((*at, Op2::Base(In::Tick)));
            tick.into_iter().chain([(*at, *op)])
        }).collect();
        let base = recs(&run_checked(&c, &with_ticks(&c, None)).0);
        for period in [250u64, 997, 3001] {
            let got = recs(&run_checked(&c, &with_ticks(&c, Some(period))).0);
            prop_assert_eq!(&got, &base, "period {}", period);
        }
    }

    /// Verdict inputs never change which events exist, their times, sources or ends, except after a
    /// filtered event that reached `max_open`: it does not latch.
    #[test]
    fn verdict_inputs_change_nothing_but_the_verdict(c in arb(false)) {
        let mut plain = c.clone();
        plain.evs.retain(|e| matches!(e.1, Op2::Base(_)));
        let with = run_checked(&c, &with_ticks(&c, None)).0;
        let without = run_checked(&plain, &with_ticks(&plain, None)).0;
        prop_assert!(without.iter().all(|t| t.event.verdict() == Verdict::None));
        prop_assume!(!with.iter().any(follows_or_releases));
        prop_assert_eq!(without_verdicts(&with), recs(&without));
    }
}

/// The engine equals the oracle on `evs`, with a hold of 0. Returns the last verdict of each event.
fn last_verdicts(evs: Vec<(u64, Op2)>) -> Vec<Verdict> {
    let c = Case {
        burst: 2,
        hold: 0,
        max: 60_000,
        end: 420_000,
        evs,
        step: (0, 0),
    };
    let evs = with_ticks(&c, None);
    let (out, _) = run_checked(&c, &evs);
    assert_eq!(recs(&out), per_key(run_oracle(&c, &evs).0), "{c:?}");
    let verdicts = out.iter().map(|t| (t.event.id(), t.event.verdict()));
    verdicts.collect::<BTreeMap<_, _>>().into_values().collect()
}

fn usual(back: usize, complete: bool) -> Op2 {
    Op2::Judge {
        cam: 'a',
        kind: MOTION,
        back,
        verdict: VERDICTS[3],
        complete,
    }
}

const FRAME: Op2 = Op2::Frame { cam: 'a' };
const VIDEO: Op2 = Op2::Video { cam: 'a' };
const NO_JUDGE: Op2 = Op2::NoJudge { cam: 'a' };

/// The case that the random test found (#937). Its first event closed at 100, so at 30,100 it is settled: nobody can take its
/// complete evidence back then. The oracle did.
#[test]
fn a_judge_that_ends_30_s_after_the_close_leaves_the_event_as_it_is() {
    let ours = |op| Op2::Base(sig('a', MOTION, ANALYSIS, op));
    let verdicts = last_verdicts(vec![
        (0, FRAME),
        (100, ours(Op::Active)),
        (100, ours(Op::Pulse)),
        (500, usual(0, false)),
        (1_500, usual(0, true)),
        (5_607, VIDEO),
        (5_607, FRAME),
        (5_707, ours(Op::Active)),
        (6_107, usual(0, false)),
        (8_607, FRAME),
        (10_107, usual(1, true)),
        (12_821, VIDEO),
        (12_821, FRAME),
        (13_821, FRAME),
        (15_321, usual(1, true)),
        (20_100, VIDEO),
        (30_100, NO_JUDGE),
    ]);
    assert_eq!(verdicts, [VERDICTS[3], Verdict::None]);
}

/// Everything that ends complete evidence shows an event that closed less than 30 s ago, and no older one: nothing that comes
/// then says anything about it (ADR 0017 section 6).
#[test]
fn what_ends_complete_evidence_reaches_the_events_of_the_last_30_s() {
    const CLOSED: u64 = 6_000;
    let tick = Op2::Base(In::Tick);
    let ours = |op| Op2::Base(sig('a', MOTION, ANALYSIS, op));
    let lost = In::Lost {
        cam: 'a',
        src: ANALYSIS,
    };
    for (after, is_shown) in [(29_999, true), (30_000, false), (50_000, false)] {
        let at = CLOSED + after;
        for (what, ends) in [
            ("no judge", vec![(at, NO_JUDGE)]),
            ("doubt", vec![(at, usual(0, false))]),
            ("video that nobody judges", vec![(at - 10_000, VIDEO)]),
            // Its lease ended while the event was kept, but that is known only now.
            ("a frame read late", vec![(at, tick), (25_000, FRAME)]),
            ("a stop", vec![(at, Op2::Base(In::Shutdown))]),
        ] {
            let mut evs = vec![
                (0, FRAME),
                (100, ours(Op::Active)),
                (500, usual(0, false)),
                (1_500, usual(0, true)),
                (CLOSED, Op2::Base(lost)),
            ];
            evs.extend(ends);
            let expected = if is_shown { Verdict::None } else { VERDICTS[3] };
            assert_eq!(last_verdicts(evs), [expected], "{what} after {after} ms");
        }
    }
}

/// P7: the generator reaches every branch the properties are about.
#[test]
fn the_generator_reaches_every_verdict_branch() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = arb(false);
    let mut seen = BTreeMap::<&str, u32>::new();
    let mut bump = |k: &'static str, n: usize| {
        *seen.entry(k).or_default() += u32::try_from(n).unwrap();
    };
    for _ in 0..120 {
        let c = strat.new_tree(&mut runner).unwrap().current();
        let (out, k) = run_checked(&c, &with_ticks(&c, None));
        let count = |change, open, v: fn(Verdict) -> bool| {
            out.iter()
                .filter(|t| t.change == change && t.event.is_open() == open)
                .filter(|t| v(t.event.verdict()))
                .count()
        };
        let filtered = |v| matches!(v, Verdict::Filtered(_));
        let pending = |v| v == Verdict::Pending;
        let none = |v| v == Verdict::None;
        let real = |v| v == Verdict::Real;
        bump("opened pending", count(Change::Opened, true, pending));
        bump("opened none", count(Change::Opened, true, none));
        bump("open filtered", count(Change::Updated, true, filtered));
        bump("closed filtered", count(Change::Closed, false, filtered));
        bump("closed pending", count(Change::Closed, false, pending));
        bump("late filtered", count(Change::Updated, false, filtered));
        bump("late real", count(Change::Updated, false, real));
        bump("late none", count(Change::Updated, false, none));
        for (name, n) in [
            ("unknown", k.verdicts_unknown_event),
            ("wrong kind", k.verdicts_wrong_kind),
            ("refused", k.verdicts_refused),
        ] {
            bump(name, usize::try_from(n).unwrap());
        }
        let stops = c
            .evs
            .iter()
            .filter(|e| matches!(e.1, Op2::Base(In::Shutdown)));
        bump("stop", stops.count());
    }
    assert_eq!(seen.len(), 12);
    assert!(seen.values().all(|n| *n > 9), "{seen:?}");
}

#[test]
fn the_endless_motion_reaches_both_ways_out_of_a_latch() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = arb_endless();
    let mut seen = [0u32; 4];
    for _ in 0..400 {
        let c = strat.new_tree(&mut runner).unwrap().current();
        let (out, k) = run_checked(&c, &with_ticks(&c, None));
        let hidden = |change| {
            let n = out
                .iter()
                .filter(|t| t.change == change && follows_or_releases(t))
                .count();
            u32::try_from(n).unwrap()
        };
        seen[0] += hidden(Change::Closed);
        seen[1] += hidden(Change::Updated);
        seen[2] += u32::from(k.latches_set > 0);
        seen[3] += u32::from(k.pending_opens > 0);
    }
    assert!(seen.iter().all(|n| *n > 5), "{seen:?}");
}

/// Lost video reaches both ends of complete evidence, and a join after it.
#[test]
fn the_lost_video_reaches_every_way_of_complete_evidence() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = arb_lost(false);
    let mut seen = BTreeMap::<&str, u32>::new();
    for _ in 0..150 {
        let c = strat.new_tree(&mut runner).unwrap().current();
        let (out, _, vouched) = run_counted(&c, &with_ticks(&c, Some(1000)));
        *seen.entry("hidden without analysis").or_default() += vouched;
        for t in out.iter().filter(|t| t.event.verdict() == Verdict::None) {
            let is_ours = t.event.sources() == ANALYSIS_ONLY;
            let name = match (t.change, is_ours) {
                (Change::Closed, true) => "closed none",
                (Change::Updated, true) => "shown again",
                (Change::Updated, false) => "shown after a join",
                _ => continue,
            };
            *seen.entry(name).or_default() += 1;
        }
    }
    assert_eq!(seen.len(), 4);
    assert!(seen.values().all(|n| *n > 30), "{seen:?}");
}

/// Events of the analysis on camera `a`, each with complete evidence and then lost, and doubt that comes within
/// 3 ms of 30 s after the close of one of them (#937).
fn arb_near_the_limit() -> impl Strategy<Value = Case> {
    let round = (1_500u64..6_000, 2_000u64..25_000, any::<bool>(), 0u8..8);
    let doubt = (0usize..6, 0u64..7, 0u8..8, any::<u8>());
    (
        prop::sample::select(vec![0u64, 1_000, 5_000]),
        prop::collection::vec(round, 2..6),
        prop::collection::vec(doubt, 1..5),
    )
        .prop_map(|(hold, rounds, doubts)| {
            let judge = |back, complete| usual(back, complete);
            let ours = |op| Op2::Base(sig('a', MOTION, ANALYSIS, op));
            let (mut t, mut evs, mut closes) = (0, Vec::new(), Vec::new());
            for (run, gap, stops, word) in rounds {
                let last = t + run;
                evs.extend([
                    (t, FRAME),
                    (t + 100, ours(Op::Active)),
                    (t + 500, judge(0, false)),
                    (last, FRAME),
                    (last + 1_500, judge(0, word != 0)),
                ]);
                let close = if stops {
                    evs.push((last, ours(Op::Inactive)));
                    last + hold
                } else {
                    let loss = In::Lost {
                        cam: 'a',
                        src: ANALYSIS,
                    };
                    evs.push((last + 2_000, Op2::Base(loss)));
                    last + 2_000
                };
                if close < last + 1_500 {
                    evs.push((last + 1_600, judge(0, true)));
                }
                closes.push(close);
                t = close.max(last + 1_600) + gap;
            }
            for (which, off, what, more) in doubts {
                let near = closes[which % closes.len()] + 30_000 + off - 3;
                let op = match what {
                    0 | 1 => (near, NO_JUDGE),
                    2 => (near, usual(usize::from(more) % 3, false)),
                    3 | 4 => (near - 10_000, VIDEO),
                    5 => (near - 5_000, FRAME),
                    6 => (near, FRAME),
                    _ if more < 64 => (near, Op2::Base(In::Shutdown)),
                    _ => (near, Op2::Base(In::Tick)),
                };
                evs.push(op);
            }
            evs.sort_by_key(|e| e.0);
            let end = evs.last().unwrap().0 + 200_000;
            Case {
                burst: 10,
                hold,
                max: 60_000,
                evs,
                end,
                step: (0, 0),
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..ProptestConfig::default() })]

    /// Doubt around 30 s after a close: the engine equals the oracle, and the time of a tick decides nothing.
    #[test]
    fn doubt_around_30_s_after_a_close_equals_the_oracle_with_every_tick_schedule(
        c in arb_near_the_limit(),
    ) {
        for period in [None, Some(250u64), Some(997)] {
            let evs = with_ticks(&c, period);
            let (out, counters) = run_checked(&c, &evs);
            let (want, ignored) = run_oracle(&c, &evs);
            prop_assert_eq!(recs(&out), per_key(want), "period {:?}", period);
            prop_assert_eq!(
                [counters.verdicts_unknown_event, counters.verdicts_wrong_kind, counters.verdicts_refused],
                ignored
            );
        }
    }
}

/// P7: the generator reaches both sides of the limit.
#[test]
fn doubt_around_30_s_after_a_close_reaches_both_sides_of_the_limit() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let strat = arb_near_the_limit();
    // shown again, shown in the last 10 ms, hidden for good
    let mut seen = [0_u32; 3];
    for _ in 0..200 {
        let c = strat.new_tree(&mut runner).unwrap().current();
        let evs = with_ticks(&c, None);
        let mut e = engine(policy(c.hold, c.max, c.burst));
        let (mut out, mut closed) = (Vec::new(), BTreeMap::new());
        for (mono, op) in &evs {
            let from = out.len();
            let input = to_input(&c, *op, *mono, &out);
            e.step(input, &mut out);
            for t in &out[from..] {
                let is_hidden = matches!(t.event.verdict(), Verdict::Filtered(_));
                if t.event.sources() != ANALYSIS_ONLY || t.event.is_open() {
                    continue;
                }
                if t.change == Change::Closed && is_hidden {
                    closed.insert(t.event.id(), *mono);
                } else if let Some(at) = closed.remove(&t.event.id()) {
                    seen[0] += 1;
                    seen[1] += u32::from(mono - at >= 29_990);
                }
            }
        }
        seen[2] += u32::try_from(closed.len()).unwrap();
    }
    assert!(seen.iter().all(|n| *n > 20), "{seen:?}");
}
