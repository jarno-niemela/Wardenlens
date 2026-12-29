//! The engine task: a step publishes at once and without the store; ticks expire deadlines; a
//! closed intake closes what is open as `restart` (truncated).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use wardenlens_core::events::{
    Engine, EngineCounters, EnginePolicy, EventFeed, EventSubscribe, FeedError, SignalState,
};
use wardenlens_core::time::{DurationMs, MonotonicClock};
use wardenlens_ingest::InstantClock;

use super::super::engine_task::{self, Item};
use super::super::hub::Hub;
use super::*;

struct Rig {
    hub: Arc<Hub>,
    tx: mpsc::Sender<Item>,
    feed: BroadcastFeed,
    task: tokio::task::JoinHandle<Engine>,
    mono: InstantClock,
}

fn rig(policy: EnginePolicy) -> Rig {
    let hub = Arc::new(Hub::new());
    let feed = hub.subscribe().feed;
    let (tx, rx) = mpsc::channel(engine_task::INTAKE_CAPACITY);
    let (_, judged) = mpsc::channel(1);
    let mono = InstantClock::new();
    let wall = WallClock::system();
    let task = tokio::spawn(engine_task::run(
        Engine::new(policy, eid(1)),
        Arc::clone(&hub),
        (rx, judged),
        (wall, mono),
        engine_task::TICK,
    ));
    Rig {
        hub,
        tx,
        feed,
        task,
        mono,
    }
}

impl Rig {
    fn at(&self) -> u64 {
        self.mono.now().as_millis()
    }

