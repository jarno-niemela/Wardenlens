//! The hub: open set, `seq`, broadcast and write queue change together (ADR 0007 sections 2 and 6).

use std::time::Duration;

use wardenlens_core::events::{EventFeed, EventSubscribe, FeedError};

use super::super::hub::Hub;
use super::*;

async fn next_now(feed: &mut BroadcastFeed) -> Option<Result<Transition, FeedError>> {
    tokio::time::timeout(Duration::ZERO, feed.recv()).await.ok()
}

fn open_ids(sub: &Subscription<BroadcastFeed>) -> Vec<u64> {
    sub.open.iter().map(|e| e.id().get()).collect()
}

#[tokio::test(start_paused = true)]
async fn a_step_updates_the_open_set_the_seq_the_feed_and_the_queue_together() {
    let hub = Hub::new();
    let mut before = hub.subscribe();
    hub.publish(vec![opened(1, 1), opened(2, 2), closed(3, 1)]);
    // The open set after the step: id 2 only, at seq 3.
    let after = hub.subscribe();
    assert_eq!((after.seq, open_ids(&after)), (3, vec![2]));
    // A subscriber from before the step sees every transition of it, in order.
    let seen: Vec<u64> = vec![
        before.feed.recv().await.unwrap().seq,
        before.feed.recv().await.unwrap().seq,
        before.feed.recv().await.unwrap().seq,
    ];
    assert_eq!(seen, [1, 2, 3]);
    // The queue holds one entry per id, id 1 coalesced to its close.
    assert_eq!(hub.queued(), 2);
    let batch = hub.take_batch(10);
    assert_eq!(batch[0].change, Change::Closed);
}

/// W13: a snapshot never misses or repeats a transition of the feed that comes with it.
#[tokio::test(start_paused = true)]
async fn a_subscription_is_consistent_with_its_feed_whenever_it_is_taken() {
    let hub = Hub::new();
    let steps = [
        vec![opened(1, 1), opened(2, 2)],
        vec![closed(3, 1), opened(4, 3)],
        vec![closed(5, 2)],
    ];
    for cut in 0..=steps.len() {
        let hub_cut = Hub::new();
        for step in &steps[..cut] {
            hub_cut.publish(step.clone());
        }
        let mut sub = hub_cut.subscribe();
        for step in &steps[cut..] {
            hub_cut.publish(step.clone());
        }
        // Replay: the snapshot plus the feed must equal the final open set.
        let mut open: std::collections::BTreeSet<u64> = open_ids(&sub).into_iter().collect();
        let mut last = sub.seq;
        while let Some(Ok(t)) = next_now(&mut sub.feed).await {
            assert_eq!(t.seq, last + 1, "cut {cut}: no gap and no repeat");
            last = t.seq;
            if t.change == Change::Closed {
                open.remove(&t.event.id().get());
            } else {
                open.insert(t.event.id().get());
            }
        }
        let want: Vec<u64> = hub_cut
            .subscribe()
            .open
            .iter()
            .map(|e| e.id().get())
            .collect();
        assert_eq!(open.into_iter().collect::<Vec<_>>(), want, "cut {cut}");
    }
    drop(hub);
}

#[tokio::test(start_paused = true)]
async fn the_snapshot_is_rebuilt_only_after_a_change() {
    let hub = Hub::new();
    hub.publish(vec![opened(1, 1)]);
    let a = hub.subscribe();
    let b = hub.subscribe();
    assert!(
        Arc::ptr_eq(&a.open, &b.open),
        "nothing changed: an Arc clone"
    );
    hub.publish(vec![opened(2, 2)]);
    let c = hub.subscribe();
    assert!(!Arc::ptr_eq(&a.open, &c.open), "a change rebuilds");
    assert_eq!(open_ids(&c), [1, 2]);
    assert_eq!(open_ids(&a), [1], "an old snapshot is unchanged");
}

