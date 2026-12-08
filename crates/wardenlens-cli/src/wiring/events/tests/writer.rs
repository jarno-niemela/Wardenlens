//! The writer: batching, the retry policy, permanent errors, the in-flight ids and the drain.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use wardenlens_ingest::CancelToken;

use super::super::hub::Hub;
use super::super::writer::{self, BATCH_MAX, Settings, WriterCounters};
use super::*;

struct Rig {
    hub: Arc<Hub>,
    store: Arc<FakeStore>,
    stop: CancelToken,
    task: tokio::task::JoinHandle<WriterCounters>,
}

fn rig(store: Arc<FakeStore>) -> Rig {
    let hub = Arc::new(Hub::new());
    let stop = CancelToken::new();
    let task = tokio::spawn(writer::run(
        Arc::clone(&store),
        Arc::clone(&hub),
        Settings::default(),
        stop.clone(),
    ));
    Rig {
        hub,
        store,
        stop,
        task,
    }
}

impl Rig {
    async fn finish(self) -> WriterCounters {
        self.stop.cancel();
        tokio::time::timeout(Duration::from_secs(60), self.task)
            .await
            .expect("the writer stops")
            .unwrap()
    }
}

fn ids(call: &[EventId]) -> Vec<u64> {
    call.iter().map(|i| i.get()).collect()
}

