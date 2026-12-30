//! A user says that an event is no false alarm (ticket #841, ADR 0017 sections 6 to 8): the engine's part. Whatever comes
//! after his word, the event stays real. Synthetic ids and cameras, times by hand.

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers with small bounded values"
)]

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Arrival, Change, EndReason, Engine, EngineInput, EnginePolicy, Event, EventEnd, EventId,
    EventKind, EventParts, EventSource, EventSources, FilterReason, RawSignal, Review, SignalState,
    Transition, Verdict,
};
use wardenlens_core::time::{DurationMs, MonoMs, UnixMs};

const T0: i64 = 1_700_000_000_000;
const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);
const MOTION: EventKind = EventKind::Motion;

fn cam(name: &str) -> CameraId {
    CameraId::new(name).unwrap()
}

fn id(n: u64) -> EventId {
    EventId::new(n).unwrap()
}

fn at(ms: u64) -> Arrival {
    Arrival {
        wall: UnixMs::new(T0 + i64::try_from(ms).unwrap()).unwrap(),
        mono: MonoMs::from_millis(ms),
    }
}

/// `(id, change, verdict)`.
type Got = (u64, Change, Verdict);

/// An engine that closes a motion with its stop and opens at most for 60 s.
struct Run(Engine);

impl Run {
    fn new() -> Self {
        let policy =
            EnginePolicy::new(DurationMs::from_secs(0), DurationMs::from_secs(60)).unwrap();
        Self(Engine::new(policy, id(1)))
    }

    fn step(&mut self, input: EngineInput) -> Vec<Got> {
        let mut out = Vec::new();
        self.0.step(input, &mut out);
        got(&out)
    }

    fn signal(&mut self, camera: &str, kind: EventKind, state: SignalState, ms: u64) -> Vec<Got> {
        let signal = RawSignal::new(cam(camera), kind, EventSource::Onvif, state, at(ms));
        self.step(EngineInput::Signal(signal))
    }

    fn on(&mut self, ms: u64) -> Vec<Got> {
        self.signal("a", MOTION, SignalState::Active, ms)
    }

    fn off(&mut self, ms: u64) -> Vec<Got> {
        self.signal("a", MOTION, SignalState::Inactive, ms)
    }

    fn frame(&mut self, ms: u64) -> Vec<Got> {
        let (camera, at) = (cam("a"), at(ms));
        self.step(EngineInput::Analysis { camera, at })
    }

    fn judge(&mut self, n: u64, verdict: Verdict, ms: u64) -> Vec<Got> {
        let (id, camera, at) = (id(n), cam("a"), at(ms));
        self.step(EngineInput::Judged {
            id,
            camera,
            verdict,
            at,
        })
    }

    fn click(&mut self, n: u64, ms: u64) -> (Review, Vec<Got>) {
        let mut out = Vec::new();
        let review = self.0.make_real(id(n), at(ms), &mut out);
        (review, got(&out))
    }

    /// Event 1 of camera a, filtered, with the newest frame at 1,000; closed at 1,000 unless `open`.
    fn filtered(open: bool) -> Self {
        let mut r = Self::new();
        r.frame(0);
        r.on(0);
        assert_eq!(r.judge(1, USUAL, 500), [(1, Change::Updated, USUAL)]);
        r.frame(1_000);
        if !open {
            assert_eq!(r.off(1_000), [(1, Change::Closed, USUAL)]);
        }
        r
    }
}

fn got(out: &[Transition]) -> Vec<Got> {
    out.iter()
        .map(|t| (t.event.id().get(), t.change, t.event.verdict()))
        .collect()
}

const REAL_1: Got = (1, Change::Updated, Verdict::Real);

#[test]
fn a_filtered_event_becomes_real_with_one_update_open_or_closed() {
    for open in [true, false] {
        let mut r = Run::filtered(open);
        assert_eq!(r.click(1, 1_500), (Review::Real, vec![REAL_1]), "{open}");
        assert_eq!(r.click(1, 1_600), (Review::Real, vec![]), "a second click");
        let c = r.0.counters();
        let ignored = (
            c.verdicts_unknown_event,
            c.verdicts_wrong_kind,
            c.verdicts_refused,
        );
        assert_eq!(ignored, (0, 0, 0));
    }
}

#[test]
fn an_event_that_nobody_filtered_can_be_said_to_be_real_too() {
    let mut r = Run::new();
    r.on(0);
    assert_eq!(r.click(1, 10), (Review::Real, vec![REAL_1]), "not judged");
    let mut r = Run::new();
    r.frame(0);
    r.on(0);
    assert_eq!(r.click(1, 10), (Review::Real, vec![REAL_1]), "pending");
}

