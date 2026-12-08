//! Adversarial tests for #313 (PR #588 at 273b5e9) on the event socket: the cancel safety the
//! session assumes of an events feed, and lag on both feeds at once. Fake wire, fake ports,
//! tokio's paused clock; every wait is on a message or a virtual sleep.

use std::sync::Arc;

use tokio::sync::{Notify, broadcast};
use wardenlens_core::events::{
    EventCursor, EventFeed, EventFilter, EventLimit, EventListError, EventLister, EventPage,
    FeedError, Subscription, Transition,
};

use super::*;
use crate::events::EventSettings;
use crate::tests::events_fake::{FakeEvents, event};

const T0: i64 = 1_700_000_000_000;

/// An events port whose feed takes one internal step after it has dequeued a transition (here a
/// gate the test opens; in a real service a lock, a lookup or a filter). `EventFeed::recv` does
/// not promise cancel safety, so this is a lawful implementation of the port.
#[derive(Clone)]
struct Gated {
    tx: broadcast::Sender<Transition>,
    gate: Arc<Notify>,
}

struct GatedFeed {
    rx: broadcast::Receiver<Transition>,
    gate: Arc<Notify>,
}

impl EventFeed for GatedFeed {
    async fn recv(&mut self) -> Result<Transition, FeedError> {
        let t = match self.rx.recv().await {
            Ok(t) => t,
            Err(broadcast::error::RecvError::Lagged(n)) => return Err(FeedError::Lagged(n)),
            Err(broadcast::error::RecvError::Closed) => return Err(FeedError::Closed),
        };
        self.gate.notified().await;
        Ok(t)
    }
}

impl EventSubscribe for Gated {
    type Feed = GatedFeed;
    fn subscribe(&self) -> Subscription<GatedFeed> {
        Subscription {
            feed: GatedFeed {
                rx: self.tx.subscribe(),
                gate: Arc::clone(&self.gate),
            },
            seq: 0,
            open: Arc::from(Vec::new()),
        }
    }
}

impl EventLister for Gated {
    fn list(
        &self,
        _filter: &EventFilter,
        _limit: EventLimit,
        _cursor: Option<&EventCursor>,
    ) -> impl Future<Output = Result<EventPage, EventListError>> + Send {
        std::future::ready(Ok(EventPage::new(Vec::new(), None)))
    }
    fn get(
        &self,
        _id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send {
        std::future::ready(Ok(None))
    }
}

use wardenlens_core::events::EventSubscribe;

fn start_port(rig: Rig, port: EventSettings, capacity: Option<usize>) -> Running {
    let (w, peer) = wire();
    let slots = Arc::clone(&rig.hub.slots);
    let slot = slots.try_acquire(token("t"), 16, 4).unwrap();
    let mut s = settings(ShutdownSignal::never()).with_event_port(port);
    if let Some(c) = capacity {
        s = s.with_feed_capacity(c);
    }
    let task = tokio::spawn(run(
        w,
        Arc::clone(&rig.hub),
        slot,
        "0123456789abcdef".to_owned(),
        s,
        always_valid(),
    ));
    Running {
        peer,
        task,
        rig,
        slots,
    }
}

fn person(id: u64, start: i64, end: Option<i64>) -> Event {
    event(id, "cam-a", EventKind::Person, start, end)
}

/// The session claims "no transition is missed": every transition the engine publishes after the
/// snapshot reaches the client. An inbound frame that wins the loop's `select!` while the feed is
/// part-way through a receive drops that receive, and with it the transition it had dequeued.
#[tokio::test(start_paused = true)]
async fn an_inbound_frame_during_a_feed_receive_never_loses_the_transition() {
    let gated = Gated {
        tx: broadcast::channel(64).0,
        gate: Arc::new(Notify::new()),
    };
    let mut run = start_port(camera_rig(), EventSettings::new(gated.clone()), None);
    run.connected().await;
    assert_eq!(run.peer.json().await["type"], "snapshot");
    // Transition 1: the feed dequeues it and waits on its internal step.
    gated
        .tx
        .send(Transition {
            seq: 1,
            change: Change::Opened,
            event: person(1, T0, None),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    // The client answers a ping that was never asked for (an unsolicited pong is legal).
    run.peer.send(Message::Pong(Bytes::new()));
    tokio::time::sleep(Duration::from_millis(1)).await;
    // The step completes; then transition 2.
    gated.gate.notify_one();
    gated
        .tx
        .send(Transition {
            seq: 2,
            change: Change::Closed,
            event: person(1, T0, Some(T0 + 1000)),
        })
        .unwrap();
    tokio::time::sleep(Duration::from_millis(1)).await;
    gated.gate.notify_one();
    let first = run.peer.json().await;
    assert_eq!(first["type"], "event", "{first}");
    assert_eq!(first["seq"], 1, "transition 1 was lost: got {first}");
}

/// Both feeds overrun at once: one `resync`, one full connect snapshot of each kind, and the
/// socket stays open and carries the next transition exactly once.
#[tokio::test(start_paused = true)]
async fn both_feeds_lagging_at_once_resync_once_and_carry_on() {
    let events = FakeEvents::with_capacity(2);
    let rig = camera_rig();
    let mut run = start_port(rig, EventSettings::new(events.clone()), Some(2));
    run.connected().await;
    assert_eq!(run.peer.json().await["type"], "snapshot");
    for i in 1..=5_u64 {
        events.publish(
            Change::Opened,
            person(i, T0 + i64::try_from(i).unwrap(), None),
        );
    }
    for (i, state) in [
        LinkState::Backoff,
        LinkState::Streaming,
        LinkState::Backoff,
        LinkState::Streaming,
        LinkState::Backoff,
    ]
    .into_iter()
    .enumerate()
    {
        run.rig
            .links
            .set("cam-a", state, i64::try_from(i).unwrap() + 10);
        run.rig.hub.poll_once().await;
    }
    let mut kinds = Vec::new();
    loop {
        let v = run.peer.json().await;
        let t = v["type"].as_str().unwrap().to_owned();
        let done = t == "snapshot" && v["more"] == false && kinds.contains(&"resync".to_owned());
        kinds.push(t);
        if done {
            break;
        }
    }
    let resyncs = kinds.iter().filter(|k| *k == "resync").count();
    assert!(resyncs >= 1, "{kinds:?}");
    // After the last resync: the hub's snapshot and the events snapshot, nothing stale between.
    let last = kinds.iter().rposition(|k| k == "resync").unwrap();
    let tail: Vec<&str> = kinds[last + 1..].iter().map(String::as_str).collect();
    assert_eq!(tail.last(), Some(&"snapshot"), "{kinds:?}");
    assert!(!tail.contains(&"event"), "{kinds:?}");
    let seq = events.publish(Change::Closed, person(5, T0 + 5, Some(T0 + 1000)));
    loop {
        let v = run.peer.json().await;
        match v["type"].as_str().unwrap() {
            "event" => {
                assert_eq!(v["seq"].as_u64(), Some(seq), "{v}");
                break;
            }
            // A second resync from the other feed is allowed; anything else is stale.
            "resync" | "snapshot" | "camera_health" | "storage_alert" => {}
            other => panic!("{other}: {v}"),
        }
    }
    assert!(run.peer.pending().is_none());
}
