//! The source task: forwarding, backpressure, cancel, permanent failure and the outage log.

use std::time::Duration;

use tokio::sync::mpsc;
use wardenlens_core::time::{DurationMs, MonoMs};
use wardenlens_ingest::{CancelToken, InstantClock};

use super::super::engine_task::Item;
use super::super::pump::{self, OutageLog};
use super::*;

fn lost_item() -> SourceItem {
    SourceItem::Lost {
        camera: cam("cam-a"),
        source: EventSource::Onvif,
        at: arrival(T0, 0),
    }
}

/// TEST-9: the log gate over its whole input space: first, inside the window, at the edge, after,
/// and a clock that went backwards.
#[test]
fn the_outage_log_admits_the_first_then_one_per_minute_with_the_held_count() {
    let m = MonoMs::from_millis;
    let mut log = OutageLog::default();
    assert_eq!(log.admit(m(1_000)), Some(0), "the first is logged");
    assert_eq!(log.admit(m(2_000)), None);
    assert_eq!(log.admit(m(60_999)), None, "one ms short of the window");
    assert_eq!(
        log.admit(m(61_000)),
        Some(2),
        "at the window: logged, with the two held back"
    );
    assert_eq!(log.admit(m(61_001)), None, "the window restarted");
    assert_eq!(
        log.admit(m(5)),
        Some(1),
        "a clock that went backwards is logged, not held forever"
    );
    let _ = DurationMs::from_secs(60);
}

#[tokio::test(start_paused = true)]
async fn items_are_forwarded_in_order_and_a_full_intake_pauses_only_this_source() {
    let (feed, source) = scripted();
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancelToken::new();
    let task = tokio::spawn(pump::run(
        source,
        (cam("cam-a"), EventSource::Onvif),
        tx,
        cancel.clone(),
        InstantClock::new(),
    ));
    for i in 0..3 {
        feed.send(Ok(SourceItem::Signal(signal(
            "cam-a",
            SignalState::Active,
            T0 + i,
            0,
        ))))
        .unwrap();
    }
    settle().await;
    // Capacity 1 and nobody reading: one item is in the queue and the source is parked on the
    // second send; the third is still unread by the pump.
    assert_eq!(rx.len(), 1);
    assert!(feed.send(Ok(lost_item())).is_ok());
    let mut walls = Vec::new();
    for _ in 0..3 {
        match rx.recv().await.unwrap() {
            Item::Source(SourceItem::Signal(s)) => walls.push(s.at.wall.as_i64() - T0),
            other @ (Item::Source(_) | Item::Ended { .. }) => panic!("{other:?}"),
        }
    }
    assert_eq!(walls, [0, 1, 2], "in order, nothing lost");
    assert!(matches!(
        rx.recv().await.unwrap(),
        Item::Source(SourceItem::Lost { .. })
    ));
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_permanent_failure_reports_the_source_ended_and_stops() {
    let (feed, source) = scripted();
    let (tx, mut rx) = mpsc::channel(4);
    let task = tokio::spawn(pump::run(
        source,
        (cam("cam-a"), EventSource::Onvif),
        tx,
        CancelToken::new(),
        InstantClock::new(),
    ));
    feed.send(Err(SourceError::CredentialsRefused)).unwrap();
    match rx.recv().await.unwrap() {
        Item::Ended { camera, source } => {
            assert_eq!((camera.as_str(), source), ("cam-a", EventSource::Onvif));
        }
        other @ Item::Source(_) => panic!("{other:?}"),
    }
    task.await.unwrap();
    assert!(
        rx.recv().await.is_none(),
        "the task ended and dropped its sender"
    );
}

#[tokio::test(start_paused = true)]
async fn cancel_ends_a_source_that_is_waiting_or_blocked_on_a_full_intake() {
    // Waiting inside `next`.
    let (_feed, source) = scripted();
    let (tx, _rx) = mpsc::channel(1);
    let cancel = CancelToken::new();
    let task = tokio::spawn(pump::run(
        source,
        (cam("cam-a"), EventSource::Onvif),
        tx,
        cancel.clone(),
        InstantClock::new(),
    ));
    settle().await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();

    // Blocked on a full intake nobody reads.
    let (feed, source) = scripted();
    let (tx, rx) = mpsc::channel(1);
    let cancel = CancelToken::new();
    let task = tokio::spawn(pump::run(
        source,
        (cam("cam-a"), EventSource::Onvif),
        tx,
        cancel.clone(),
        InstantClock::new(),
    ));
    for i in 0..3 {
        feed.send(Ok(SourceItem::Signal(signal(
            "cam-a",
            SignalState::Active,
            T0 + i,
            0,
        ))))
        .unwrap();
    }
    settle().await;
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    drop(rx);
}

#[tokio::test(start_paused = true)]
async fn a_closed_intake_ends_the_source() {
    let (feed, source) = scripted();
    let (tx, rx) = mpsc::channel(1);
    drop(rx);
    let task = tokio::spawn(pump::run(
        source,
        (cam("cam-a"), EventSource::Onvif),
        tx,
        CancelToken::new(),
        InstantClock::new(),
    ));
    feed.send(Ok(lost_item())).unwrap();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}
