//! The engine task and the judges: what they are told and when, what the engine makes of their messages, full and
//! dead queues; and the counts of the hub. The judge itself is tested in `wiring::judge`.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use wardenlens_core::events::{
    Engine, EnginePolicy, EventFeed, EventSources, EventSubscribe, FilterReason, OpenTimes,
    SignalState, Verdict,
};
use wardenlens_core::motion::{Finding, Judgement};
use wardenlens_core::time::{DurationMs, MonotonicClock};
use wardenlens_ingest::InstantClock;

use super::super::engine_task::{self, Item};
use super::super::hub::Hub;
use super::*;
use wardenlens_core::events::VerdictCounts;

const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

/// What a judge finds when it says this.
pub(super) fn finding(verdict: Verdict) -> Finding {
    match verdict {
        Verdict::Real => Finding::MovedOutside,
        Verdict::Filtered(_) => Finding::UsualMotion,
        Verdict::None | Verdict::Pending => Finding::NoEvidence,
    }
}

pub(super) fn judged(id: u64, finding: Finding) -> FromJudge {
    FromJudge::Judged {
        camera: cam("cam-a"),
        judgement: Judgement {
            event: eid(id),
            finding,
            is_complete: false,
        },
    }
}

struct Rig {
    intake: mpsc::Sender<Item>,
    judges: mpsc::Sender<FromJudge>,
    feed: BroadcastFeed,
    mono: InstantClock,
    _engine: Task<Engine>,
}

/// An engine that closes an event with its stop, and a wall clock that is `mono` after [`T0`].
fn rig() -> Rig {
    let hub = Arc::new(Hub::new());
    let feed = hub.subscribe().feed;
    let (intake, items) = mpsc::channel(engine_task::INTAKE_CAPACITY);
    let (judges, messages) = mpsc::channel(8);
    let mono = InstantClock::new();
    let wall = EventInputs::<Scripted>::none()
        .with_wall(move || {
            let gone = i64::try_from(mono.now().as_millis()).unwrap();
            wardenlens_core::time::Timestamp::from_unix_millis(T0 + gone)
        })
        .wall;
    let policy = EnginePolicy::new(DurationMs::from_secs(0), DurationMs::from_secs(60)).unwrap();
    let engine = engine_task::run(
        Engine::new(policy, eid(1)),
        hub,
        (items, messages),
        (wall, mono),
        engine_task::TICK,
    );
    Rig {
        intake,
        judges,
        feed,
        mono,
        _engine: Task::spawn("engine", engine),
    }
}

impl Rig {
    fn now(&self) -> u64 {
        self.mono.now().as_millis()
    }

    async fn signal(&self, camera: &str, kind: EventKind, state: SignalState) {
        let mono = self.now();
        let at = arrival(T0 + i64::try_from(mono).unwrap(), mono);
        let signal = RawSignal::new(cam(camera), kind, EventSource::Onvif, state, at);
        let item = Item::Source(SourceItem::Signal(signal));
        self.intake.send(item).await.unwrap();
        settle().await;
    }

    async fn motion(&self, state: SignalState) {
        self.signal("cam-a", EventKind::Motion, state).await;
    }

    async fn join(&self, camera: &str, capacity: usize) -> mpsc::Receiver<Notice> {
        let (notices, told) = mpsc::channel(capacity);
        self.judge(FromJudge::Join {
            camera: cam(camera),
            notices,
        })
        .await;
        told
    }

    async fn judge(&self, message: FromJudge) {
        self.judges.send(message).await.unwrap();
        settle().await;
    }

    async fn frame(&self, frame: u64) {
        let (camera, frame) = (cam("cam-a"), MonoMs::from_millis(frame));
        self.judge(FromJudge::Analysed { camera, frame }).await;
    }

    async fn verdict(&self, id: u64, verdict: Verdict) {
        self.judge(judged(id, finding(verdict))).await;
    }