#[tokio::test(start_paused = true)]
async fn the_entries_of_one_step_are_one_transaction_in_order() {
    let r = rig(FakeStore::with(|_| {}));
    r.hub
        .publish(vec![opened(1, 1), opened(2, 2), opened(3, 3)]);
    tokio::time::sleep(Duration::from_millis(60)).await;
    let calls = r.store.state(|s| s.calls.clone());
    assert_eq!(calls.len(), 1, "one apply_batch call, not three: {calls:?}");
    assert_eq!(ids(&calls[0]), [1, 2, 3]);
    assert!(r.store.row(2).is_some());
    assert!(r.hub.queue_idle(), "and the ids are no longer in flight");
    r.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_batch_holds_at_most_256_entries() {
    let r = rig(FakeStore::with(|_| {}));
    let n = u64::try_from(BATCH_MAX).unwrap() + 44;
    r.hub.publish((1..=n).map(|i| opened(i, i)).collect());
    tokio::time::sleep(Duration::from_millis(60)).await;
    let sizes: Vec<usize> = r.store.state(|s| s.calls.iter().map(Vec::len).collect());
    assert_eq!(sizes, [BATCH_MAX, 44]);
    r.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_transient_failure_retries_the_same_batch_with_a_doubling_backoff() {
    let r = rig(FakeStore::with(|s| s.fail_next = 2));
    let t0 = Instant::now();
    r.hub.publish(vec![opened(1, 1), closed(2, 2)]);
    // The gather ends at 50 ms; the failures wait 100 ms and 200 ms; the third attempt succeeds.
    for _ in 0..200 {
        if r.store.row(2).is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let waited = t0.elapsed();
    assert!(
        waited >= Duration::from_millis(50 + 100 + 200) && waited < Duration::from_millis(500),
        "{waited:?}"
    );
    let calls = r.store.state(|s| s.calls.clone());
    assert_eq!(calls.len(), 3, "two failures and the success: {calls:?}");
    assert!(
        calls.iter().all(|c| ids(c) == [1, 2]),
        "always the same batch"
    );
    r.finish().await;
}

#[tokio::test(start_paused = true)]
async fn an_opened_is_dropped_after_three_failures_but_a_closed_is_retried_for_good() {
    let r = rig(FakeStore::with(|s| s.mode = Some(Mode::Down)));
    r.hub.publish(vec![opened(1, 1), closed(2, 2)]);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let calls = r.store.state(|s| s.calls.clone());
    assert_eq!(ids(&calls[0]), [1, 2]);
    assert_eq!(ids(&calls[1]), [1, 2]);
    assert_eq!(ids(&calls[2]), [1, 2], "an Opened gets three attempts");
    assert_eq!(ids(&calls[3]), [2], "the third failure drops it");
    assert!(
        calls[4..].iter().all(|c| ids(c) == [2]),
        "the Closed goes on"
    );
    assert!(calls.len() > 5, "retried for good: {}", calls.len());
    r.store.set_mode(Mode::Ok);
    tokio::time::sleep(Duration::from_secs(40)).await;
    assert!(
        r.store.row(2).is_some(),
        "the Closed lands when the store is back"
    );
    assert!(r.store.row(1).is_none(), "the dropped Opened never does");
    let counters = r.finish().await;
    assert_eq!(counters.dropped_after_retries, 1);
}

#[tokio::test(start_paused = true)]
async fn a_permanent_failure_drops_only_the_offender_and_applies_the_rest() {
    let r = rig(FakeStore::with(|s| s.permanent = vec![eid(2)]));
    r.hub
        .publish(vec![opened(1, 1), opened(2, 2), opened(3, 3)]);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(r.store.row(1).is_some() && r.store.row(3).is_some());
    assert!(r.store.row(2).is_none());
    assert!(
        r.hub.queue_idle(),
        "the dropped entry is no longer in flight either"
    );
    let counters = r.finish().await;
    assert_eq!(counters.permanent_errors, 1);
}

#[tokio::test(start_paused = true)]
async fn an_id_is_in_flight_while_its_write_is_pending() {
    // W7: the sweep must keep a row whose write has been taken but not committed.
    let r = rig(FakeStore::with(|s| s.mode = Some(Mode::Stall)));
    r.hub.publish(vec![opened(1, 1)]);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(r.hub.queued(), 0, "the writer took it");
    r.hub.publish(vec![closed(2, 1)]);
    // Open set no longer has it; the queue has the close and the in-flight set has the open.
    assert!(r.hub.keep_ids().into_iter().any(|i| i.get() == 1));
    assert!(!r.hub.queue_idle());
    // Stopping with a store that never answers still ends, at the drain deadline.
    let counters = r.finish().await;
    assert!(counters.lost_at_stop >= 1, "{counters:?}");
}

#[tokio::test(start_paused = true)]
async fn at_stop_the_writer_drains_the_queue_before_it_returns() {
    let r = rig(FakeStore::with(|_| {}));
    r.hub.publish(vec![opened(1, 1), closed(2, 2)]);
    // No time passes: the stop comes before the batch window ends.
    let (store, hub) = (Arc::clone(&r.store), Arc::clone(&r.hub));
    let counters = r.finish().await;
    assert!(store.row(1).is_some() && store.row(2).is_some());
    assert!(hub.queue_idle());
    assert_eq!(counters, WriterCounters::default());
}

#[tokio::test(start_paused = true)]
async fn at_stop_a_dead_store_costs_at_most_the_drain_grace_and_the_loss_is_counted() {
    let r = rig(FakeStore::with(|s| s.mode = Some(Mode::Down)));
    r.hub.publish(vec![closed(1, 1), closed(2, 2)]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let t0 = Instant::now();
    let counters = r.finish().await;
    let took = t0.elapsed();
    assert!(
        took <= Settings::default().drain_grace + Duration::from_millis(1),
        "{took:?}"
    );
    assert_eq!(counters.lost_at_stop, 2);
}

#[tokio::test(start_paused = true)]
async fn a_head_that_keeps_failing_is_loud_after_ten_failures_and_not_before() {
    let capture = crate::wiring::ui::tests::Capture::default();
    let _guard = tracing::subscriber::set_default(capture.subscriber());
    let r = rig(FakeStore::with(|s| s.mode = Some(Mode::Down)));
    r.hub.publish(vec![closed(1, 1)]);
    // Failures at 50 ms, then +100, +200, +400, +800, ...: the ninth is at about 25 s.
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert!(
        !capture.text().contains("events_store_stuck"),
        "{}",
        capture.text()
    );
    tokio::time::sleep(Duration::from_secs(50)).await;
    assert!(
        capture.text().contains("events_store_stuck"),
        "{}",
        capture.text()
    );
    r.finish().await;
}

#[tokio::test(start_paused = true)]
async fn the_writer_waits_for_work_without_a_timer() {
    // Nothing queued: no call, however long it waits.
    let r = rig(FakeStore::with(|_| {}));
    tokio::time::sleep(Duration::from_secs(3600)).await;
    assert!(r.store.state(|s| s.calls.is_empty()));
    r.finish().await;
}

#[tokio::test(start_paused = true)]
async fn a_permanent_failure_is_isolated_during_the_drain_too() {
    let r = rig(FakeStore::with(|s| s.permanent = vec![eid(2)]));
    r.hub
        .publish(vec![opened(1, 1), closed(2, 2), opened(3, 3)]);
    let (store, hub) = (Arc::clone(&r.store), Arc::clone(&r.hub));
    // Stopped before the batch window ends: the drain (with its deadline) does the writing.
    let counters = r.finish().await;
    assert!(store.row(1).is_some() && store.row(3).is_some());
    assert!(store.row(2).is_none());
    assert_eq!(counters.permanent_errors, 1);
    assert!(hub.queue_idle());
}
