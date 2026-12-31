//! Complete evidence (ADR 0019 section 4): an event that only the analysis reported stays filtered when
//! video is lost. Every limit from both sides, every order of what can come between the word of the
//! judge and the end, and every other event as before.

use super::harness::*;
use super::*;
use crate::events::{Change, FilterReason};

const NONE: Verdict = Verdict::None;
const PENDING: Verdict = Verdict::Pending;
const REAL: Verdict = Verdict::Real;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const LIGHT: Verdict = Verdict::Filtered(FilterReason::LightChange);
const OURS: u8 = ANALYSIS;

/// `(id, change, verdict)`.
type Got = (u64, Change, Verdict);

/// An engine on camera `a` with a hold of 1 s; every call returns what its step emitted.
struct Run(Engine);

impl Run {
    fn step(&mut self, input: EngineInput) -> Vec<Got> {
        let mut out = Vec::new();
        self.0.step(input, &mut out);
        assert_eq!(self.0.counters().invalid_transitions, 0);
        out.iter()
            .map(|t| (t.event.id().get(), t.change, t.event.verdict()))
            .collect()
    }
    fn feed(&mut self, input: In, mono: u64) -> Vec<Got> {
        self.step(engine_input(input, i64::try_from(mono).unwrap(), mono))
    }
    fn tick(&mut self, mono: u64) -> Vec<Got> {
        self.feed(In::Tick, mono)
    }
    fn frame(&mut self, mono: u64) -> Vec<Got> {
        self.step(EngineInput::Analysis {
            camera: camera('a'),
            at: arrival(T0 + i64::try_from(mono).unwrap(), mono),
        })
    }
    fn video(&mut self, mono: u64) -> Vec<Got> {
        self.step(EngineInput::VideoArrives {
            camera: camera('a'),
            at: arrival(T0 + i64::try_from(mono).unwrap(), mono),
        })
    }
    fn no_judge(&mut self, mono: u64) -> Vec<Got> {
        self.step(EngineInput::JudgeEnded {
            camera: camera('a'),
            at: arrival(T0 + i64::try_from(mono).unwrap(), mono),
        })
    }
    fn judge(&mut self, n: u64, verdict: Verdict, complete: bool, mono: u64) -> Vec<Got> {
        self.step(EngineInput::Judged {
            id: EventId::new(n).unwrap(),
            camera: camera('a'),
            verdict,
            complete,
            at: arrival(T0 + i64::try_from(mono).unwrap(), mono),
        })
    }
    /// Event 1 of `sources` since 0, filtered at 50; the last frame is at 100.
    fn filtered(sources: &[u8]) -> Self {
        Self::filtered_with(policy(1000, 60_000, 10), sources)
    }
    fn filtered_with(p: EnginePolicy, sources: &[u8]) -> Self {
        let mut r = Self(engine(p));
        r.frame(0);
        for source in sources {
            r.feed(act(*source), 0);
        }
        assert_eq!(r.judge(1, USUAL, false, 50), updated(1, USUAL));
        r.frame(100);
        r
    }
    /// The same, and the judge has said at 2,000 that its evidence is complete.
    fn complete() -> Self {
        let mut r = Self::filtered(&[OURS]);
        assert_eq!(r.judge(1, USUAL, true, 2_000), []);
        r
    }
}

fn updated(n: u64, v: Verdict) -> Vec<Got> {
    vec![(n, Change::Updated, v)]
}
fn closed(n: u64, v: Verdict) -> Vec<Got> {
    vec![(n, Change::Closed, v)]
}

/// The one thing that counts is that no camera reported the event: every set of sources.
#[test]
fn only_an_event_of_the_analysis_alone_stays_filtered_at_the_end_of_the_lease() {
    for bits in 1..16u8 {
        let sources: Vec<u8> = (0..4).filter(|s| bits & bit(*s) != 0).collect();
        for complete in [false, true] {
            let mut r = Run::filtered(&sources);
            assert_eq!(r.judge(1, USUAL, complete, 2_000), []);
            assert_eq!(r.tick(5_099), []);
            let stays = complete && bits == 8;
            let want = if stays { vec![] } else { updated(1, NONE) };
            assert_eq!(r.tick(5_100), want, "sources {bits}, {complete}");
            assert_eq!(r.tick(50_000), []);
            assert_eq!(r.0.counters().verdicts_refused, 0);
        }
    }
}

