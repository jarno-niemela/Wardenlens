//! An event that would be filtered, but the user does not want filtering (ADR 0017 section 12): it is
//! shown, and at `max_open` it leaves its sources free as a filtered one does.

use super::harness::*;
use super::*;
use crate::events::{Change, FilterReason};

const NONE: Verdict = Verdict::None;
const PENDING: Verdict = Verdict::Pending;
const REAL: Verdict = Verdict::Real;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

type Got = Vec<(u64, Change, Verdict)>;

/// What a judge says: a verdict, or `None` for the switch.
type Word = Option<Verdict>;

/// An engine with a hold of 0 and `max_open` 60 s.
struct Run(Engine);

impl Run {
    /// Motion since 0 that never stops, with a frame every second before `last` and one then.
    fn endless(word: Word, last: u64) -> Self {
        let mut run = Self(engine(policy(0, 60_000, 10)));
        run.frame(0);
        run.feed(act(A), 0);
        run.says(1, word, 0);
        run.frames(1000, last);
        run
    }
    fn frames(&mut self, from: u64, last: u64) {
        let mut at = from;
        while at < last {
            self.frame(at);
            at = at.saturating_add(1000);
        }
        self.frame(last);
    }
    fn step(&mut self, input: EngineInput) -> Got {
        let mut out = Vec::new();
        self.0.step(input, &mut out);
        out.iter()
            .map(|t| (t.event.id().get(), t.change, t.event.verdict()))
            .collect()
    }
    fn feed(&mut self, input: In, mono: u64) -> Got {
        self.step(engine_input(input, i64::try_from(mono).unwrap(), mono))
    }
    fn tick(&mut self, mono: u64) -> Got {
        self.feed(In::Tick, mono)
    }
    fn frame(&mut self, mono: u64) -> Got {
        let camera = camera('a');
        let at = at_mono(mono);
        self.step(EngineInput::Analysis { camera, at })
    }
    fn says(&mut self, id: u64, word: Word, mono: u64) -> Got {
        let (id, camera, at) = (EventId::new(id).unwrap(), camera('a'), at_mono(mono));
        self.step(match word {
            Some(verdict) => EngineInput::Judged {
                id,
                camera,
                verdict,
                complete: false,
                at,
            },
            None => EngineInput::FilterOff { id, camera, at },
        })
    }
    fn latched(&self) -> usize {
        self.0.latched().count()
    }
}

fn at_mono(mono: u64) -> Arrival {
    arrival(T0.saturating_add_unsigned(mono), mono)
}

const CLOSED: (u64, Change, Verdict) = (1, Change::Closed, NONE);
const NEXT: (u64, Change, Verdict) = (2, Change::Opened, PENDING);

#[test]
fn it_is_shown_at_once_and_followed_by_a_new_event_at_its_maximum() {
    let mut run = Run(engine(policy(0, 60_000, 10)));
    run.frame(0);
    run.feed(act(A), 0);
    assert_eq!(run.says(1, None, 10), [(1, Change::Updated, NONE)]);
    assert_eq!(run.says(1, None, 20), [], "the same again");
    let mut run = Run::endless(None, 59_000);
    assert_eq!(run.tick(59_999), []);
    assert_eq!(run.tick(60_000), [CLOSED, NEXT]);
    assert_eq!((run.latched(), run.0.counters().latches_set), (0, 0));
    // An event that was hidden before is no different.
    let mut run = Run::endless(Some(USUAL), 59_000);
    assert_eq!(run.says(1, None, 59_000), [(1, Change::Updated, NONE)]);
    assert_eq!(run.tick(60_000), [CLOSED, NEXT]);
}

/// The same word again changes nothing, neither while the event is open nor after its close.
#[test]
fn said_again_it_still_silences_nobody() {
    let mut run = Run::endless(None, 59_000);
    assert_eq!(run.says(1, None, 59_000), []);
    assert_eq!(run.says(1, None, 59_100), []);
    assert_eq!(run.tick(60_000), [CLOSED, NEXT]);
    assert_eq!(run.latched(), 0);
    // After a doubt it is too late for it.
    let mut run = Run::endless(None, 59_000);
    run.says(1, Some(NONE), 59_000);
    run.says(1, None, 59_100);
    assert_eq!(run.tick(60_000), [CLOSED]);
    assert_eq!(run.latched(), 1);
    // So it is after a lost lease.
    let mut run = Run::endless(None, 20_000);
    run.tick(25_000);
    run.frames(26_000, 59_000);
    assert_eq!(run.says(1, None, 59_000), []);
    assert_eq!(run.tick(60_000), [CLOSED]);
}

