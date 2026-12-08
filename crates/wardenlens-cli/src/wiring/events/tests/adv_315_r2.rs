//! Adversary tests for #315 (round 2): the writer's one-drain-grace bound on the permanent-error
//! (isolation) path, and no store call started after the drain deadline. Paused tokio time only
//! (TEST-5): no real clock decides anything.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::Duration;

use tokio::time::Instant;
use wardenlens_ingest::CancelToken;

use super::super::hub::Hub;
use super::super::writer::{self, Settings};
use super::*;

/// A store whose batch call is refused for good (so the writer isolates the entries) and whose
/// single-entry call never answers once `stall_single` is set. Each call records the paused time
/// at which it was started.
#[derive(Default)]
struct Isolating {
    stall_single: AtomicBool,
    /// Whether `apply_batch` takes 3 s (paused time) before it refuses.
    slow_batch: AtomicBool,
    /// The (paused) instants at which each call was started, with its kind.
    started: Mutex<Vec<(&'static str, Instant)>>,
}

impl Isolating {
    fn starts(&self) -> Vec<(&'static str, Instant)> {
        self.started.lock().unwrap().clone()
    }
}

impl EventStore for Isolating {
    type Error = FakeError;

    async fn apply(&self, _t: &Transition) -> Result<(), FakeError> {
        self.started.lock().unwrap().push(("apply", Instant::now()));
        if self.stall_single.load(AtomicOrdering::SeqCst) {
            std::future::pending::<()>().await;
        }
        // Each single write takes 1 s (paused time), like a write waiting on the index lock.
        tokio::time::sleep(Duration::from_secs(1)).await;
        Ok(())
    }

    async fn apply_batch<'a>(&'a self, _batch: &'a [Transition]) -> Result<(), FakeError> {
        self.started.lock().unwrap().push(("batch", Instant::now()));
        if self.slow_batch.load(AtomicOrdering::SeqCst) {
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        Err(FakeError(true))
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait fixes the async signature; this port answers at once"
    )]
    async fn touch(&self, _ids: &[EventId], _at: UnixMs) -> Result<(), FakeError> {
        Ok(())
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait fixes the async signature; this port answers at once"
    )]
    async fn recover_open(&self, _now: UnixMs) -> Result<u64, FakeError> {
        Ok(0)
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait fixes the async signature; this port answers at once"
    )]
    async fn sweep_orphans(&self, _keep: &[EventId], _now: UnixMs) -> Result<u64, FakeError> {
        Ok(0)
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait fixes the async signature; this port answers at once"
    )]
    async fn next_id(&self) -> Result<EventId, FakeError> {
        Ok(eid(1))
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the trait fixes the async signature; this port answers at once"
    )]
    async fn prune(&self, _p: &PrunePolicy, _now: UnixMs) -> Result<PruneReport, FakeError> {
        Ok(PruneReport::default())
    }
}

/// The module documentation of `events` (step 4): "the writer drains the queue (all of it bounded
/// by **one** drain grace, computed when the stop is first seen)". A stop that arrives while the
/// writer is isolating a refused batch entry by entry, against a store that has stopped answering,
/// must still end within about one grace: `isolate` has no deadline before the stop, and it never
/// looks at the stop token, so here the writer never stops at all.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_isolation_of_a_refused_batch_costs_at_most_one_drain_grace() {
    let store = Arc::new(Isolating::default());
    store.stall_single.store(true, AtomicOrdering::SeqCst);
    let hub = Arc::new(Hub::new());
    let stop = CancelToken::new();
    let settings = Settings::default();
    let task = tokio::spawn(writer::run(
        Arc::clone(&store),
        Arc::clone(&hub),
        settings,
        stop.clone(),
    ));
    hub.publish(vec![closed(1, 1), closed(2, 2), closed(3, 3)]);
    // The gather window passes, the batch is refused for good and the isolation starts: its first
    // single write never answers.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let starts = store.starts();
    assert_eq!(
        starts.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        ["batch", "apply"],
        "the rig reached the isolation: {starts:?}"
    );
    let t0 = Instant::now();
    stop.cancel();
    // Paused time: the timeout below is reached by auto-advance, not by a real clock.
    let bound = settings.drain_grace + Duration::from_secs(1);
    let ended = tokio::time::timeout(Duration::from_secs(600), task).await;
    let took = t0.elapsed();
    assert!(
        ended.is_ok() && took <= bound,
        "the writer's stop took {took:?} (ended: {}); one drain grace is {:?}",
        ended.is_ok(),
        settings.drain_grace
    );
}

/// The drain deadline is a deadline: once it has passed, the writer starts no further store call.
/// A real store (`SharedIndex`) runs each call on the blocking pool, where an abandoned call is not
/// cancelled: a call started after the deadline is a write transaction begun after the service was
/// told its time was up, which then commits (or not) detached while it is reported as lost.
///
/// Here the first batch stalls past the deadline; the 44 entries left are then sent to the store
/// in a second call that starts after the deadline has already passed.
#[tokio::test(start_paused = true)]
async fn no_batch_is_started_after_the_drain_deadline_has_passed() {
    let store = FakeStore::with(|s| s.mode = Some(Mode::Stall));
    let hub = Arc::new(Hub::new());
    let stop = CancelToken::new();
    let settings = Settings::default();
    let task = tokio::spawn(writer::run(
        Arc::clone(&store),
        Arc::clone(&hub),
        settings,
        stop.clone(),
    ));
    hub.publish((1..=300).map(|i| closed(i, i)).collect());
    settle().await;
    assert_eq!(
        store.state(|s| s.calls.len()),
        1,
        "the first batch is in flight"
    );
    stop.cancel();
    let counters = tokio::time::timeout(Duration::from_secs(600), task)
        .await
        .expect("the writer stops")
        .unwrap();
    let calls: Vec<usize> = store.state(|s| s.calls.iter().map(Vec::len).collect());
    assert_eq!(counters.lost_at_stop, 300, "everything is reported lost");
    assert_eq!(
        calls,
        [256],
        "no store call may start after the drain deadline: {calls:?}"
    );
}

/// The same rule on the isolation path: a refused batch is isolated entry by entry; once the drain
/// deadline has passed no further single write may start (each would be a detached transaction on
/// the real store).
#[tokio::test(start_paused = true)]
async fn the_isolation_starts_no_single_write_after_the_drain_deadline() {
    let store = Arc::new(Isolating::default());
    // The batch takes 3 s and is then refused: a stop in the meantime starts the deadline, and
    // the isolation (1 s per entry) runs under it.
    store.slow_batch.store(true, AtomicOrdering::SeqCst);
    let hub = Arc::new(Hub::new());
    let stop = CancelToken::new();
    let settings = Settings::default();
    let task = tokio::spawn(writer::run(
        Arc::clone(&store),
        Arc::clone(&hub),
        settings,
        stop.clone(),
    ));
    hub.publish((1..=20).map(|i| closed(i, i)).collect());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(store.starts().len(), 1, "the batch is in flight");
    let t0 = Instant::now();
    stop.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(600), task)
        .await
        .expect("the writer stops");
    let deadline = t0 + settings.drain_grace;
    let late: Vec<_> = store
        .starts()
        .into_iter()
        .filter(|(_, at)| *at >= deadline)
        .collect();
    assert!(
        late.is_empty(),
        "{} store calls started at or after the drain deadline: {late:?}",
        late.len()
    );
}