/// `complete` before the close, after it, and not at all; the newest frame 2 s old and older.
#[test]
fn an_event_with_complete_evidence_closes_as_filtered_without_a_fresh_frame() {
    for (at, fresh) in [
        (2_100, true),
        (2_101, false),
        (4_000, false),
        (5_100, false),
        (40_000, false),
    ] {
        for (sources, complete) in [
            (&[OURS][..], true),
            (&[OURS], false),
            (&[A], true),
            (&[OURS, A], true),
        ] {
            let mut r = Run::filtered(sources);
            r.judge(1, USUAL, complete, 2_000);
            let last = sources.last().copied().unwrap();
            for source in sources.iter().filter(|s| **s != last) {
                assert_eq!(r.feed(lost(*source), 2_050), []);
            }
            let got = r.feed(lost(last), at);
            let stays = complete && *sources == [OURS];
            let want = if fresh || stays { USUAL } else { NONE };
            let ctx = format!("{sources:?} {complete} at {at}");
            assert_eq!(
                got.last(),
                Some(&(
                    1,
                    Change::Closed,
                    if at < 5_100 || stays { want } else { NONE }
                )),
                "{ctx}"
            );
            // What closed with a fresh frame still waits for the end of the lease.
            let later = if fresh && !stays {
                updated(1, NONE)
            } else {
                vec![]
            };
            assert_eq!(r.tick(90_000), later, "{ctx}");
        }
    }
}

#[test]
fn every_way_to_close_keeps_complete_evidence() {
    // the hold: the source stopped just before the loss
    let mut r = Run::filtered_with(policy(4_000, 60_000, 10), &[OURS]);
    r.feed(ina(OURS), 150);
    r.judge(1, USUAL, true, 2_000);
    assert_eq!(r.tick(4_150), closed(1, USUAL));
    assert_eq!(r.tick(50_000), []);
    // the maximum: the source is not latched, and nobody watches the event that follows
    let mut r = Run::complete();
    let next = (2, Change::Opened, NONE);
    assert_eq!(r.tick(60_000), [(1, Change::Closed, USUAL), next]);
    assert_eq!(r.0.latched().count(), 0);
}

/// The loss reaches the engine first, while the last frame is fresh.
#[test]
fn complete_evidence_counts_after_the_close_too() {
    for (complete, want) in [(true, vec![]), (false, updated(1, NONE))] {
        let mut r = Run::filtered(&[OURS]);
        assert_eq!(r.feed(lost(OURS), 2_000), closed(1, USUAL));
        assert_eq!(r.judge(1, USUAL, complete, 2_001), []);
        assert_eq!(r.tick(50_000), want);
    }
    // but not after a close without a fresh frame: that is `none` for good
    let mut r = Run::filtered(&[OURS]);
    assert_eq!(r.feed(lost(OURS), 2_101), closed(1, NONE));
    assert_eq!(r.judge(1, USUAL, true, 2_102), []);
    assert_eq!(r.0.counters().verdicts_refused, 1);
}

#[test]
fn complete_evidence_that_comes_when_the_lease_is_over_is_too_late() {
    for (at, want) in [(5_099, vec![]), (5_100, updated(1, NONE))] {
        let mut r = Run::filtered(&[OURS]);
        assert_eq!(r.judge(1, USUAL, true, at), want, "{at}");
        assert_eq!(r.tick(20_000), []);
        assert_eq!(r.0.counters().verdicts_refused, u64::from(at == 5_100));
    }
}

#[test]
fn saying_it_twice_changes_nothing() {
    for closes in [false, true] {
        let mut r = Run::complete();
        if closes {
            assert_eq!(r.feed(lost(OURS), 6_000), closed(1, USUAL));
        }
        assert_eq!(r.judge(1, USUAL, true, 7_000), []);
        assert_eq!(r.tick(30_000), []);
        assert_eq!(r.0.counters().verdicts_refused, 0, "closed {closes}");
    }
}

