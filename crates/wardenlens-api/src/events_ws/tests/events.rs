//! The event messages of the socket (#313): the connect snapshot, the live `event` messages, the
//! resync that covers them, and the re-query of `GET /api/v1/events` a lagging client makes after
//! it. Over the fake wire and a fake events port, tokio's paused clock, no sleeps that are not
//! virtual; every wait is on a message.

use serde_json::{Value, json};
use wardenlens_core::events::MAX_EVENT_DURATION_MS;

use super::*;
use crate::events::EventSettings;
use crate::tests::events_fake::{FakeEvents, event};

const T0: i64 = 1_700_000_000_000;
const MIN: i64 = 60_000;

pub(super) fn start_with(
    rig: Rig,
    events: Option<&FakeEvents>,
    capacity: Option<usize>,
) -> Running {
    let (w, peer) = wire();
    let slots = Arc::clone(&rig.hub.slots);
    let slot = slots.try_acquire(token("t"), 16, 4).unwrap();
    let mut s = settings(ShutdownSignal::never());
    if let Some(c) = capacity {
        s = s.with_feed_capacity(c);
    }
    if let Some(e) = events {
        s = s.with_event_port(EventSettings::new(e.clone()));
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

impl Running {
    /// hello, one camera, the storage state, then the events snapshot; returns that snapshot.
    pub(super) async fn connected_with_events(&mut self) -> Value {
        self.connected().await;
        let snap = self.peer.json().await;
        assert_eq!(snap["type"], "snapshot", "{snap}");
        snap
    }
}

fn person(id: u64, start: i64, end: Option<i64>) -> wardenlens_core::events::Event {
    event(id, "cam-a", EventKind::Person, start, end)
}

// ---- the connect snapshot --------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_connect_sequence_ends_with_the_open_events_and_their_seq() {
    let events = FakeEvents::new();
    events.store(person(1, T0, Some(T0 + MIN))); // closed: never in the snapshot
    events.publish(Change::Opened, person(2, T0 + 2 * MIN, None));
    events.publish(Change::Opened, person(3, T0 + 3 * MIN, None));
    let mut run = start_with(camera_rig(), Some(&events), None);
    let snap = run.connected_with_events().await;
    assert_eq!(snap["v"], 1);
    assert_eq!(snap["seq"], 2);
    assert_eq!(snap["more"], false);
    let ids: Vec<u64> = snap["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, [2, 3]);
    assert!(run.peer.pending().is_none(), "something after the snapshot");
}

#[tokio::test(start_paused = true)]
async fn no_open_event_is_one_empty_snapshot_part() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    let snap = run.connected_with_events().await;
    assert_eq!(
        snap,
        json!({"v": 1, "type": "snapshot", "seq": 0, "events": [], "more": false})
    );
}

#[tokio::test(start_paused = true)]
async fn a_socket_without_an_events_port_carries_no_event_message() {
    let mut run = start_with(camera_rig(), None, None);
    run.connected().await;
    assert!(run.peer.pending().is_none());
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(run.peer.pending().is_none());
}

#[test]
fn the_snapshot_is_split_into_parts_of_at_most_ten_with_more_on_all_but_the_last() {
    // (open events, parts, events per part)
    let rows: &[(usize, &[usize])] = &[
        (0, &[0]),
        (1, &[1]),
        (9, &[9]),
        (10, &[10]),
        (11, &[10, 1]),
        (20, &[10, 10]),
        (21, &[10, 10, 1]),
        (95, &[10, 10, 10, 10, 10, 10, 10, 10, 10, 5]),
    ];
    for (n, want) in rows {
        let open: Vec<Arc<wardenlens_core::events::Event>> = (1..=u64::try_from(*n).unwrap())
            .map(|i| Arc::new(person(i, T0 + i64::try_from(i).unwrap(), None)))
            .collect();
        let parts = super::super::session::snapshot_parts(7, &open);
        let got: Vec<usize> = parts
            .iter()
            .map(|p| match p {
                Outbound::Snapshot { events, .. } => events.len(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(got, *want, "{n} open events");
        let last = parts.len() - 1;
        for (i, p) in parts.iter().enumerate() {
            let Outbound::Snapshot { seq, more, .. } = p else {
                unreachable!()
            };
            assert_eq!(*seq, 7);
            assert_eq!(*more, i != last, "{n}: part {i}");
        }
        // Every event once, in order.
        let ids: Vec<u64> = parts
            .iter()
            .flat_map(|p| match p {
                Outbound::Snapshot { events, .. } => events.iter().map(|e| e.id).collect(),
                _ => vec![],
            })
            .collect();
        assert_eq!(ids, (1..=u64::try_from(*n).unwrap()).collect::<Vec<_>>());
    }
}

#[test]
fn the_worst_case_part_and_event_message_fit_the_4_kib_bound() {
    let worst = event_dtos()
        .into_iter()
        .max_by_key(|d| serde_json::to_string(d).unwrap().len())
        .unwrap();
    let part = Outbound::Snapshot {
        seq: u64::MAX,
        events: vec![worst.clone(); SNAPSHOT_PART],
        more: true,
    };
    let len = encode(&part).unwrap().len();
    assert!(len <= MAX_OUTBOUND_BYTES, "{len}");
    assert!(
        len > MAX_OUTBOUND_BYTES / 2,
        "the part size is needlessly small: {len}"
    );
    let one = Outbound::Event {
        seq: u64::MAX,
        change: ChangeDto::Closed,
        event: worst,
    };
    assert!(encode(&one).unwrap().len() < 600);
}

// ---- live event messages ---------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn an_opened_and_a_closed_transition_reach_the_socket_in_the_same_test_tick() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    let opened = person(9, T0, None);
    events.publish(Change::Opened, opened);
    let v = run.peer.json().await;
    assert_eq!(
        v,
        json!({"v": 1, "type": "event", "seq": 1, "change": "opened", "event": {
            "id": 9, "camera": "cam-a", "kind": "person", "sources": ["onvif"],
            "started_at": T0, "ended_at": null, "end_reason": null, "truncated": false,
            "verdict": "none", "filter_reason": null}})
    );
    events.publish(Change::Closed, person(9, T0, Some(T0 + MIN)));
    let v = run.peer.json().await;
    assert_eq!(v["seq"], 2);
    assert_eq!(v["change"], "closed");
    assert_eq!(v["event"]["ended_at"], T0 + MIN);
    assert_eq!(v["event"]["end_reason"], "stopped");
    // Nothing else is sent, and no time passed: the paused clock never moved.
    assert!(run.peer.pending().is_none());
}

#[tokio::test(start_paused = true)]
async fn every_change_has_its_wire_word_and_every_transition_arrives_once_in_order() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    for (change, word) in [
        (Change::Opened, "opened"),
        (Change::Updated, "updated"),
        (Change::Closed, "closed"),
    ] {
        events.publish(change, person(1, T0, None));
        let v = run.peer.json().await;
        assert_eq!(v["change"], word);
    }
    // seq 1, 2, 3 in order, no repeat.
    events.publish(Change::Opened, person(2, T0, None));
    assert_eq!(run.peer.json().await["seq"], 4);
    assert!(run.peer.pending().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_transition_before_the_connect_is_in_the_snapshot_and_never_repeated_live() {
    let events = FakeEvents::new();
    for i in 1..=3 {
        events.publish(
            Change::Opened,
            person(i, T0 + i64::try_from(i).unwrap(), None),
        );
    }
    let mut run = start_with(camera_rig(), Some(&events), None);
    let snap = run.connected_with_events().await;
    assert_eq!(snap["seq"], 3);
    assert_eq!(snap["events"].as_array().unwrap().len(), 3);
    events.publish(Change::Closed, person(3, T0 + 3, Some(T0 + MIN)));
    let v = run.peer.json().await;
    assert_eq!(
        (v["seq"].as_u64(), v["change"].as_str()),
        (Some(4), Some("closed"))
    );
}

#[tokio::test(start_paused = true)]
async fn two_sockets_each_get_every_transition() {
    let events = FakeEvents::new();
    let mut a = start_with(camera_rig(), Some(&events), None);
    let mut b = start_with(camera_rig(), Some(&events), None);
    a.connected_with_events().await;
    b.connected_with_events().await;
    events.publish(Change::Opened, person(1, T0, None));
    for p in [&mut a.peer, &mut b.peer] {
        assert_eq!(p.json().await["seq"], 1);
    }
}

#[tokio::test(start_paused = true)]
async fn event_messages_carry_ids_and_kinds_never_free_text() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    events.publish(Change::Opened, person(1, T0, None));
    let v = run.peer.json().await;
    let keys = |o: &Value| {
        let mut k: Vec<String> = o.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    assert_eq!(keys(&v), ["change", "event", "seq", "type", "v"]);
    assert_eq!(
        keys(&v["event"]),
        [
            "camera",
            "end_reason",
            "ended_at",
            "filter_reason",
            "id",
            "kind",
            "sources",
            "started_at",
            "truncated",
            "verdict"
        ]
    );
}

// ---- the feed ends, lag and resync -----------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_closed_events_feed_closes_the_socket_with_1001() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    events.close_feed();
    run.peer.expect_close(close_code::AWAY).await;
}

#[tokio::test(start_paused = true)]
async fn a_lagging_events_feed_gets_resync_then_the_whole_connect_snapshot_and_stays_open() {
    let events = FakeEvents::with_capacity(2);
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    // Five transitions with no await between them: the socket cannot read any, so the two it
    // may hold are the newest and it missed three.
    for i in 1..=5 {
        events.publish(
            Change::Opened,
            person(i, T0 + i64::try_from(i).unwrap(), None),
        );
    }
    let resync = run.peer.json().await;
    assert_eq!(
        resync,
        json!({"v": 1, "type": "resync", "reason": "lagged"})
    );
    // Socket-wide: the camera and storage snapshots, then the events snapshot.
    let cam = run.peer.json().await;
    assert_eq!(
        (cam["type"].as_str(), cam["snapshot"].as_bool()),
        (Some("camera_health"), Some(true))
    );
    let stor = run.peer.json().await;
    assert_eq!(
        (stor["type"].as_str(), stor["snapshot"].as_bool()),
        (Some("storage_alert"), Some(true))
    );
    let snap = run.peer.json().await;
    assert_eq!(snap["type"], "snapshot");
    assert_eq!(snap["seq"], 5);
    assert_eq!(
        snap["events"].as_array().unwrap().len(),
        5,
        "the open set after the missed ones"
    );
    // Not closed, and the new subscription works: the next transition is seq 6, once.
    events.publish(Change::Closed, person(1, T0 + 1, Some(T0 + MIN)));
    let v = run.peer.json().await;
    assert_eq!(
        (v["type"].as_str(), v["seq"].as_u64()),
        (Some("event"), Some(6))
    );
    assert!(run.peer.pending().is_none());
    assert_eq!(run.slots.open(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_lagging_camera_feed_also_resends_the_events_snapshot() {
    let events = FakeEvents::new();
    events.publish(Change::Opened, person(1, T0, None));
    let r = camera_rig();
    let mut run = start_with(r, Some(&events), Some(1));
    run.connected_with_events().await;
    run.peer.reading.send_replace(false);
    for (i, state) in [
        LinkState::Backoff,
        LinkState::Connecting,
        LinkState::Streaming,
    ]
    .into_iter()
    .enumerate()
    {
        run.rig
            .links
            .set("cam-a", state, 10 + i64::try_from(i).unwrap());
        tokio::time::sleep(POLL_EVERY * 2).await;
    }
    // A transition while the peer is not reading must be in the snapshot, not lost.
    events.publish(Change::Opened, person(2, T0 + MIN, None));
    run.peer.reading.send_replace(true);
    let mut kinds = Vec::new();
    loop {
        let v = run.peer.json().await;
        let done = v["type"] == "snapshot";
        kinds.push((v["type"].as_str().unwrap().to_owned(), v["seq"].as_u64()));
        if done {
            break;
        }
    }
    assert!(kinds.iter().any(|(t, _)| t == "resync"), "{kinds:?}");
    assert_eq!(kinds.last().unwrap(), &("snapshot".to_owned(), Some(2)));
}

#[tokio::test(start_paused = true)]
async fn a_fast_socket_is_not_resynced_while_a_slow_one_is() {
    let events = FakeEvents::with_capacity(2);
    let mut slow = start_with(camera_rig(), Some(&events), None);
    let mut fast = start_with(camera_rig(), Some(&events), None);
    slow.connected_with_events().await;
    fast.connected_with_events().await;
    for i in 1..=5 {
        // The fast socket reads each one before the next is published.
        events.publish(
            Change::Opened,
            person(i, T0 + i64::try_from(i).unwrap(), None),
        );
        let v = fast.peer.json().await;
        assert_eq!(v["type"], "event", "the fast socket was resynced at {i}");
    }
    assert_eq!(slow.peer.json().await["type"], "event");
}

/// Criterion 3 of the ticket, as amended: a lagging client gets `resync` and a fresh snapshot, and
/// `GET /events?from=<last seen started_at minus the longest event>` returns what it missed.
#[tokio::test(start_paused = true)]
async fn a_lagging_client_requeries_the_list_from_its_last_seen_time_and_gets_what_it_missed() {
    let events = FakeEvents::with_capacity(2);
    // History the client never held open: ended long before.
    events.store(person(1, T0 - 10 * MIN, Some(T0 - 9 * MIN)));
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    // The client sees event 2 open: its last seen `started_at` is T0.
    events.publish(Change::Opened, person(2, T0, None));
    let seen = run.peer.json().await;
    let last_seen = seen["event"]["started_at"].as_i64().unwrap();
    assert_eq!(last_seen, T0);
    // Then it misses events 3 to 7: each opened and closed within the burst.
    for i in 3..=7_i64 {
        let start = T0 + i * MIN;
        events.publish(
            Change::Opened,
            person(u64::try_from(i).unwrap(), start, None),
        );
        events.publish(
            Change::Closed,
            person(u64::try_from(i).unwrap(), start, Some(start + 1_000)),
        );
    }
    assert_eq!(run.peer.json().await["type"], "resync");
    let mut snapshot = None;
    while snapshot.is_none() {
        let v = run.peer.json().await;
        if v["type"] == "snapshot" {
            snapshot = Some(v);
        }
    }
    // The fresh snapshot holds the one event still open, and none of the closed ones.
    let snapshot = snapshot.unwrap();
    let open_ids: Vec<u64> = snapshot["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_u64().unwrap())
        .collect();
    assert_eq!(open_ids, [2]);
    // The re-query, as the ADR says: from the last seen start minus the longest event.
    let from = UnixMs::new(last_seen - MAX_EVENT_DURATION_MS)
        .unwrap()
        .to_utc_text();
    let (app, auth) = crate::tests::events::app(Some(&events));
    let (status, body) = crate::tests::events::get(&app, &auth, &format!("?from={from}")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    let got = crate::tests::events::ids(&body);
    // The cutoff is far enough back (the longest event) to reach event 1, which ended at
    // T0 - 9m: every event comes back, newest first, the missed ones 3 to 7 among them.
    assert_eq!(got, [7, 6, 5, 4, 3, 2, 1]);
    // A cutoff of T0 - 5m is later than event 1's end (T0 - 9m), so event 1 alone drops out.
    let late = UnixMs::new(T0 - 5 * MIN).unwrap().to_utc_text();
    let (_, body) = crate::tests::events::get(&app, &auth, &format!("?from={late}")).await;
    assert_eq!(crate::tests::events::ids(&body), [7, 6, 5, 4, 3, 2]);
}

#[tokio::test(start_paused = true)]
async fn shutdown_during_the_events_snapshot_closes_1001() {
    let events = FakeEvents::new();
    for i in 1..=3 {
        events.publish(Change::Opened, person(i, T0, None));
    }
    let (trigger, signal) = shutdown_channel();
    let (w, mut peer) = wire();
    let r = camera_rig();
    let slot = r.hub.slots.try_acquire(token("t"), 16, 4).unwrap();
    let s = settings(signal).with_event_port(EventSettings::new(events.clone()));
    let task = tokio::spawn(run(
        w,
        Arc::clone(&r.hub),
        slot,
        "e".to_owned(),
        s,
        always_valid(),
    ));
    for kind in ["hello", "camera_health", "storage_alert", "snapshot"] {
        assert_eq!(peer.json().await["type"], kind);
    }
    trigger.fire();
    peer.expect_close(close_code::AWAY).await;
    drop(task);
}

/// An `event` message is sent like every other: one that does not complete in 5 s drops the
/// socket without a close frame (the peer is not reading).
#[tokio::test(start_paused = true)]
async fn an_event_message_that_stalls_for_5_seconds_drops_the_socket_without_a_close_frame() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    run.peer.reading.send_replace(false);
    events.publish(Change::Opened, person(1, T0, None));
    let started = tokio::time::Instant::now();
    let (mut peer, slots) = run.ended().await;
    assert_eq!(started.elapsed(), SEND_TIMEOUT);
    assert_eq!(slots.open(), 0);
    assert!(peer.pending().is_none(), "a close frame was queued");
}

/// A send that fails (the peer is gone) ends the socket at once.
#[tokio::test(start_paused = true)]
async fn an_event_message_to_a_vanished_peer_ends_the_socket() {
    let events = FakeEvents::new();
    let mut run = start_with(camera_rig(), Some(&events), None);
    run.connected_with_events().await;
    let Running { peer, task, .. } = run;
    drop(peer);
    events.publish(Change::Opened, person(1, T0, None));
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the socket outlived its peer")
        .unwrap();
}

// ---- the forwarding task ---------------------------------------------------------------------

/// A port whose feed counts its drops: the socket's forwarding task owns the feed, so the feed
/// must go with the socket, however the socket ends.
#[derive(Clone)]
struct Watched {
    inner: FakeEvents,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
    /// A feed whose `recv` panics.
    panics: bool,
}

struct WatchedFeed {
    inner: crate::tests::events_fake::FakeFeed,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
    panics: bool,
}

impl Drop for WatchedFeed {
    fn drop(&mut self) {
        self.dropped
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl wardenlens_core::events::EventFeed for WatchedFeed {
    fn recv(
        &mut self,
    ) -> impl Future<
        Output = Result<wardenlens_core::events::Transition, wardenlens_core::events::FeedError>,
    > + Send {
        let panics = self.panics;
        let inner = &mut self.inner;
        async move {
            assert!(!panics, "a feed that panics");
            wardenlens_core::events::EventFeed::recv(inner).await
        }
    }
}

impl wardenlens_core::events::EventSubscribe for Watched {
    type Feed = WatchedFeed;
    fn subscribe(&self) -> wardenlens_core::events::Subscription<WatchedFeed> {
        let s = self.inner.subscribe();
        wardenlens_core::events::Subscription {
            feed: WatchedFeed {
                inner: s.feed,
                dropped: Arc::clone(&self.dropped),
                panics: self.panics,
            },
            seq: s.seq,
            open: s.open,
        }
    }
}

impl wardenlens_core::events::EventLister for Watched {
    fn list(
        &self,
        filter: &wardenlens_core::events::EventFilter,
        limit: wardenlens_core::events::EventLimit,
        cursor: Option<&wardenlens_core::events::EventCursor>,
    ) -> impl Future<
        Output = Result<
            wardenlens_core::events::EventPage,
            wardenlens_core::events::EventListError,
        >,
    > + Send {
        self.inner.list(filter, limit, cursor)
    }
    fn get(
        &self,
        id: wardenlens_core::events::EventId,
    ) -> impl Future<
        Output = Result<
            Option<wardenlens_core::events::Event>,
            wardenlens_core::events::EventListError,
        >,
    > + Send {
        self.inner.get(id)
    }
}

/// The feed is dropped when the socket ends, with no transition to wake the forwarding task: a
/// detached task would keep the subscription for as long as the service runs.
#[tokio::test(start_paused = true)]
async fn the_feed_is_dropped_when_the_socket_ends_without_waiting_for_a_transition() {
    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let port = Watched {
        inner: FakeEvents::new(),
        dropped: Arc::clone(&dropped),
        panics: false,
    };
    // The service stays up: a feed that ends because its sender went away would hide a task that
    // outlives the socket.
    let service = port.clone();
    let (trigger, signal) = shutdown_channel();
    let (w, mut peer) = wire();
    let r = camera_rig();
    let slot = r.hub.slots.try_acquire(token("t"), 16, 4).unwrap();
    let s = settings(signal).with_event_port(EventSettings::new(port));
    let task = tokio::spawn(run(
        w,
        Arc::clone(&r.hub),
        slot,
        "e".to_owned(),
        s,
        always_valid(),
    ));
    for kind in ["hello", "camera_health", "storage_alert", "snapshot"] {
        assert_eq!(peer.json().await["type"], kind);
    }
    assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 0);
    trigger.fire();
    peer.expect_close(close_code::AWAY).await;
    task.await.unwrap();
    // The abort is delivered when the runtime next polls the forwarding task: wait on that.
    for _ in 0..100 {
        if dropped.load(std::sync::atomic::Ordering::SeqCst) == 1 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(dropped.load(std::sync::atomic::Ordering::SeqCst), 1);
    drop(service);
}

/// A feed that panics ends the stream as a closed feed: the socket closes `1001`, it does not
/// resync (a resync would subscribe to the same feed again).
#[tokio::test(start_paused = true)]
async fn a_feed_that_panics_closes_the_socket_going_away() {
    let port = Watched {
        inner: FakeEvents::new(),
        dropped: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        panics: true,
    };
    let (w, mut peer) = wire();
    let r = camera_rig();
    let slot = r.hub.slots.try_acquire(token("t"), 16, 4).unwrap();
    let s = settings(ShutdownSignal::never()).with_event_port(EventSettings::new(port));
    let task = tokio::spawn(run(
        w,
        Arc::clone(&r.hub),
        slot,
        "e".to_owned(),
        s,
        always_valid(),
    ));
    for kind in ["hello", "camera_health", "storage_alert", "snapshot"] {
        assert_eq!(peer.json().await["type"], kind);
    }
    peer.expect_close(close_code::AWAY).await;
    task.await.unwrap();
}

/// A feed that answers from a script, counting its calls.
struct Scripted {
    script: std::collections::VecDeque<
        Result<wardenlens_core::events::Transition, wardenlens_core::events::FeedError>,
    >,
    calls: Arc<std::sync::atomic::AtomicUsize>,
    /// What to answer when the script is out: an endless stream of transitions.
    endless: bool,
}

impl crate::events::DynFeed for Scripted {
    fn recv(
        &mut self,
    ) -> std::pin::Pin<
        Box<
            dyn Future<
                    Output = Result<
                        wardenlens_core::events::Transition,
                        wardenlens_core::events::FeedError,
                    >,
                > + Send
                + '_,
        >,
    > {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let next = self.script.pop_front().unwrap_or_else(|| {
            if self.endless {
                Ok(transition(99))
            } else {
                // A feed called after `Closed` has no more to say; the test counts the call.
                Err(wardenlens_core::events::FeedError::Closed)
            }
        });
        Box::pin(std::future::ready(next))
    }
}

fn transition(seq: u64) -> wardenlens_core::events::Transition {
    wardenlens_core::events::Transition {
        seq,
        change: Change::Opened,
        event: person(1, T0, None),
    }
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

/// The stream hands over what the feed said in order: transitions, a lag and the transitions after
/// it, then `Closed`, and the feed is not called again after `Closed`.
#[tokio::test(start_paused = true)]
async fn the_event_stream_keeps_the_feeds_order_and_stops_calling_it_after_closed() {
    use wardenlens_core::events::FeedError;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let feed = Scripted {
        script: [
            Ok(transition(1)),
            Err(FeedError::Lagged(3)),
            Ok(transition(2)),
            Err(FeedError::Closed),
        ]
        .into(),
        calls: Arc::clone(&calls),
        endless: false,
    };
    let mut stream = crate::events_ws::session::EventStream::spawn(Box::new(feed));
    assert_eq!(stream.recv().await.map(|t| t.seq), Ok(1));
    assert_eq!(
        stream.recv().await.map(|t| t.seq),
        Err(FeedError::Lagged(3))
    );
    assert_eq!(stream.recv().await.map(|t| t.seq), Ok(2));
    assert_eq!(stream.recv().await.map(|t| t.seq), Err(FeedError::Closed));
    settle().await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
    // The task is gone: still `Closed`, and still no further call.
    assert_eq!(stream.recv().await.map(|t| t.seq), Err(FeedError::Closed));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);
}

/// A consumer that does not read holds the feed to a small bound: the stream takes at most
/// `EVENT_BUFFER` transitions ahead, plus the one the task is handing over, so a slow socket makes
/// the feed itself lag (and the socket resync) instead of the task buffering without limit.
#[tokio::test(start_paused = true)]
async fn an_unread_event_stream_pulls_only_a_bounded_number_of_transitions() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let feed = Scripted {
        script: std::collections::VecDeque::new(),
        calls: Arc::clone(&calls),
        endless: true,
    };
    let stream = crate::events_ws::session::EventStream::spawn(Box::new(feed));
    settle().await;
    let pulled = calls.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(pulled, crate::events_ws::session::EVENT_BUFFER + 1);
    drop(stream);
}