    async fn send(&self, state: SignalState) {
        let s = signal("cam-a", state, T0, self.at());
        self.tx
            .send(Item::Source(SourceItem::Signal(s)))
            .await
            .unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn an_active_signal_opens_and_publishes_in_the_same_step() {
    let mut r = rig(EnginePolicy::default());
    let started = tokio::time::Instant::now();
    r.send(SignalState::Active).await;
    let t = r.feed.recv().await.unwrap();
    assert_eq!((t.change, t.seq), (Change::Opened, 1));
    assert_eq!(t.event.id().get(), 1);
    assert_eq!(
        started.elapsed(),
        Duration::ZERO,
        "no debounce, no sleep (R7)"
    );
    assert_eq!(r.hub.subscribe().open.len(), 1);
    assert_eq!(r.hub.queued(), 1, "and queued for the store");
}

#[tokio::test(start_paused = true)]
async fn the_hold_time_closes_the_event_on_a_tick_with_no_further_input() {
    let hold = DurationMs::from_secs(5);
    let policy = EnginePolicy::new(hold, DurationMs::from_secs(600)).unwrap();
    let mut r = rig(policy);
    r.send(SignalState::Active).await;
    assert_eq!(r.feed.recv().await.unwrap().change, Change::Opened);
    r.send(SignalState::Inactive).await;
    settle().await;
    // Just before the hold: still open.
    tokio::time::sleep(Duration::from_millis(4_900)).await;
    assert_eq!(r.hub.subscribe().open.len(), 1);
    tokio::time::sleep(Duration::from_millis(600)).await;
    let t = r.feed.recv().await.unwrap();
    assert_eq!(t.change, Change::Closed);
    assert_eq!(t.event.end_reason(), Some(EndReason::Stopped));
    assert!(r.hub.subscribe().open.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_lost_report_and_an_ended_source_both_close_the_active_event_as_source_lost() {
    for ended in [false, true] {
        let mut r = rig(EnginePolicy::default());
        r.send(SignalState::Active).await;
        assert_eq!(r.feed.recv().await.unwrap().change, Change::Opened);
        let item = if ended {
            Item::Ended {
                camera: cam("cam-a"),
                source: EventSource::Onvif,
            }
        } else {
            Item::Source(SourceItem::Lost {
                camera: cam("cam-a"),
                source: EventSource::Onvif,
                at: arrival(T0, r.at()),
            })
        };
        r.tx.send(item).await.unwrap();
        let t = r.feed.recv().await.unwrap();
        assert_eq!(t.change, Change::Closed, "ended={ended}");
        assert_eq!(
            t.event.end_reason(),
            Some(EndReason::SourceLost),
            "ended={ended}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn connected_changes_nothing() {
    let mut r = rig(EnginePolicy::default());
    r.tx.send(Item::Source(SourceItem::Connected {
        camera: cam("cam-a"),
        source: EventSource::Onvif,
        at: arrival(T0, r.at()),
    }))
    .await
    .unwrap();
    r.send(SignalState::Active).await;
    let t = r.feed.recv().await.unwrap();
    assert_eq!(t.seq, 1, "the Connected produced no transition");
}

#[tokio::test(start_paused = true)]
async fn a_closed_intake_drains_first_and_then_closes_every_open_event_as_restart() {
    let r = rig(EnginePolicy::default());
    r.send(SignalState::Active).await;
    // Queue a second camera's signal and close the intake in the same breath: the backlog is
    // processed before the shutdown step.
    let other = signal("cam-b", SignalState::Active, T0, r.at());
    r.tx.send(Item::Source(SourceItem::Signal(other)))
        .await
        .unwrap();
    let Rig {
        hub,
        tx,
        mut feed,
        task,
        ..
    } = r;
    drop(tx);
    let engine = task.await.unwrap();
    assert_eq!(engine.open_events().count(), 0);
    let mut got = Vec::new();
    loop {
        match feed.recv().await {
            Ok(t) => got.push((
                t.change,
                t.event.camera().as_str().to_owned(),
                t.event.end_reason(),
            )),
            Err(FeedError::Closed) => break,
            Err(e) => panic!("{e:?}"),
        }
        if got.len() == 4 {
            break;
        }
    }
    assert_eq!(got.len(), 4, "{got:?}");
    assert_eq!(got[0].0, Change::Opened);
    assert_eq!(
        got[1].0,
        Change::Opened,
        "the backlog was read before the shutdown"
    );
    for c in &got[2..] {
        assert_eq!(
            (c.0, c.2),
            (Change::Closed, Some(EndReason::Restart)),
            "{got:?}"
        );
    }
    assert!(hub.subscribe().open.is_empty());
    // A closed event with Restart is a truncated one (the ticket's "closed as truncated").
    assert!(EndReason::Restart.truncated());
}

#[tokio::test(start_paused = true)]
async fn the_engine_task_never_waits_for_the_store() {
    // No writer runs at all: the queue only grows, and the engine keeps publishing (R7: the feed
    // does not depend on the store).
    let mut r = rig(EnginePolicy::default());
    for i in 0..50 {
        let s = signal(&format!("cam-{i}"), SignalState::Active, T0, r.at());
        r.tx.send(Item::Source(SourceItem::Signal(s)))
            .await
            .unwrap();
    }
    for _ in 0..50 {
        assert_eq!(r.feed.recv().await.unwrap().change, Change::Opened);
    }
    assert_eq!(r.hub.queued(), 50);
}

/// Each counter that should stay 0 is logged at `error` once per increase, with its value.
#[test]
fn a_counter_that_should_stay_zero_is_logged_once_per_increase() {
    type Set = fn(&mut EngineCounters, u64);
    let table: [(&str, &str, Set); 2] = [
        ("invalid=", "invalid transition", |c, n| {
            c.invalid_transitions = n;
        }),
        ("evicted=", "gave up closed events", |c, n| {
            c.kept_evicted = n;
        }),
    ];
    for (field, text, set) in table {
        let logs = capture_logs();
        let mut seen = engine_task::Seen::default();
        let mut counters = EngineCounters::default();
        engine_task::report(counters, &mut seen);
        assert_eq!(logs.text(), "");
        for n in [2, 2, 3] {
            set(&mut counters, n);
            engine_task::report(counters, &mut seen);
        }
        let log = logs.text();
        assert_eq!(log.lines().count(), 2, "{log}");
        for (line, n) in log.lines().zip([2, 3]) {
            assert!(line.contains("ERROR") && line.contains(text), "{line}");
            assert!(line.contains(&format!("{field}{n}")), "{line}");
        }
    }
}