/// The video is back: from now on it is an event like any other.
#[test]
fn the_next_lease_ends_complete_evidence() {
    for (closes, frame) in [
        (false, 3_000),
        (false, 20_000),
        (true, 3_000),
        (true, 20_000),
    ] {
        let mut r = Run::complete();
        if closes {
            assert_eq!(r.feed(lost(OURS), 2_500), closed(1, USUAL));
        }
        assert_eq!(r.frame(frame), [], "it is still filtered");
        assert_eq!(r.tick(frame + 4_999), []);
        let ctx = format!("closed {closes}, frame at {frame}");
        assert_eq!(r.tick(frame + 5_000), updated(1, NONE), "{ctx}");
        // Only a new word of the judge would have kept it.
        let mut r = Run::complete();
        if closes {
            r.feed(lost(OURS), 2_500);
        }
        r.frame(frame);
        assert_eq!(r.judge(1, USUAL, true, frame + 2_000), []);
        assert_eq!(r.tick(frame + 30_000), [], "{ctx}");
    }
}

/// A frame that is read so late that its lease is over: the event is shown at once, at that time.
#[test]
fn a_lease_that_is_over_when_it_comes_shows_the_event() {
    for (frame, want) in [
        (15_001, vec![]),
        (15_000, updated(1, NONE)),
        (50, updated(1, NONE)),
    ] {
        let mut r = Run::complete();
        assert_eq!(r.tick(20_000), []);
        assert_eq!(r.frame(frame), want, "{frame}");
    }
    let mut r = Run::complete();
    r.tick(20_000);
    let mut out = Vec::new();
    let at = arrival(T0 + 9_000, 9_000);
    let camera = camera('a');
    r.0.step(EngineInput::Analysis { camera, at }, &mut out);
    assert_eq!(out[0].event.updated_at().as_i64(), T0 + 20_000);
}

/// The camera reports as well: it speaks of the time after the last frame.
#[test]
fn a_source_that_joins_ends_complete_evidence() {
    // before the end of the lease, which then shows the event as ever
    let mut r = Run::complete();
    assert_eq!(r.feed(act(A), 4_000), updated(1, USUAL));
    assert_eq!(r.tick(5_100), updated(1, NONE));
    // after it: at once, and in one message
    for at in [5_099, 5_100, 9_000] {
        let mut r = Run::complete();
        let want = if at < 5_100 { USUAL } else { NONE };
        assert_eq!(r.feed(act(A), at), updated(1, want), "{at}");
        // The word of the judge does not bring it back.
        r.tick(9_000);
        assert_eq!(r.judge(1, USUAL, true, 9_001), []);
        assert_eq!(r.feed(lost(A), 9_002), []);
        assert_eq!(r.feed(lost(OURS), 9_003), closed(1, NONE));
    }
    // the same source again is no news
    let mut r = Run::complete();
    assert_eq!(r.feed(act(OURS), 9_000), []);
    assert_eq!(r.tick(9_001), []);
}

/// The last word of the judge counts.
#[test]
fn every_other_word_of_the_judge_ends_complete_evidence() {
    for (word, before, after) in [
        (USUAL, vec![], updated(1, NONE)),
        (LIGHT, vec![], updated(1, NONE)), // refused, but a contradiction
        (PENDING, vec![], updated(1, NONE)),
        (NONE, updated(1, NONE), updated(1, NONE)),
        (REAL, updated(1, REAL), updated(1, REAL)),
    ] {
        for closes in [false, true] {
            let run = || {
                let mut r = Run::complete();
                if closes {
                    r.feed(lost(OURS), 2_050);
                }
                r
            };
            let mut r = run();
            assert_eq!(r.judge(1, word, false, 3_000), before, "{word:?}");
            let left = if before.is_empty() { &after[..] } else { &[] };
            assert_eq!(r.tick(5_100), left, "{word:?}, closed {closes}");
            // and at once when the lease is over
            let mut r = run();
            assert_eq!(r.judge(1, word, false, 6_000), after, "{word:?}");
        }
    }
    // A contradiction is no complete evidence even if it says so, also after a close without a fresh
    // frame.
    for at in [1_500, 2_050, 2_500] {
        let mut r = Run::complete();
        if at > 2_000 {
            r.feed(lost(OURS), at);
        }
        r.judge(1, LIGHT, true, 3_000);
        assert_eq!(r.tick(5_100), updated(1, NONE), "{at}");
    }
}