/// Each other word that follows: the event silences its source as before.
#[test]
fn a_later_word_takes_it_back() {
    for word in [NONE, REAL] {
        let mut run = Run::endless(None, 59_000);
        run.says(1, Some(word), 59_100);
        assert_eq!(run.tick(60_000), [(1, Change::Closed, word)]);
        assert_eq!(run.latched(), 1, "{word:?}");
    }
}

#[test]
fn it_needs_a_verdict_that_can_still_be_given() {
    // The event was in doubt, or real, before.
    for word in [NONE, REAL] {
        let mut run = Run::endless(Some(word), 59_000);
        assert_eq!(run.says(1, None, 59_100), []);
        assert_eq!(run.tick(60_000).len(), 1);
        assert_eq!(run.latched(), 1, "{word:?}");
    }
    // Its deadline has passed.
    let mut run = Run::endless(Some(PENDING), 59_000);
    run = {
        run.says(1, None, 59_100);
        run
    };
    assert_eq!(run.tick(60_000), [CLOSED]);
}

#[test]
fn a_lost_lease_takes_it_back_for_good() {
    let mut run = Run::endless(None, 20_000);
    assert_eq!(run.tick(24_999), []);
    assert!(run.0.scheduled() > 0);
    assert_eq!(run.tick(25_000), [], "it is shown already");
    run.frames(26_000, 59_000);
    assert_eq!(run.tick(60_000), [CLOSED]);
    assert_eq!(run.latched(), 1);
    // One moment less, and the lease was never lost.
    let mut run = Run::endless(None, 20_000);
    run.tick(24_999);
    run.frames(24_999, 59_000);
    assert_eq!(run.tick(60_000), [CLOSED, NEXT]);
}

#[test]
fn it_needs_a_frame_of_the_last_2_s_at_the_close() {
    for (last, expected) in [(57_999, 1), (58_000, 2)] {
        let mut run = Run::endless(None, last);
        assert_eq!(run.tick(60_000).len(), expected, "{last}");
        assert_eq!(run.latched(), 2 - expected);
    }
}

/// Event 5 waited for its token until 40,000 and still pends at its maximum.
fn pending_at_the_maximum(last: u64) -> Run {
    let mut run = Run(engine(policy(0, 60_000, 1)));
    for t in 0..4 {
        run.feed(act(A), t);
        run.feed(ina(A), t);
    }
    run.feed(act(A), 4);
    run.frames(1000, 40_000);
    run.says(5, Some(PENDING), 40_001);
    run.frames(41_000, last);
    assert_eq!(run.tick(60_004), [(5, Change::Closed, PENDING)]);
    assert_eq!(run.latched(), 1);
    run
}

#[test]
fn said_after_the_close_it_releases_the_source_if_a_frame_was_fresh() {
    let shown = (5, Change::Updated, NONE);
    let mut run = pending_at_the_maximum(60_000);
    let got = run.says(5, None, 61_000);
    assert_eq!(got, [shown, (6, Change::Opened, PENDING)]);
    assert_eq!(run.latched(), 0);
    let mut run = pending_at_the_maximum(58_000);
    assert_eq!(run.says(5, None, 61_000), [shown], "shown all the same");
    assert_eq!(run.latched(), 1);
    // Doubt as before releases nothing.
    let mut run = pending_at_the_maximum(60_000);
    assert_eq!(run.says(5, Some(NONE), 61_000), [shown]);
    assert_eq!(run.latched(), 1);
}

#[test]
fn for_an_event_the_engine_does_not_hold_it_is_counted_and_dropped() {
    let mut run = Run::endless(None, 1000);
    assert_eq!(run.says(9, None, 1000), []);
    assert_eq!(run.0.counters().verdicts_unknown_event, 1);
}