    async fn next(&mut self) -> Transition {
        tokio::time::timeout(Duration::from_secs(60), self.feed.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

fn opened_at(id: u64, started: u64, opened: u64) -> Notice {
    let [started, opened] = [started, opened].map(MonoMs::from_millis);
    let times = OpenTimes { started, opened };
    let sources = EventSources::of(EventSource::Onvif);
    Notice::Opened {
        id: eid(id),
        times,
        sources,
    }
}

fn closed_at(id: u64, at: u64) -> Notice {
    let (id, at) = (eid(id), MonoMs::from_millis(at));
    Notice::Closed { id, at }
}

fn drain(told: &mut mpsc::Receiver<Notice>) -> Vec<Notice> {
    std::iter::from_fn(|| told.try_recv().ok()).collect()
}

#[tokio::test(start_paused = true)]
async fn a_judge_hears_the_motion_events_of_its_camera_and_no_others() {
    let r = rig();
    let (mut a, mut b) = (r.join("cam-a", 8).await, r.join("cam-b", 8).await);
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.motion(SignalState::Active).await;
    assert_eq!(drain(&mut a), [opened_at(1, 100, 100)]);
    r.signal("cam-a", EventKind::Person, SignalState::Pulse)
        .await;
    r.signal("cam-c", EventKind::Motion, SignalState::Pulse)
        .await;
    assert_eq!((drain(&mut a), drain(&mut b)), (vec![], vec![]));
    tokio::time::sleep(Duration::from_millis(10)).await;
    r.motion(SignalState::Inactive).await;
    assert_eq!(drain(&mut a), [closed_at(1, 110)]);
    r.signal("cam-b", EventKind::Motion, SignalState::Active)
        .await;
    assert_eq!(drain(&mut b), [opened_at(4, 110, 110)]);
}

/// The 11th event waits for its turn, then opens and closes in one step. The judge gets both, first the open, with the
/// time of the first activity.
#[tokio::test(start_paused = true)]
async fn an_event_that_opens_and_closes_in_one_step_is_told_with_its_first_activity() {
    let r = rig();
    let mut told = r.join("cam-a", 64).await;
    for _ in 0..10 {
        r.motion(SignalState::Pulse).await;
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    r.motion(SignalState::Pulse).await;
    assert_eq!(drain(&mut told).len(), 20);
    tokio::time::sleep(Duration::from_secs(11)).await;
    let last = drain(&mut told);
    assert!(
        matches!(last[..], [Notice::Opened { id, times, .. }, Notice::Closed { id: closed, at }]
            if id == eid(11) && closed == id && times.started.as_millis() == 30
                && times.opened.as_millis() == 10_000 && at >= times.opened),
        "{last:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_lease_counts_from_the_frame() {
    let mut r = rig();
    tokio::time::sleep(Duration::from_millis(3_000)).await;
    r.frame(1_000).await;
    r.motion(SignalState::Active).await;
    assert_eq!(r.next().await.event.verdict(), Verdict::Pending);
    assert_eq!(r.next().await.event.verdict(), Verdict::None);
    assert_eq!(r.now(), 6_000, "5 s after the frame, not after its report");
}

/// The wall time that goes with a frame is that of its arrival. Here the report of an older frame is the first input
/// after the maximum of a filtered event, and the next event starts at that maximum.
#[tokio::test(start_paused = true)]
async fn both_clocks_of_a_frame_are_of_one_instant() {
    let mut r = rig();
    let until = |ms: u64, now: u64| tokio::time::sleep(Duration::from_millis(ms - now));
    // Between two ticks.
    until(3_005, 0).await;
    r.frame(3_005).await;
    r.motion(SignalState::Active).await;
    r.verdict(1, USUAL).await;
    assert_eq!(r.next().await.change, Change::Opened);
    assert_eq!(r.next().await.event.verdict(), USUAL);
    for second in 4..=62 {
        until(second * 1_000, r.now()).await;
        r.frame(second * 1_000).await;
    }
    until(63_200, r.now()).await;
    r.frame(63_100).await;
    assert_eq!(r.next().await.change, Change::Closed);
    let next = r.next().await.event;
    assert_eq!(
        (next.id(), next.started_at().as_i64()),
        (eid(2), T0 + 63_005)
    );
}

/// A verdict is as old as the moment the engine reads it, so a deadline that has passed counts even before the next tick.
#[tokio::test(start_paused = true)]
async fn a_verdict_meets_the_deadline_with_the_time_it_is_read() {
    for (wait, verdict) in [(9_999, USUAL), (10_000, Verdict::None)] {
        let mut r = rig();
        // Between two ticks.
        tokio::time::sleep(Duration::from_millis(5)).await;
        r.motion(SignalState::Inactive).await;
        r.frame(5).await;
        r.motion(SignalState::Active).await;
        assert_eq!(r.next().await.event.verdict(), Verdict::Pending);
        for second in 1..10 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            r.frame(second * 1_000).await;
        }
        tokio::time::sleep(Duration::from_millis(wait + 5 - r.now())).await;
        r.verdict(1, USUAL).await;
        assert_eq!(r.next().await.event.verdict(), verdict, "{wait}");
    }
}

/// A judge that reads nothing: the engine goes on, says so once, and the judge hears the later events again.
#[tokio::test(start_paused = true)]
async fn a_full_judge_is_left_out_and_logged_once() {
    let logs = capture_logs();
    let mut r = rig();
    let mut told = r.join("cam-a", 1).await;
    let behind = |logs: &Logs| logs.text().matches("does not keep up").count();
    for id in 1..=4 {
        r.motion(SignalState::Pulse).await;
        assert_eq!(r.next().await.event.id(), eid(id));
        assert_eq!(r.next().await.change, Change::Closed);
    }
    assert_eq!(behind(&logs), 1, "{}", logs.text());
    assert_eq!(drain(&mut told), [opened_at(1, 0, 0)]);
    r.motion(SignalState::Active).await;
    assert_eq!(drain(&mut told), [opened_at(5, 0, 0)]);
    r.motion(SignalState::Inactive).await;
    assert_eq!(drain(&mut told), [closed_at(5, 0)]);
    r.motion(SignalState::Pulse).await;
    assert_eq!(behind(&logs), 2, "a new time it falls behind");
}

/// What a dropped notice can do at worst: the judge takes a closed event for an open one. The engine does not hide it.
#[tokio::test(start_paused = true)]
async fn an_event_whose_close_was_dropped_is_not_hidden_afterwards() {
    let mut r = rig();
    let _full = r.join("cam-a", 1).await;
    r.motion(SignalState::Pulse).await;
    r.next().await;
    assert_eq!(r.next().await.event.verdict(), Verdict::None);
    r.frame(0).await;
    r.verdict(1, USUAL).await;
    r.motion(SignalState::Active).await;
    assert_eq!(r.next().await.event.id(), eid(2), "no change of event 1");
}

#[tokio::test(start_paused = true)]
async fn a_judge_that_has_ended_does_no_harm_and_can_be_replaced() {
    let logs = capture_logs();
    let mut r = rig();
    drop(r.join("cam-a", 1).await);
    r.motion(SignalState::Pulse).await;
    assert_eq!(r.next().await.change, Change::Opened);
    let mut told = r.join("cam-a", 4).await;
    r.motion(SignalState::Active).await;
    assert_eq!(drain(&mut told), [opened_at(2, 0, 0)]);
    assert!(!logs.text().contains("keep up"), "{}", logs.text());
}

/// A verdict that waits together with the signal that opens its event finds the event.
#[tokio::test(start_paused = true)]
async fn events_are_read_before_verdicts() {
    let mut r = rig();
    r.frame(0).await;
    r.judges.try_send(judged(1, Finding::UsualMotion)).unwrap();
    let signal = RawSignal::new(
        cam("cam-a"),
        EventKind::Motion,
        EventSource::Onvif,
        SignalState::Active,
        arrival(T0, 0),
    );
    let item = Item::Source(SourceItem::Signal(signal));
    r.intake.try_send(item).unwrap();
    assert_eq!(r.next().await.event.verdict(), Verdict::Pending);
    assert_eq!(r.next().await.event.verdict(), USUAL);
}

/// The judge logs a verdict before the engine takes it, so each one that is not taken is logged too.
#[tokio::test(start_paused = true)]
async fn a_refused_verdict_is_logged_with_its_event() {
    let log = crate::test_support::ThreadLog::start();
    let mut r = rig();
    let refused = |id: &str| log.matching(&["DEBUG", "refused a verdict", id]).len();
    // Nothing is analysed, so the event is `none`, and it can only become `real`.
    r.motion(SignalState::Active).await;
    r.verdict(1, USUAL).await;
    r.verdict(1, USUAL).await;
    assert_eq!(refused("event=1 "), 2, "{}", log.text());
    r.verdict(7, Verdict::Real).await;
    assert_eq!(refused("event=7 "), 1);
    r.verdict(1, Verdict::Real).await;
    r.verdict(1, Verdict::Real).await;
    assert_eq!(refused("event=1 "), 2, "taken, or nothing new");
    assert_eq!(r.next().await.event.verdict(), Verdict::None);
    assert_eq!(r.next().await.event.verdict(), Verdict::Real);
}

/// Hours of wind are one event after the other, each one cut at `max_open`. If the judge is in doubt about the one that
/// was cut, its source has to say "inactive" first, so a person who comes then is no event. If only the switch shows it, the
/// next event opens at once and the person is in it.
#[tokio::test(start_paused = true)]
async fn after_hours_of_wind_with_the_filter_off_a_person_is_shown() {
    for (finding, opened) in [(Finding::FilterOff, 3), (Finding::NoEvidence, 1)] {
        let mut r = rig();
        for second in 0..150 {
            r.frame(second * 1000).await;
            if second % 60 == 0 {
                r.motion(SignalState::Active).await;
            }
            if second % 10 == 1 {
                r.judge(judged(1 + second / 60, finding)).await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let person = judged(3, Finding::MovedOutside);
        r.judge(person).await;
        let mut events = Vec::new();
        while let Ok(Ok(t)) = tokio::time::timeout(Duration::from_millis(1), r.feed.recv()).await {
            events.push((t.change, t.event.id().get(), t.event.verdict()));
        }
        let of = |change| events.iter().filter(|e| e.0 == change).count();
        assert_eq!(of(Change::Opened), opened, "{events:?}");
        let is_shown = events.contains(&(Change::Updated, 3, Verdict::Real));
        assert_eq!(is_shown, finding == Finding::FilterOff, "{events:?}");
    }
}

/// Numbers that nobody counted are not told as zero.
#[test]
fn an_engine_that_failed_has_no_counters_to_log() {
    for (counters, lines) in [(None, 0), (Some(EngineCounters::default()), 1)] {
        let logs = capture_logs();
        let hub = Hub::new();
        hub.publish(vec![closed(1, 1)]);
        log_verdicts(&hub, counters);
        let count = |text: &str| logs.text().matches(text).count();
        assert_eq!(count("refused=0"), lines);
        assert_eq!(count("by verdict"), 1);
    }
}

/// Without a judge the messages of nobody are waited for, and nothing spins.
#[tokio::test(start_paused = true)]
async fn the_engine_runs_on_when_every_judge_is_gone() {
    let mut r = rig();
    r.judges = mpsc::channel(1).0;
    settle().await;
    r.motion(SignalState::Active).await;
    assert_eq!(r.next().await.event.verdict(), Verdict::None);
    tokio::time::sleep(Duration::from_secs(61)).await;
    assert_eq!(r.next().await.change, Change::Closed);
}

// ---- the counts ----

fn with_verdict(mut t: Transition, verdict: Verdict) -> Transition {
    let mut parts = t.event.into_parts();
    parts.verdict = verdict;
    t.event = Event::new(parts).unwrap();
    t
}

/// Every closed motion event counts once, with the verdict it has now.
#[test]
fn the_counts_follow_late_verdicts() {
    let hub = Hub::new();
    let filtered = |reason| Verdict::Filtered(reason);
    let counts = |real, none, filtered| VerdictCounts {
        real,
        none,
        filtered,
    };
    assert_eq!(hub.verdict_counts(), []);
    let steps = [
        (opened(1, 1), USUAL, counts(0, 0, [0; 4])),
        (closed(2, 1), USUAL, counts(0, 0, [1, 0, 0, 0])),
        (late(3, 1), Verdict::None, counts(0, 1, [0; 4])),
        (late(4, 1), Verdict::Real, counts(1, 0, [0; 4])),
        // Pending is no result yet.
        (closed(5, 2), Verdict::Pending, counts(1, 0, [0; 4])),
        (
            closed(6, 3),
            filtered(FilterReason::Streak),
            counts(1, 0, [0, 1, 0, 0]),
        ),
        (
            late(7, 2),
            filtered(FilterReason::LightChange),
            counts(1, 0, [0, 1, 1, 0]),
        ),
    ];
    for (t, verdict, expected) in steps {
        let seq = t.seq;
        hub.publish(vec![with_verdict(t, verdict)]);
        let of = hub.verdict_counts().into_iter().map(|(_, c)| c).next();
        assert_eq!(of.unwrap_or_default(), expected, "{seq}");
    }
}

/// The 14 closed events that the engine can still change are all known; other kinds and cameras do not mix in.
#[test]
fn the_counts_know_every_event_that_can_still_change() {
    let hub = Hub::new();
    for id in 1..=100 {
        hub.publish(vec![with_verdict(closed(id, id), USUAL)]);
        if let Some(old) = id.checked_sub(13).filter(|old| *old > 0) {
            hub.publish(vec![with_verdict(late(id, old), Verdict::Real)]);
        }
    }
    let end = Some((T0 + 1, EndReason::Stopped));
    let mut other = ev(200, "cam-b", T0, end).into_parts();
    other.kind = EventKind::Person;
    hub.publish(vec![
        tr(200, Change::Closed, Event::new(other).unwrap()),
        tr(201, Change::Closed, ev(201, "cam-c", T0, end)),
    ]);
    let counts = hub.verdict_counts();
    let of = |name: &str| counts.iter().find(|(c, _)| c.as_str() == name).map(|c| c.1);
    let a = of("cam-a").unwrap();
    assert_eq!((a.real, a.none, a.filtered), (87, 0, [13, 0, 0, 0]));
    assert_eq!(of("cam-b"), None);
    assert_eq!(of("cam-c").unwrap().none, 1);
}