#[test]
fn pending_never_outlives_the_lease() {
    for closes in [false, true] {
        let mut r = Run(engine(policy(1000, 60_000, 10)));
        r.frame(0);
        r.feed(act(OURS), 0);
        r.frame(100);
        assert_eq!(r.judge(1, PENDING, true, 2_000), []);
        if closes {
            assert_eq!(r.feed(lost(OURS), 2_500), closed(1, PENDING));
        }
        assert_eq!(r.tick(5_100), updated(1, NONE), "closed {closes}");
    }
    // It may still become filtered with complete evidence before that.
    let mut r = Run(engine(policy(1000, 60_000, 10)));
    r.frame(0);
    r.feed(act(OURS), 0);
    assert_eq!(r.judge(1, USUAL, true, 2_000), updated(1, USUAL));
    assert_eq!(r.tick(50_000), []);
}

/// Each event has its own evidence.
#[test]
fn complete_evidence_is_of_one_event_only() {
    for (id, stays) in [(1, false), (2, true)] {
        let mut r = Run::filtered(&[OURS]);
        assert_eq!(r.feed(lost(OURS), 200), closed(1, USUAL));
        r.feed(act(OURS), 300);
        assert_eq!(r.judge(2, USUAL, false, 400), updated(2, USUAL));
        assert_eq!(r.judge(id, USUAL, true, 2_000), []);
        assert_eq!(r.tick(5_100), updated(3 - id, NONE), "complete {id}");
        assert_eq!(r.tick(5_101), []);
        assert_eq!(
            r.feed(lost(OURS), 6_000),
            closed(2, if stays { USUAL } else { NONE })
        );
    }
    // An event that opens later begins without it.
    let mut r = Run::complete();
    assert_eq!(r.feed(lost(OURS), 2_500), closed(1, USUAL));
    assert_eq!(r.feed(act(OURS), 2_600), [(2, Change::Opened, PENDING)]);
    assert_eq!(r.judge(2, USUAL, false, 2_700), updated(2, USUAL));
    assert_eq!(r.tick(5_100), updated(2, NONE));
}

/// `real` comes through at any time while the event is kept.
#[test]
fn an_event_with_complete_evidence_can_still_become_real() {
    for at in [3_000, 35_999, 36_000] {
        let mut r = Run::complete();
        assert_eq!(r.feed(lost(OURS), 6_000), closed(1, USUAL));
        let want = if at < 36_000 {
            updated(1, REAL)
        } else {
            vec![]
        };
        assert_eq!(r.judge(1, REAL, false, at.max(6_000)), want, "{at}");
    }
}

/// A stop is no lost video: what was recorded up to it may not have been seen.
#[test]
fn a_stop_shows_an_event_with_complete_evidence() {
    let mut r = Run::complete();
    assert_eq!(r.feed(In::Shutdown, 2_001), closed(1, NONE));
    let mut r = Run::complete();
    r.feed(lost(OURS), 6_000);
    assert_eq!(r.feed(In::Shutdown, 6_001), updated(1, NONE));
}

#[test]
fn an_event_with_complete_evidence_needs_no_timer() {
    let mut r = Run::complete();
    let end = |r: &Run| r.0.deadlines.first().map(|d| d.0);
    assert_eq!(end(&r), Some(60_000), "only its maximum");
    r.feed(lost(OURS), 2_500);
    assert_eq!(r.0.scheduled(), 0);
    r.frame(3_000);
    assert_eq!(end(&r), Some(8_000));
}