#[tokio::test(start_paused = true)]
async fn a_slow_subscriber_sees_lagged_and_then_goes_on() {
    let hub = Hub::with_capacity(2);
    let mut sub = hub.subscribe();
    hub.publish((1..=5).map(|i| opened(i, i)).collect());
    match sub.feed.recv().await {
        Err(FeedError::Lagged(n)) => assert_eq!(n, 3),
        other => panic!("{other:?}"),
    }
    assert_eq!(sub.feed.recv().await.unwrap().seq, 4);
    assert_eq!(sub.feed.recv().await.unwrap().seq, 5);
}

#[tokio::test(start_paused = true)]
async fn close_ends_every_feed_after_what_was_sent_and_a_later_subscribe_is_closed() {
    let hub = Hub::new();
    let mut sub = hub.subscribe();
    hub.publish(vec![opened(1, 1)]);
    hub.close();
    assert_eq!(sub.feed.recv().await.unwrap().seq, 1);
    assert_eq!(sub.feed.recv().await.unwrap_err(), FeedError::Closed);
    let mut late = hub.subscribe();
    assert_eq!(late.feed.recv().await.unwrap_err(), FeedError::Closed);
    // A publish after the close still updates the open set and queue (the shutdown order closes
    // the feeds after the last step; this is the safe behaviour if one came late).
    hub.publish(vec![opened(2, 2)]);
    assert_eq!(hub.queued(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_sweep_keeps_open_queued_and_in_flight_ids_in_one_read() {
    let hub = Hub::new();
    hub.publish(vec![opened(1, 1), opened(2, 2), opened(3, 3)]);
    // Id 1 is taken by the writer (in flight) and then closed: the close is queued.
    let batch = hub.take_batch(1);
    assert_eq!(batch.len(), 1);
    hub.publish(vec![closed(4, 1)]);
    let mut keep: Vec<u64> = hub.keep_ids().into_iter().map(EventId::get).collect();
    keep.sort_unstable();
    keep.dedup();
    assert_eq!(keep, [1, 2, 3], "1 is queued (its close), 2 and 3 are open");
    hub.finish(batch.iter().map(|t| t.event.id()));
    // Drain the queue: only the open set protects 2 and 3 now.
    let rest = hub.take_batch(10);
    hub.finish(rest.iter().map(|t| t.event.id()));
    let mut keep: Vec<u64> = hub.keep_ids().into_iter().map(EventId::get).collect();
    keep.sort_unstable();
    assert_eq!(keep, [2, 3]);
}

#[tokio::test(start_paused = true)]
async fn a_publish_wakes_the_writer_and_an_empty_step_does_not() {
    let hub = Hub::new();
    hub.publish(Vec::new());
    assert!(
        tokio::time::timeout(Duration::from_secs(1), hub.queued_wake())
            .await
            .is_err(),
        "an empty step stores no wake"
    );
    hub.publish(vec![opened(1, 1)]);
    tokio::time::timeout(Duration::ZERO, hub.queued_wake())
        .await
        .expect("the wake was stored before anyone waited");
}

/// A late verdict reaches the feed and the queue, and the event stays closed for a new subscriber,
/// the heartbeat and the sweep.
#[tokio::test(start_paused = true)]
async fn a_late_verdict_is_published_and_never_reopens_the_event() {
    let hub = Hub::new();
    let mut sub = hub.subscribe();
    hub.publish(vec![opened(1, 1), closed(2, 1)]);
    let batch = hub.take_batch(10);
    hub.finish(batch.iter().map(|t| t.event.id()));
    hub.publish(vec![late(3, 1)]);
    let after = hub.subscribe();
    assert_eq!((after.seq, open_ids(&after)), (3, vec![]));
    assert_eq!(hub.open_ids(), []);
    for want in [Change::Opened, Change::Closed, Change::Updated] {
        assert_eq!(sub.feed.recv().await.unwrap().change, want);
    }
    assert_eq!(hub.take_batch(10), [late(3, 1)]);
    hub.finish([eid(1)]);
    assert_eq!(hub.keep_ids(), []);
}
