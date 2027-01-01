//! The verdict rules of the engine (ADR 0017 section 6): the lease, the deadlines, the close, the
//! kept events, the stop, and every change through every path. Limits are tested from both sides.

use super::harness::*;
use super::*;
use crate::events::{Change, FilterReason};

const NONE: Verdict = Verdict::None;
const PENDING: Verdict = Verdict::Pending;
const REAL: Verdict = Verdict::Real;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const STREAK: Verdict = Verdict::Filtered(FilterReason::Streak);
const LIGHT: Verdict = Verdict::Filtered(FilterReason::LightChange);
const NOT_WATCHED: Verdict = Verdict::Filtered(FilterReason::NotWatched);
const ALL: [Verdict; 7] = [NONE, PENDING, REAL, USUAL, STREAK, LIGHT, NOT_WATCHED];

fn id(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

/// An engine on camera `a` with a hold of 1 s; every call returns what its step emitted.
struct Run(Engine);

/// `(id, change, verdict)`.
type Got = (u64, Change, Verdict);

impl Run {
    fn new() -> Self {
        Self::with(policy(1000, 600_000, 10))
    }
    fn with(p: EnginePolicy) -> Self {
        Self(engine(p))
    }
    fn step(&mut self, input: EngineInput) -> Vec<Transition> {
        let mut out = Vec::new();
        self.0.step(input, &mut out);
        assert_eq!(self.0.counters().invalid_transitions, 0);
        out
    }
    fn feed(&mut self, input: In, mono: u64) -> Vec<Got> {
        got(&self.step(engine_input(input, i64::try_from(mono).unwrap(), mono)))
    }
    fn on(&mut self, mono: u64) -> Vec<Got> {
        self.feed(act(A), mono)
    }
    fn off(&mut self, mono: u64) -> Vec<Got> {
        self.feed(ina(A), mono)
    }
    fn tick(&mut self, mono: u64) -> Vec<Got> {
        self.feed(In::Tick, mono)
    }
    fn frame(&mut self, mono: u64) -> Vec<Got> {
        got(&self.step(EngineInput::Analysis {
            camera: camera('a'),
            at: arrival(T0 + i64::try_from(mono).unwrap(), mono),
        }))
    }
    fn judge(&mut self, n: u64, verdict: Verdict, mono: u64) -> Vec<Got> {
        self.judge_on('a', n, verdict, mono)
    }
    fn judge_on(&mut self, cam: char, n: u64, verdict: Verdict, mono: u64) -> Vec<Got> {
        got(&self.step(EngineInput::Judged {
            id: id(n),
            camera: camera(cam),
            verdict,
            complete: false,
            at: arrival(T0 + i64::try_from(mono).unwrap(), mono),
        }))
    }
    /// Verdicts that were ignored: `(unknown event, wrong kind, refused)`.
    fn ignored(&self) -> (u64, u64, u64) {
        let c = self.0.counters();
        (
            c.verdicts_unknown_event,
            c.verdicts_wrong_kind,
            c.verdicts_refused,
        )
    }
    /// Event 1 with `verdict` at mono 100, open or closed, with the newest frame at 100. A closed one
    /// stopped at 100 and closed at 100 (hold 0).
    fn at_verdict(verdict: Verdict, open: bool) -> Self {
        let mut r = Self::with(policy(0, 600_000, 10));
        r.frame(0);
        r.on(0);
        if verdict != PENDING {
            assert_eq!(r.judge(1, verdict, 50), [(1, Change::Updated, verdict)]);
        }
        r.frame(100);
        if !open {
            assert_eq!(r.off(100), [(1, Change::Closed, verdict)]);
        }
        r
    }
}

fn got(out: &[Transition]) -> Vec<Got> {
    out.iter()
        .map(|t| (t.event.id().get(), t.change, t.event.verdict()))
        .collect()
}

fn opened(n: u64, v: Verdict) -> Vec<Got> {
    vec![(n, Change::Opened, v)]
}
fn updated(n: u64, v: Verdict) -> Vec<Got> {
    vec![(n, Change::Updated, v)]
}
fn closed(n: u64, v: Verdict) -> Vec<Got> {
    vec![(n, Change::Closed, v)]
}

// ---------------------------------------------------------------------------------- the lease

#[test]
fn a_motion_event_opens_as_pending_only_while_the_lease_runs() {
    assert_eq!(Run::new().on(0), opened(1, NONE), "never analysed");
    for (at, want) in [(0, PENDING), (4999, PENDING), (5000, NONE), (5001, NONE)] {
        let mut r = Run::new();
        assert_eq!(r.frame(0), []);
        assert_eq!(r.on(at), opened(1, want), "opened at {at}");
    }
}

#[test]
fn a_lease_is_only_for_motion_on_its_own_camera() {
    let mut r = Run::new();
    r.frame(0);
    assert_eq!(
        r.feed(sig('b', MOTION, A, Op::Active), 1),
        opened(1, NONE),
        "another camera"
    );
    assert_eq!(
        r.feed(sig('a', PERSON, A, Op::Active), 2),
        opened(2, NONE),
        "another kind"
    );
    assert_eq!(r.on(3), opened(3, PENDING));
}

#[test]
fn the_end_of_the_lease_makes_what_depends_on_it_none() {
    for open in [true, false] {
        for v in ALL {
            let mut r = Run::at_verdict(v, open);
            let changes = !matches!(v, NONE | REAL);
            assert_eq!(r.tick(5099), [], "{v:?}, open {open}");
            let want = if changes { updated(1, NONE) } else { vec![] };
            assert_eq!(r.tick(5100), want, "{v:?}, open {open}");
            assert_eq!(r.tick(9000), [], "{v:?}, open {open}: once");
            assert_eq!(r.ignored(), (0, 0, 0), "a timer is not a refused verdict");
        }
    }
}

#[test]
fn a_lease_counts_from_the_newest_frame_not_from_its_report() {
    let mut r = Run::at_verdict(USUAL, true);
    r.tick(3000);
    r.frame(2000); // reported late: the lease ends at 7000, not at 8000
    r.frame(1000); // an older one does not shorten it
    assert_eq!(r.tick(6999), []);
    assert_eq!(r.tick(7000), updated(1, NONE));
    // a report of a frame that is already too old starts no lease
    r.off(8000);
    r.tick(20_000);
    r.frame(15_000);
    assert_eq!(r.on(20_000), opened(2, NONE));
    r.off(20_000);
    r.frame(15_002);
    assert_eq!(r.on(20_001), opened(3, PENDING));
}

#[test]
fn a_new_lease_does_not_bring_a_verdict_back() {
    let mut r = Run::at_verdict(USUAL, true);
    assert_eq!(r.frame(5100), updated(1, NONE), "the old lease ended first");
    assert_eq!(r.judge(1, USUAL, 5200), []);
    assert_eq!(r.ignored(), (0, 0, 1));
    assert_eq!(r.judge(1, REAL, 5300), updated(1, REAL));
}

#[test]
fn a_verdict_that_arrives_when_the_time_is_over_is_too_late() {
    // no tick ran in between: the end of the lease is handled before the verdict
    let mut r = Run::at_verdict(PENDING, true);
    assert_eq!(r.judge(1, USUAL, 5099), updated(1, USUAL));
    let mut r = Run::at_verdict(PENDING, true);
    assert_eq!(r.judge(1, USUAL, 5100), updated(1, NONE));
    assert_eq!(r.ignored(), (0, 0, 1));
}

#[test]
fn an_idle_lease_needs_no_timer() {
    let mut r = Run::new();
    r.frame(0);
    assert_eq!(r.0.scheduled(), 0);
    r.on(1);
    assert_eq!(r.0.scheduled(), 1);
    r.judge(1, NONE, 2);
    r.off(3);
    r.tick(1003);
    assert_eq!(r.0.scheduled(), 0, "a kept event without a timer");
    // a verdict takes the timer of a kept event away
    r.frame(1003);
    r.on(1003);
    r.off(1003);
    r.tick(2003);
    assert_eq!(r.0.scheduled(), 1);
    r.judge(2, REAL, 2003);
    assert_eq!(r.0.scheduled(), 0);
    // and so does the end of its 30 s, seen at the next frame
    let mut r = filtered_and_closed_at_0(29_999);
    assert_eq!(r.0.scheduled(), 1);
    r.frame(30_000);
    assert_eq!(r.0.scheduled(), 0);
}

/// Event 1, filtered, opened and closed at 0, with a frame every second and one at `newest`.
fn filtered_and_closed_at_0(newest: u64) -> Run {
    let mut r = Run::with(policy(0, 600_000, 10));
    r.frame(0);
    r.on(0);
    r.judge(1, USUAL, 0);
    assert_eq!(r.off(0), closed(1, USUAL));
    for s in 1..newest.div_ceil(1000) {
        r.frame(s * 1000);
    }
    assert_eq!(r.frame(newest), []);
    r
}

// ------------------------------------------------------------------------------- the deadlines

#[test]
fn a_pending_verdict_runs_out_10_s_after_the_open_or_30_s_with_a_second_look() {
    for (looks, limit) in [
        (&[][..], 10_000u64),
        (&[9_999][..], 30_000),
        (&[1, 9_000, 29_999][..], 30_000), // saying it again does not extend it
    ] {
        for open in [true, false] {
            let mut r = Run::new();
            r.frame(0);
            r.on(0);
            if !open {
                r.off(1);
                assert_eq!(r.tick(1001), closed(1, PENDING));
            }
            let mut feed: Vec<(u64, bool)> = (1..30).map(|s| (s * 1000 + 500, false)).collect();
            feed.extend(looks.iter().map(|t| (*t, true)));
            feed.sort_unstable();
            for (at, look) in feed.into_iter().filter(|(at, _)| *at < limit) {
                let got = if look {
                    r.judge(1, PENDING, at)
                } else {
                    r.frame(at)
                };
                let close = !open && at < 1001;
                assert!(got.is_empty() || close, "{limit} at {at}: {got:?}");
            }
            assert_eq!(r.tick(limit - 1), [], "limit {limit}, open {open}");
            assert_eq!(r.tick(limit), updated(1, NONE), "limit {limit}");
            assert_eq!(r.ignored(), (0, 0, 0));
        }
    }
}

#[test]
fn the_deadline_touches_only_a_pending_verdict() {
    let mut r = Run::new();
    for (n, v) in [(1, USUAL), (2, REAL), (3, NONE)] {
        let t = (n - 1) * 100;
        let mut r2 = Run::new();
        r2.frame(t);
        r2.on(t);
        assert_eq!(r2.judge(1, v, t + 1), updated(1, v));
        for s in 1..=40 {
            assert_eq!(r2.frame(t + s * 1000), [], "{v:?} after {s} s");
        }
    }
    // and of two pending ones only the one whose time has come
    r.frame(0);
    r.on(0);
    r.off(0);
    r.tick(1000);
    r.frame(4000);
    r.on(5000);
    r.frame(8000);
    assert_eq!(r.tick(10_000), updated(1, NONE));
    r.frame(12_000);
    assert_eq!(r.tick(14_999), []);
    assert_eq!(r.tick(15_000), updated(2, NONE));
}

#[test]
fn the_deadline_of_a_delayed_open_counts_from_the_open() {
    // burst 1: the second activity starts at 100 and opens at 10,000, with the first token
    let mut r = Run::with(policy(0, 600_000, 1));
    r.on(0);
    r.off(50);
    r.on(100);
    r.frame(9_000);
    assert_eq!(r.tick(10_000), opened(2, PENDING));
    assert_eq!(r.frame(13_000), []);
    assert_eq!(r.frame(17_000), []);
    assert_eq!(r.tick(19_999), []);
    let out = r.step(engine_input(In::Tick, 0, 20_000));
    assert_eq!(got(&out), updated(2, NONE));
    let e = &out.first().unwrap().event;
    assert_eq!(e.started_at().as_i64(), T0 + 100);
    assert_eq!(
        e.updated_at().as_i64(),
        T0 + 20_000,
        "the deadline's own time"
    );
}

#[test]
fn the_lease_of_a_delayed_open_counts_at_the_open() {
    // the analysis was alive when the activity began at 100, and lost at the open at 10,000
    let mut r = Run::with(policy(0, 600_000, 1));
    r.on(0);
    r.off(50);
    r.on(100);
    r.frame(200);
    assert_eq!(r.tick(10_000), opened(2, NONE));
}

#[test]
fn an_event_that_closes_as_it_opens_still_gets_its_second_look() {
    // kept from 0 to 30,000 and pending until 30,000: the deadline is not lost with the event
    let mut r = Run::with(policy(0, 600_000, 10));
    r.frame(0);
    r.on(0);
    r.off(0);
    r.judge(1, PENDING, 0);
    for s in 1..30 {
        assert_eq!(r.frame(s * 1000), []);
    }
    assert_eq!(r.tick(29_999), []);
    assert_eq!(r.tick(30_000), updated(1, NONE));
}

// ------------------------------------------------------------------------------------ the judge

#[test]
fn a_verdict_gives_one_updated_with_the_whole_event_and_the_same_again_gives_none() {
    let mut r = Run::new();
    r.frame(0);
    let first = r.step(engine_input(act(A), 0, 0));
    let before = first.first().unwrap().event.clone();
    let judged = |v, mono| EngineInput::Judged {
        id: id(1),
        camera: camera('a'),
        verdict: v,
        complete: false,
        at: arrival(T0 + 700, mono),
    };
    let out = r.step(judged(USUAL, 600));
    assert_eq!(out.len(), 1);
    let t = out.first().unwrap();
    assert_eq!((t.seq, t.change), (2, Change::Updated));
    let mut want = before.into_parts();
    want.verdict = USUAL;
    want.updated_at = UnixMs::new(T0 + 700).unwrap();
    assert_eq!(t.event.clone().into_parts(), want);
    assert_eq!(r.step(judged(USUAL, 601)), []);
    assert_eq!(r.ignored(), (0, 0, 0));
    // the verdict stays with the event when a source joins it
    let joined = r.step(engine_input(act(B), 602, 602));
    assert_eq!(got(&joined), updated(1, USUAL));
}

#[test]
fn a_verdict_on_a_closed_event_keeps_its_end() {
    for reason in [
        EndReason::Stopped,
        EndReason::MaxDuration,
        EndReason::SourceLost,
    ] {
        let mut r = Run::with(policy(1000, 60_000, 10));
        r.on(0);
        r.frame(500);
        let close = match reason {
            EndReason::Stopped => {
                r.off(1000);
                r.step(engine_input(In::Tick, 2000, 2000))
            }
            EndReason::MaxDuration => r.step(engine_input(In::Tick, 60_000, 60_000)),
            _ => r.step(engine_input(lost(A), 2000, 2000)),
        };
        let end = close.first().unwrap().event.end();
        assert_eq!(close.first().unwrap().event.end_reason(), Some(reason));
        // evidence from before the end: `updated_at` still does not go back behind it
        let out = r.step(EngineInput::Judged {
            id: id(1),
            camera: camera('a'),
            verdict: REAL,
            complete: false,
            at: arrival(T0 + 600, 600),
        });
        assert_eq!(got(&out), updated(1, REAL));
        let e = &out.first().unwrap().event;
        assert_eq!(e.end(), end);
        assert_eq!(e.started_at().as_i64(), T0);
        assert_eq!(Some(e.updated_at()), e.ended_at());
        assert_eq!(r.0.open_events().count(), 0, "it is not open again");
    }
}

/// Every pair of verdicts through every path that can change one, for an open and a closed event.
#[test]
fn every_path_follows_the_table_of_allowed_changes() {
    for open in [true, false] {
        for from in ALL {
            for to in ALL {
                let mut r = Run::at_verdict(from, open);
                let ok = match from {
                    PENDING => to != PENDING,
                    NONE => to == REAL,
                    REAL => false,
                    NOT_WATCHED => matches!(to, NONE | REAL | USUAL),
                    Verdict::Filtered(_) => matches!(to, NONE | REAL),
                };
                let want = if ok { updated(1, to) } else { vec![] };
                let ctx = format!("{from:?} to {to:?}, open {open}");
                assert_eq!(r.judge(1, to, 200), want, "{ctx}");
                let refused = u64::from(!ok && from != to);
                assert_eq!(r.ignored(), (0, 0, refused), "{ctx}");
                // what the event has now is what its next transition says
                let now = if ok { to } else { from };
                if open {
                    assert_eq!(r.off(200), closed(1, now), "{ctx}");
                }
            }
            // the stop: a filtered or pending event is shown, open or closed
            let mut r = Run::at_verdict(from, open);
            let after = if from == REAL { REAL } else { NONE };
            let want = match (open, from) {
                (true, _) => closed(1, after),
                (false, NONE | REAL) => vec![],
                (false, _) => updated(1, NONE),
            };
            assert_eq!(r.feed(In::Shutdown, 200), want, "{from:?}, open {open}");
        }
    }
}

#[test]
fn a_verdict_for_another_kind_changes_nothing_and_is_counted() {
    let kinds = EventKind::ALL
        .into_iter()
        .filter(|k| k.is_event_kind() && *k != MOTION);
    for kind in kinds {
        let mut r = Run::with(policy(0, 600_000, 10));
        r.frame(0);
        r.feed(sig('a', kind, A, Op::Active), 0);
        for v in ALL {
            assert_eq!(r.judge(1, v, 1), [], "{kind:?} {v:?}");
        }
        assert_eq!(r.ignored(), (0, 7, 0), "{kind:?}");
        assert_eq!(r.feed(sig('a', kind, A, Op::Inactive), 2), closed(1, NONE));
        r.judge(1, REAL, 3);
        assert_eq!(r.ignored(), (1, 7, 0), "{kind:?}");
        let keys = r.0.keys.values().flat_map(BTreeMap::values);
        assert_eq!(keys.map(|k| k.kept.len()).sum::<usize>(), 0, "not kept");
    }
}

#[test]
fn a_verdict_for_an_event_the_engine_does_not_hold_is_counted_and_dropped() {
    let mut r = Run::new();
    assert_eq!(r.judge(1, REAL, 0), [], "no camera yet");
    assert_eq!(r.0.key_count(), 0, "a verdict creates no key");
    r.feed(sig('a', PERSON, A, Op::Active), 0);
    assert_eq!(r.judge(9, REAL, 0), [], "no motion key yet");
    r.on(0);
    r.feed(sig('b', MOTION, A, Op::Active), 0);
    assert_eq!(r.judge(9, REAL, 1), [], "no such id");
    assert_eq!(r.judge_on('b', 2, REAL, 1), [], "the id of another camera");
    assert_eq!(r.ignored(), (4, 0, 0));
    assert_eq!(r.judge(2, REAL, 2), updated(2, REAL));
}

// ------------------------------------------------------------------------------- after the close

#[test]
fn an_event_closes_as_filtered_only_with_a_frame_of_the_last_2_s() {
    type Close = fn(&mut Run) -> Vec<Got>;
    let ways: [(&str, Close); 3] = [
        ("hold", |r| r.tick(60_000)),
        ("max", |r| r.tick(60_000)),
        ("lost", |r| r.feed(lost(A), 60_000)),
    ];
    for (name, close) in ways {
        for (newest, want) in [
            (59_999, USUAL),
            (58_000, USUAL),
            (57_999, NONE),
            (55_001, NONE),
        ] {
            let mut r = Run::with(policy(1000, 60_000, 10));
            let opened_at = u64::from(name != "max");
            r.frame(opened_at);
            r.on(opened_at);
            r.judge(1, USUAL, opened_at);
            for s in 1..55 {
                r.frame(s * 1000);
            }
            r.frame(55_001);
            if newest < 59_000 {
                r.frame(newest);
            }
            if name == "hold" {
                assert_eq!(r.off(59_000), []);
            }
            assert_eq!(r.frame(newest), []);
            let got = close(&mut r);
            assert_eq!(got[..1], closed(1, want), "{name}, frame at {newest}");
        }
    }
}

#[test]
fn a_real_event_closes_as_real_without_any_frame() {
    let mut r = Run::with(policy(0, 600_000, 10));
    r.on(0);
    r.judge(1, REAL, 1);
    assert_eq!(r.off(50_000), closed(1, REAL));
}

#[test]
fn a_closed_event_takes_a_verdict_for_30_s() {
    for (at, want, unknown) in [(31_099, updated(1, REAL), 0), (31_100, vec![], 1)] {
        let mut r = Run::new();
        r.on(0);
        r.off(100);
        assert_eq!(r.tick(1100), closed(1, NONE));
        assert_eq!(r.judge(1, REAL, at), want);
        assert_eq!(r.ignored(), (unknown, 0, 0), "at {at}");
    }
}

#[test]
fn a_filtered_event_stays_filtered_once_its_30_s_are_over() {
    // closed at 0; the last frame decides whether the lease ends at 29,999 or at 30,000
    for (newest, want) in [(24_999, updated(1, NONE)), (25_000, vec![])] {
        let mut r = filtered_and_closed_at_0(newest);
        assert_eq!(r.tick(40_000), want, "newest frame {newest}");
        assert_eq!(r.0.scheduled(), 0);
    }
    for (stop, want) in [(29_999, updated(1, NONE)), (30_000, vec![])] {
        let mut r = filtered_and_closed_at_0(29_500);
        assert_eq!(r.feed(In::Shutdown, stop), want, "stopped at {stop}");
    }
}

#[test]
fn the_fifteenth_kept_event_pushes_out_the_oldest_which_is_then_shown() {
    for v in ALL {
        // a burst the real policy does not have
        let mut r = Run::with(policy(0, 600_000, 40));
        r.frame(0);
        for n in 1..=14u64 {
            r.on(n);
            if n == 1 && v != PENDING {
                r.judge(1, v, n);
            } else if n > 1 {
                r.judge(n, REAL, n);
            }
            let end = if n == 1 { v } else { REAL };
            assert_eq!(r.off(n), closed(n, end));
        }
        assert_eq!(r.0.counters().kept_evicted, 0, "14 fit");
        r.on(15);
        r.judge(15, REAL, 15);
        let mut want = closed(15, REAL);
        if !matches!(v, NONE | REAL) {
            want.extend(updated(1, NONE));
        }
        assert_eq!(r.off(15), want, "{v:?}");
        assert_eq!(r.0.counters().kept_evicted, 1);
        r.judge(1, REAL, 16);
        assert_eq!(r.ignored(), (1, 0, 0), "the oldest is gone");
        r.judge(2, REAL, 16);
        assert_eq!(r.ignored(), (1, 0, 0), "the next one is not");
    }
}

#[test]
fn kept_events_whose_time_is_over_make_room() {
    let mut r = Run::with(policy(0, 600_000, 40));
    for n in 1..=14 {
        r.on(n);
        r.off(n);
    }
    r.on(30_014);
    r.off(30_014);
    assert_eq!(r.0.counters().kept_evicted, 0);
}

#[test]
fn an_event_that_waited_for_its_open_is_kept_for_30_s_from_that_open() {
    // burst 1: the pulse at 100 opens and closes at 10,000, with the first token
    for (at, want) in [(39_999, updated(2, REAL)), (40_000, vec![])] {
        let mut r = Run::with(policy(0, 600_000, 1));
        r.on(0);
        r.off(50);
        r.feed(sig('a', MOTION, A, Op::Pulse), 100);
        let mut want_open = opened(2, NONE);
        want_open.extend(closed(2, NONE));
        assert_eq!(r.tick(10_000), want_open);
        assert_eq!(r.judge(2, REAL, at), want, "at {at}");
    }
}

#[test]
fn a_late_filtered_needs_a_frame_of_the_last_2_s_before_the_close() {
    for (newest, ok) in [(3000, true), (2999, false)] {
        let mut r = Run::with(policy(0, 600_000, 10));
        r.frame(newest);
        r.on(newest);
        assert_eq!(r.off(5000), closed(1, PENDING));
        r.frame(5001); // too late: what happened before the close was not seen
        let want = if ok { updated(1, USUAL) } else { vec![] };
        assert_eq!(r.judge(1, USUAL, 5002), want, "newest frame {newest}");
        assert_eq!(r.ignored(), (0, 0, u64::from(!ok)));
        if !ok {
            for s in 6..13 {
                assert_eq!(r.frame(s * 1000), []);
            }
            assert_eq!(r.tick(12_999), updated(1, NONE), "its own deadline");
        }
    }
    // the other verdicts do not need it
    for v in [NONE, REAL] {
        let mut r = Run::with(policy(0, 600_000, 10));
        r.frame(0);
        r.on(0);
        r.off(4000);
        assert_eq!(r.judge(1, v, 4001), updated(1, v));
    }
}

// ----------------------------------------------------------------------- the end at `max_open`

/// Motion from 0 that never stops, with a frame every second up to 60,000 and `max_open` 60 s.
fn endless(verdict: Verdict) -> Run {
    let mut r = Run::with(policy(1000, 60_000, 10));
    r.frame(0);
    r.on(0);
    r.judge(1, verdict, 0);
    for s in 1..60 {
        assert_eq!(r.frame(s * 1000), []);
    }
    r
}

#[test]
fn a_filtered_event_at_its_maximum_is_followed_by_a_new_one_at_once() {
    let mut r = endless(USUAL);
    assert_eq!(r.tick(59_999), []);
    let out = r.step(engine_input(In::Tick, 60_000, 60_000));
    assert_eq!(
        got(&out),
        [(1, Change::Closed, USUAL), (2, Change::Opened, PENDING)]
    );
    let (old, new) = (&out[0].event, &out[1].event);
    assert_eq!(old.end_reason(), Some(EndReason::MaxDuration));
    assert_eq!(Some(new.started_at()), old.ended_at(), "no gap, no overlap");
    assert_eq!(r.0.latched().count(), 0);
    assert_eq!(r.0.counters().latches_set, 0);
    // what the old one turns into later does not matter to the new one
    assert_eq!(r.judge(1, REAL, 60_001), updated(1, REAL));
    assert_eq!(r.judge(2, REAL, 60_002), updated(2, REAL));
    // the new one is shown, so it latches at its own maximum
    assert_eq!(r.tick(119_999), []);
    assert_eq!(r.tick(120_000), closed(2, REAL));
    assert_eq!(r.0.latched().count(), 1);
    assert_eq!(r.0.counters().latches_set, 1);
}

#[test]
fn a_shown_event_at_its_maximum_latches_as_before() {
    for v in [NONE, REAL] {
        let mut r = endless(v);
        assert_eq!(r.tick(60_000), closed(1, v));
        assert_eq!(r.on(60_001), [], "latched");
        assert_eq!(r.0.latched().count(), 1);
    }
    // filtered, but not seen in the last 2 s: it closes as none
    let mut r = Run::with(policy(1000, 60_000, 10));
    r.frame(0);
    r.on(0);
    r.judge(1, USUAL, 0);
    for s in 1..58 {
        r.frame(s * 1000);
    }
    assert_eq!(r.tick(60_000), closed(1, NONE));
    assert_eq!(r.0.latched().count(), 1);
}

#[test]
fn only_the_sources_that_are_active_at_the_maximum_carry_on() {
    let mut r = endless(USUAL);
    r.feed(act(B), 59_100);
    r.feed(act(C), 59_200);
    r.feed(ina(C), 59_300);
    let out = r.step(engine_input(In::Tick, 60_000, 60_000));
    assert_eq!(got(&out).len(), 2, "one event for both");
    assert_eq!(out[1].event.sources().bits(), bit(A) | bit(B));
    // both are followed: the new event ends when the last one stops
    assert_eq!(r.off(60_100), []);
    assert_eq!(r.feed(ina(B), 60_200), []);
    assert_eq!(r.tick(61_200), closed(2, PENDING));
}

#[test]
fn without_a_token_the_next_event_waits_and_is_not_lost() {
    // burst 1; the public policy has a token back long before `max_open`, so this one is spent by hand
    let mut r = Run::with(policy(0, 60_000, 1));
    r.on(0);
    r.off(0); // event 1 took the token; the next one comes at 10,000
    r.on(1);
    r.frame(9_000);
    assert_eq!(r.tick(10_000), opened(2, PENDING)); // started at 1, so its maximum is 60,001
    r.judge(2, USUAL, 10_000);
    for s in 10..60 {
        r.frame(s * 1000);
    }
    r.0.keys
        .get_mut(&camera('a'))
        .and_then(|k| k.get_mut(&MOTION))
        .map(|k| k.take(60_000));
    assert_eq!(r.tick(60_001), closed(2, USUAL));
    assert_eq!(r.0.counters().pending_opens, 2);
    r.frame(64_000);
    r.frame(68_000);
    assert_eq!(r.tick(69_999), []);
    let out = r.step(engine_input(In::Tick, 70_000, 70_000));
    assert_eq!(got(&out), opened(3, PENDING));
    assert_eq!(out[0].event.started_at().as_i64(), T0 + 60_001);
}

/// Event 5 waited for its token until 40,000 and still pends at its maximum, 60,003, in its second
/// look. It is shown, so it latches.
fn pending_at_the_maximum() -> Run {
    let mut r = Run::with(policy(0, 60_000, 1));
    r.on(0);
    r.off(0);
    for t in 1..4 {
        r.on(t);
        r.off(t);
    }
    r.on(4);
    for s in 1..=40 {
        r.frame(s * 1000);
    }
    assert_eq!(r.judge(5, PENDING, 40_001), []);
    for s in 41..=60 {
        assert_eq!(r.frame(s * 1000), []);
    }
    assert_eq!(r.tick(60_004), closed(5, PENDING));
    assert_eq!(r.0.latched().count(), 1);
    r
}

#[test]
fn an_event_that_is_filtered_after_it_latched_releases_its_source() {
    let mut r = pending_at_the_maximum();
    let out = r.step(EngineInput::Judged {
        id: id(5),
        camera: camera('a'),
        verdict: USUAL,
        complete: false,
        at: arrival(T0 + 60_000, 61_000),
    });
    assert_eq!(
        got(&out),
        [(5, Change::Updated, USUAL), (6, Change::Opened, PENDING)]
    );
    assert_eq!(
        Some(out[1].event.started_at()),
        out[0].event.ended_at(),
        "never before the end of the old one"
    );
    assert_eq!(r.0.latched().count(), 0);
    // the source is followed again
    assert_eq!(r.off(61_500), closed(6, PENDING));
    // with evidence from after the end, the new event starts at that evidence
    let mut r = pending_at_the_maximum();
    r.judge(5, USUAL, 61_000);
    let start = r.0.open_events().next().unwrap().started_at;
    assert_eq!(start.as_i64(), T0 + 61_000);

    for v in [NONE, REAL] {
        let mut r = pending_at_the_maximum();
        assert_eq!(r.judge(5, v, 61_000), updated(5, v));
        assert_eq!(r.0.latched().count(), 1, "shown: {v:?}");
    }
}

#[test]
fn a_late_release_touches_only_a_source_that_is_still_silent() {
    // the source reported its stop in between: nothing moves any more
    let mut r = pending_at_the_maximum();
    r.off(60_500);
    assert_eq!(r.judge(5, USUAL, 61_000), updated(5, USUAL));
    assert_eq!(r.0.open_events().count(), 0);
    // another source has opened an event: the released one joins it
    let mut r = pending_at_the_maximum();
    assert_eq!(r.feed(act(B), 60_500), opened(6, PENDING));
    let out = r.step(EngineInput::Judged {
        id: id(5),
        camera: camera('a'),
        verdict: USUAL,
        complete: false,
        at: arrival(T0 + 61_000, 61_000),
    });
    assert_eq!(
        got(&out),
        [(5, Change::Updated, USUAL), (6, Change::Updated, PENDING)]
    );
    assert_eq!(out[1].event.sources().bits(), bit(A) | bit(B));
}

// --------------------------------------------------- the start of the next event after a clock step

const DAY: i64 = 86_400_000;

/// Every input that can be the first one after the maximum, on camera `a`, at `at`.
fn every_input(at: Arrival) -> Vec<EngineInput> {
    let (wall_off, mono) = (at.wall.as_i64() - T0, at.mono.as_millis());
    vec![
        engine_input(In::Tick, wall_off, mono),
        engine_input(act(A), wall_off, mono),
        engine_input(ina(A), wall_off, mono),
        engine_input(lost(A), wall_off, mono),
        engine_input(In::Shutdown, wall_off, mono),
        EngineInput::Analysis {
            camera: camera('a'),
            at,
        },
        EngineInput::Judged {
            id: id(1),
            camera: camera('a'),
            verdict: REAL,
            complete: false,
            at,
        },
    ]
}

/// The clock steps while event 1 is open. Whatever input comes first after its maximum, and however
/// late, event 2 starts at the instant of the close on the clock of that input, in both directions.
#[test]
fn a_clock_step_heals_with_the_event_that_follows() {
    for step in [-DAY, -1, 0, 1, DAY] {
        for late in [0u32, 1, 250, 3_000] {
            let mono = 60_000 + u64::from(late);
            let wall = T0 + 60_000 + i64::from(late) + step;
            for input in every_input(arrival(wall, mono)) {
                let mut r = endless(USUAL);
                let out = r.step(input.clone());
                let (old, new) = (&out[0].event, &out[1].event);
                assert_eq!((old.id(), out[0].change), (id(1), Change::Closed));
                assert_eq!((new.id(), out[1].change), (id(2), Change::Opened));
                assert_eq!(old.ended_at().unwrap().as_i64(), T0 + 60_000, "old clock");
                assert_eq!(
                    new.started_at().as_i64(),
                    T0 + 60_000 + step,
                    "{step} {late} {input:?}"
                );
            }
        }
    }
}

/// Motion that never stops: the step of a day reaches only the event that was open.
#[test]
fn only_the_open_event_keeps_the_old_clock_in_endless_motion() {
    for step in [-DAY, DAY] {
        let mut r = Run::with(policy(1000, 60_000, 10));
        let mut starts = Vec::new();
        for s in 0..300u32 {
            let mono = u64::from(s) * 1000;
            let wall = T0 + i64::from(s) * 1000 + if s < 90 { 0 } else { step };
            let at = arrival(wall, mono);
            let mut out = r.step(EngineInput::Analysis {
                camera: camera('a'),
                at,
            });
            out.extend(r.step(engine_input(act(A), wall - T0, mono)));
            for t in out.iter().filter(|t| t.change == Change::Opened) {
                starts.push(t.event.started_at().as_i64() - T0);
                r.step(EngineInput::Judged {
                    id: t.event.id(),
                    camera: camera('a'),
                    verdict: USUAL,
                    complete: false,
                    at,
                });
            }
        }
        let healed = [120_000 + step, 180_000 + step, 240_000 + step];
        assert_eq!(starts[..2], [0, 60_000]);
        assert_eq!(starts[2..], healed);
    }
}

/// An event that waits for its token keeps the healed start, whatever the clock does while it waits.
#[test]
fn a_waiting_event_that_follows_has_the_healed_start() {
    let mut r = endless(USUAL);
    let kinds = r.0.keys.get_mut(&camera('a')).unwrap();
    let k = kinds.get_mut(&MOTION).unwrap();
    while k.take(59_000) {}
    let out = r.step(engine_input(In::Tick, 60_250 + DAY, 60_250));
    assert_eq!(got(&out), closed(1, USUAL));
    r.frame(64_000);
    r.frame(68_000);
    let out = r.step(engine_input(In::Tick, 70_000 - DAY, 70_000));
    assert_eq!(got(&out), opened(2, PENDING));
    assert_eq!(out[0].event.started_at().as_i64(), T0 + 60_000 + DAY);
}

#[test]
fn the_start_of_the_next_event_saturates_at_the_smallest_time() {
    for (above, want) in [(249, 0), (250, 0), (251, 1)] {
        let mut r = endless(USUAL);
        let min = UnixMs::MIN.as_i64();
        let out = r.step(EngineInput::Tick(arrival(min + above, 60_250)));
        assert_eq!(out[1].event.started_at().as_i64(), min + want);
    }
}

/// A clock that shows a time outside 2000 to 2099 is clamped. The next event then starts at the stored
/// end of the old one, whichever input closes that and however late; one ms beside the clamp it is a
/// time like any other.
#[test]
fn with_a_broken_clock_the_next_event_starts_at_the_stored_end_of_the_old_one() {
    let (min, max) = (UnixMs::MIN.as_i64(), UnixMs::MAX.as_i64());
    let end = T0 + 60_000;
    for late in [0u32, 1, 250, 3_000] {
        let before = |wall: i64| (wall - i64::from(late)).max(min);
        for (wall, want) in [
            (min, end),
            (max, end),
            (min + 1, before(min + 1)),
            (max - 1, before(max - 1)),
        ] {
            for input in every_input(arrival(wall, 60_000 + u64::from(late))) {
                let mut r = endless(USUAL);
                let out = r.step(input.clone());
                assert_eq!(out[1].change, Change::Opened);
                let start = out[1].event.started_at().as_i64();
                assert_eq!(start, want, "{late} {input:?}");
            }
        }
    }
}

// ------------------------------------------------------------------------------------- the stop

#[test]
fn a_stop_shows_every_held_event_and_ends_the_analysis() {
    let mut r = Run::with(policy(0, 600_000, 10));
    r.frame(0);
    for (n, v) in [(1, USUAL), (2, REAL), (3, LIGHT)] {
        r.on(n);
        r.judge(n, v, n);
        r.off(n);
    }
    r.on(4); // closes pending
    r.off(4);
    r.on(5); // open
    r.judge(5, STREAK, 5);
    let out = r.step(engine_input(In::Shutdown, 900, 6));
    assert_eq!(
        got(&out),
        [
            (1, Change::Updated, NONE),
            (3, Change::Updated, NONE),
            (4, Change::Updated, NONE),
            (5, Change::Closed, NONE),
        ]
    );
    for t in &out {
        assert_eq!(
            t.event.updated_at().as_i64(),
            T0 + 900,
            "the time of the stop"
        );
    }
    assert_eq!(r.0.scheduled(), 0);
    assert_eq!(r.0.counters().kept_evicted, 0);
    r.judge(5, REAL, 7);
    r.judge(1, REAL, 7);
    assert_eq!(r.ignored(), (2, 0, 0), "nothing is held after a stop");
    assert_eq!(r.on(8), opened(6, NONE), "the lease ended with it");
}

// ---------------------------------------------------------------------------------- the bounds

#[test]
fn the_analysis_of_a_new_camera_counts_against_the_key_cap() {
    let mut r = Run::new();
    let cam = |n: usize| CameraId::new(&format!("cam-{n}")).unwrap();
    let analysis = |n: usize| EngineInput::Analysis {
        camera: cam(n),
        at: arrival(T0, 0),
    };
    for n in 0..MAX_ENGINE_KEYS {
        r.step(analysis(n));
    }
    assert_eq!(r.0.key_count(), MAX_ENGINE_KEYS);
    assert_eq!(r.0.counters().dropped_keys, 0);
    r.step(analysis(MAX_ENGINE_KEYS));
    assert_eq!(r.0.key_count(), MAX_ENGINE_KEYS);
    assert_eq!(r.0.counters().dropped_keys, 1);
    r.step(analysis(0));
    assert_eq!(r.0.counters().dropped_keys, 1, "a known one is not dropped");
}

#[test]
fn the_ends_of_the_clocks_do_not_break_the_timers() {
    let mut r = Run::new();
    let end = |wall: i64, mono: u64| arrival(wall, mono);
    let max = UnixMs::MAX.as_i64();
    r.step(EngineInput::Analysis {
        camera: camera('a'),
        at: end(max, u64::MAX - 1),
    });
    let mut sig = |state, mono| {
        r.step(EngineInput::Signal(RawSignal::new(
            camera('a'),
            MOTION,
            source(A),
            state,
            end(max, mono),
        )))
    };
    assert_eq!(
        got(&sig(SignalState::Active, u64::MAX - 1)),
        opened(1, PENDING)
    );
    let out = sig(SignalState::Active, u64::MAX);
    assert_eq!(got(&out).first(), updated(1, NONE).first());
    assert_eq!(out.first().unwrap().event.updated_at(), UnixMs::MAX);
}