/// One warm-up of 5 s fits in, a second one does not.
#[test]
fn video_that_nobody_judges_for_10_s_ends_complete_evidence() {
    for closes in [false, true] {
        let run = || {
            let mut r = Run::complete();
            if closes {
                assert_eq!(r.feed(lost(OURS), 2_500), closed(1, USUAL));
            }
            assert_eq!(r.video(8_000), []);
            // Only the first sign counts: the video may come and go.
            assert_eq!(r.video(15_000), []);
            r
        };
        let mut r = run();
        assert_eq!(r.tick(17_999), []);
        assert_eq!(r.tick(18_000), updated(1, NONE), "closed {closes}");
        assert_eq!(r.tick(50_000), []);
        // A judged frame in time: from then on its lease counts.
        let mut r = run();
        assert_eq!(r.frame(17_999), []);
        assert_eq!(r.tick(22_998), []);
        assert_eq!(r.tick(22_999), updated(1, NONE));
        // The word of the judge does not put it off, and is worth nothing when the time is over.
        let mut r = run();
        assert_eq!(r.judge(1, USUAL, true, 17_000), []);
        assert_eq!(r.tick(18_000), updated(1, NONE));
        // The next loss begins anew.
        let mut r = run();
        r.frame(17_000);
        assert_eq!(r.judge(1, USUAL, true, 19_000), []);
        assert_eq!(r.tick(30_000), []);
    }
}

/// The time of the change is the end of the limit, whenever somebody looks.
#[test]
fn a_late_look_changes_nothing_about_the_limit() {
    let mut r = Run::complete();
    r.video(8_000);
    let mut out = Vec::new();
    r.0.step(engine_input(In::Tick, 40_000, 40_000), &mut out);
    assert_eq!(out[0].event.updated_at().as_i64(), T0 + 18_000);
}

/// It was heard before the judge said its word, which happens when both are under way.
#[test]
fn video_counts_from_before_the_word_of_the_judge_too() {
    let mut r = Run::filtered(&[OURS]);
    assert_eq!(r.video(1_900), []);
    assert_eq!(r.judge(1, USUAL, true, 2_000), []);
    assert_eq!(r.tick(11_899), []);
    assert_eq!(r.tick(11_900), updated(1, NONE));
    // Without a word it is an event as ever, also when the limit is over before the word.
    let mut r = Run::filtered(&[OURS]);
    r.video(200);
    assert_eq!(r.tick(5_100), updated(1, NONE));
}

/// Then nobody can say that it is complete, or judge what comes.
#[test]
fn the_end_of_the_judge_ends_complete_evidence() {
    for closes in [false, true] {
        for (at, before, after) in [
            (5_099, vec![], updated(1, NONE)),
            (5_100, updated(1, NONE), vec![]),
        ] {
            let mut r = Run::complete();
            if closes {
                r.feed(lost(OURS), 2_500);
            }
            assert_eq!(r.no_judge(at), before, "{at}, closed {closes}");
            assert_eq!(r.tick(5_100), after, "{at}, closed {closes}");
            assert_eq!(r.no_judge(6_000), []);
        }
    }
}

/// Neither of the two says anything about an event that is watched, or about another camera.
#[test]
fn other_events_do_not_change_by_it() {
    let other = |n: u64, at: Arrival| {
        let camera = camera('b');
        match n {
            0 => EngineInput::VideoArrives { camera, at },
            _ => EngineInput::JudgeEnded { camera, at },
        }
    };
    let mut r = Run::complete();
    for n in 0..2 {
        assert_eq!(r.step(other(n, arrival(T0 + 6_000, 6_000))), []);
    }
    assert_eq!(r.tick(50_000), []);
    assert_eq!(r.0.key_count(), 1, "no key is made for it");
    let mut r = Run::filtered(&[A]);
    assert_eq!(r.video(200), []);
    assert_eq!(r.no_judge(300), []);
    for at in (1_000..40_000).step_by(1_000) {
        assert_eq!(r.frame(at), []);
    }
}