/// Whatever the judge says after the click, an end of the lease, the close and a stop: the event is real in every
/// transition that follows.
#[test]
fn nothing_after_the_click_takes_the_word_back() {
    let after = [Verdict::None, Verdict::Pending, USUAL, Verdict::Real];
    for open in [true, false] {
        for verdict in after {
            for stop in [false, true] {
                let mut r = Run::filtered(open);
                r.click(1, 1_500);
                let mut all = r.judge(1, verdict, 1_500);
                if open {
                    all.extend(r.off(1_600));
                    all.extend(r.judge(1, verdict, 1_700));
                }
                if stop {
                    all.extend(r.step(EngineInput::Shutdown(at(2_000))));
                } else {
                    // The lease ends at 6,000.
                    all.extend(r.step(EngineInput::Tick(at(40_000))));
                }
                let want: &[Got] = if open {
                    &[(1, Change::Closed, Verdict::Real)]
                } else {
                    &[]
                };
                assert_eq!(all, want, "open {open}, {verdict:?}, stop {stop}");
            }
        }
    }
}

/// The click arrives when a deadline is due that no input has fired yet: the close (or the end of the lease) comes first
/// and the click is about what is left.
#[test]
fn what_is_due_before_the_click_happens_before_it() {
    let mut r = Run::filtered(true);
    r.frame(59_500);
    // The motion never stops, so the event closes at 60,000, as filtered, and the next one opens at once.
    let (review, got) = r.click(1, 60_000);
    assert_eq!(review, Review::Real);
    assert_eq!(
        got.first(),
        Some(&(1, Change::Closed, Verdict::None)),
        "the lease was lost at 6,000"
    );
    assert_eq!(got.last(), Some(&REAL_1));
}

#[test]
fn an_event_that_closes_at_the_very_instant_of_the_click_is_real_in_either_order() {
    let mut first_the_click = Run::filtered(true);
    assert_eq!(first_the_click.click(1, 1_000).1, [REAL_1]);
    let closed = first_the_click.off(1_000);
    assert_eq!(closed, [(1, Change::Closed, Verdict::Real)]);

    let mut first_the_close = Run::filtered(true);
    let closed = first_the_close.off(1_000);
    assert_eq!(closed, [(1, Change::Closed, USUAL)]);
    assert_eq!(first_the_close.click(1, 1_000).1, [REAL_1]);
}

#[test]
fn a_closed_event_is_held_for_30_seconds_and_no_longer() {
    // It closed at 1,000.
    for (ms, held) in [(30_999, true), (31_000, false), (31_001, false)] {
        let mut r = Run::filtered(false);
        for s in 2..=30 {
            r.frame(s * 1_000);
        }
        let (review, got) = r.click(1, ms);
        if held {
            assert_eq!((review, got), (Review::Real, vec![REAL_1]), "{ms}");
        } else {
            assert_eq!((review, got), (Review::NotHeld, vec![]), "{ms}");
        }
        assert_eq!(r.0.counters().verdicts_unknown_event, 0);
    }
}

#[test]
fn the_event_is_found_whatever_its_camera_and_only_motion_is_judged() {
    let mut r = Run::new();
    r.on(0);
    r.signal("b", MOTION, SignalState::Active, 0);
    r.signal("b", EventKind::Person, SignalState::Active, 0);
    assert_eq!(
        r.click(2, 10),
        (Review::Real, vec![(2, Change::Updated, Verdict::Real)])
    );
    assert_eq!(r.click(3, 10), (Review::WrongKind, vec![]));
    assert_eq!(r.click(4, 10), (Review::NotHeld, vec![]));
    assert_eq!(Run::new().click(1, 0), (Review::NotHeld, vec![]));
}

/// At `max_open` an event that a user made real latches its source, as every shown event does.
#[test]
fn an_open_event_made_real_latches_as_a_shown_event() {
    let end = |click: bool| {
        let mut r = Run::filtered(true);
        if click {
            r.click(1, 1_500);
        }
        for s in 1..60 {
            r.frame(s * 1_000);
        }
        r.frame(60_000)
    };
    assert_eq!(end(true), [(1, Change::Closed, Verdict::Real)]);
    assert_eq!(
        end(false),
        [
            (1, Change::Closed, USUAL),
            (2, Change::Opened, Verdict::Pending)
        ]
    );
}

/// What the store changed is told in the order of the engine's own transitions.
#[test]
fn a_stored_event_is_announced_with_the_next_number() {
    let stored = Event::new(EventParts {
        id: id(77),
        camera: cam("z"),
        kind: MOTION,
        sources: EventSources::of(EventSource::Onvif),
        started_at: at(0).wall,
        end: EventEnd::Closed {
            at: at(5).wall,
            reason: EndReason::Stopped,
        },
        updated_at: at(5).wall,
        verdict: Verdict::Real,
    })
    .unwrap();
    let mut r = Run::new();
    let mut out = Vec::new();
    r.0.step(
        EngineInput::Signal(RawSignal::new(
            cam("a"),
            MOTION,
            EventSource::Onvif,
            SignalState::Active,
            at(0),
        )),
        &mut out,
    );
    out.push(r.0.announce(stored.clone()));
    r.0.step(EngineInput::Shutdown(at(9)), &mut out);
    let seqs: Vec<u64> = out.iter().map(|t| t.seq).collect();
    assert_eq!(seqs, [1, 2, 3]);
    assert_eq!((out[1].change, &out[1].event), (Change::Updated, &stored));
}
