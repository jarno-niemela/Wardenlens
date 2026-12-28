//! The writer task (ADR 0007 section 6): the only task that applies queued transitions to the
//! store. It takes up to [`BATCH_MAX`] entries (after [`Settings::batch_window`] of gathering) and
//! applies them in **one** transaction, recording their ids as in flight until the commit
//! returns, so the orphan sweep never closes a row whose `Closed` is on its way.
//!
//! **Errors.** A transient failure (busy, I/O, no permit by the deadline) retries the same batch
//! with a backoff of 100 ms doubling to 30 s: forever for a closed event (its `Closed`, or a late
//! verdict that may carry it), three times for an open one (then dropped and counted; the `Closed`
//! upserts the row). A permanent failure (a constraint, a refused conversion) is isolated: the
//! entries are applied one by one, the offender is dropped and counted, and the rest go on. A head
//! that fails ten times or for 30 s is logged at `error` (`events_store_stuck`) on every further
//! failure, so a `Closed` retried "forever" is never silent.
//!
//! **Stop.** When the stop token fires the writer drains: it keeps applying until the queue is
//! empty or [`Settings::drain_grace`] has passed, then reports what it could not write.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use wardenlens_core::events::{EventId, EventStore, Transition};
use wardenlens_ingest::CancelToken;

use super::after;
use super::hub::Hub;

/// Most entries applied in one transaction.
pub(crate) const BATCH_MAX: usize = 256;
/// Attempts the write of an open event gets before it is dropped.
const OPEN_ATTEMPTS: u32 = 3;
/// Failures of one head after which the stuck error is raised.
const STUCK_AFTER: u32 = 10;
/// Time after which a failing head is stuck.
const STUCK_FOR: Duration = Duration::from_secs(30);

/// What the writer drops, since it started. Every field only grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct WriterCounters {
    /// Writes of open events dropped after [`OPEN_ATTEMPTS`] transient failures.
    pub(crate) dropped_after_retries: u64,
    /// Entries the store refused for good (`events_store_permanent_errors`).
    pub(crate) permanent_errors: u64,
    /// Entries still unwritten when the drain ran out of time.
    pub(crate) lost_at_stop: u64,
}

/// The writer's timing.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Settings {
    /// How long the writer gathers entries after the first one.
    pub(crate) batch_window: Duration,
    /// The first retry delay; it doubles to `retry_cap`.
    pub(crate) retry_first: Duration,
    pub(crate) retry_cap: Duration,
    /// How long the drain at stop may take.
    pub(crate) drain_grace: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            batch_window: Duration::from_millis(50),
            retry_first: Duration::from_millis(100),
            retry_cap: Duration::from_secs(30),
            drain_grace: Duration::from_secs(5),
        }
    }
}

/// What the writer carries from one call to the next. `deadline` is the drain deadline, computed
/// **once**, when the first call that sees the stop starts it, and shared by every flush, retry and
/// isolation after it, so the whole drain costs one [`Settings::drain_grace`] however many
/// batches or loop exits it spans.
#[derive(Debug, Default)]
struct Drain {
    counters: WriterCounters,
    /// The queue's drops already reported.
    seen: super::queue::QueueCounters,
    deadline: Option<Instant>,
}

/// Applies queued transitions until `stop` fires, then drains. Returns what it dropped.
pub(crate) async fn run<S>(
    store: Arc<S>,
    hub: Arc<Hub>,
    settings: Settings,
    stop: CancelToken,
) -> WriterCounters
where
    S: EventStore + Send + Sync + 'static,
    S::Error: Send + Fault,
{
    let mut st = Drain::default();
    loop {
        // A pending wake is a stored permit: whatever was queued before this wait is not missed.
        let woke = tokio::select! {
            biased;
            () = stop.cancelled() => false,
            () = hub.queued_wake() => true,
        };
        if !woke {
            break;
        }
        if hub.queued() < BATCH_MAX {
            tokio::time::sleep(settings.batch_window).await;
        }
        flush(&*store, &hub, &settings, &stop, &mut st).await;
        report_drops(hub.queue_counters(), &mut st.seen);
    }
    flush(&*store, &hub, &settings, &stop, &mut st).await;
    report_drops(hub.queue_counters(), &mut st.seen);
    let left = u64::try_from(hub.queued()).unwrap_or(u64::MAX);
    if left > 0 {
        st.counters.lost_at_stop = st.counters.lost_at_stop.saturating_add(left);
        tracing::error!(
            entries = left,
            "event writes were not persisted before the service stopped"
        );
    }
    st.counters
}

/// Which drops are new since `seen` (overflow, lost closes); `seen` becomes `now`.
pub(crate) fn new_drops(
    now: super::queue::QueueCounters,
    seen: &mut super::queue::QueueCounters,
) -> (bool, bool) {
    let new = (
        now.write_overflow > seen.write_overflow,
        now.lost_closed > seen.lost_closed,
    );
    *seen = now;
    new
}

/// Logs what the queue dropped since the last look, once per increase: a drop is never silent
/// (ADR 0007 section 6: `events_write_overflow`, and `events_lost_closed` as a health error).
fn report_drops(now: super::queue::QueueCounters, seen: &mut super::queue::QueueCounters) {
    let (overflow, lost) = new_drops(now, seen);
    if overflow {
        tracing::warn!(
            dropped = now.write_overflow,
            "events_write_overflow: the write queue is full; an event is stored when it closes"
        );
    }
    if lost {
        tracing::error!(
            health = "events_lost_closed",
            dropped = now.lost_closed,
            "the write queue is at its ceiling; a closed event was dropped"
        );
    }
}

/// What the writer needs to know of a store error.
pub(crate) trait Fault {
    /// Retrying the same call cannot succeed.
    fn is_permanent(&self) -> bool;
}

impl Fault for super::super::index::EventStoreError {
    fn is_permanent(&self) -> bool {
        Self::is_permanent(*self)
    }
}

/// Applies batches until the queue is idle.
async fn flush<S>(store: &S, hub: &Hub, settings: &Settings, stop: &CancelToken, st: &mut Drain)
where
    S: EventStore + Sync,
    S::Error: Send + Fault,
{
    loop {
        // No store call starts once the drain deadline has passed: what is queued is counted as
        // lost by the caller.
        if st.deadline.is_some_and(|d| Instant::now() >= d) {
            return;
        }
        let batch = hub.take_batch(BATCH_MAX);
        if batch.is_empty() {
            return;
        }
        let ids: Vec<EventId> = batch.iter().map(|t| t.event.id()).collect();
        let ok = write_batch(store, hub, batch, (settings, stop), st).await;
        hub.finish(ids);
        if !ok {
            // The drain ran out of time: what is left is counted by the caller.
            return;
        }
    }
}

/// Applies `batch` with the retry policy. `false` when the stop deadline passed first.
async fn write_batch<S>(
    store: &S,
    hub: &Hub,
    mut batch: Vec<Transition>,
    (settings, stop): (&Settings, &CancelToken),
    st: &mut Drain,
) -> bool
where
    S: EventStore + Sync,
    S::Error: Send + Fault,
{
    let (mut failures, mut delay, first_failure) = (0_u32, settings.retry_first, Instant::now());
    loop {
        // One future for the whole attempt: a stop that arrives while the store is slow starts the
        // drain deadline but does not abandon the call, which may be about to commit.
        let applied = bounded(
            store.apply_batch(&batch),
            stop,
            &mut st.deadline,
            settings.drain_grace,
        )
        .await;
        let Some(applied) = applied else {
            return lose(&batch, &mut st.counters);
        };
        let Err(error) = applied else {
            return true;
        };
        // The queue may have dropped entries while the store was down: say so now, not after the
        // store is back (ADR 0007 section 6).
        report_drops(hub.queue_counters(), &mut st.seen);
        if error.is_permanent() {
            batch = isolate(store, batch, (settings, stop), st).await;
            if batch.is_empty() {
                return true;
            }
        } else {
            failures = failures.saturating_add(1);
            let before = batch.len();
            batch.retain(|t| !t.event.is_open() || failures < OPEN_ATTEMPTS);
            let dropped = u64::try_from(before.saturating_sub(batch.len())).unwrap_or(u64::MAX);
            if dropped > 0 {
                st.counters.dropped_after_retries =
                    st.counters.dropped_after_retries.saturating_add(dropped);
                tracing::warn!(
                    dropped,
                    total = st.counters.dropped_after_retries,
                    error = %error,
                    "an opened or updated event write was dropped after its retries; the event's close stores the row"
                );
            }
            if batch.is_empty() {
                return true;
            }
        }
        if is_stuck(failures, first_failure.elapsed()) {
            tracing::error!(
                health = "events_store_stuck",
                failures,
                entries = batch.len(),
                error = %error,
                "the event store keeps refusing the writer's head batch"
            );
        } else {
            tracing::warn!(
                failures,
                entries = batch.len(),
                error = %error,
                "event store write failed; retrying"
            );
        }
        if !wait_to_retry(delay, stop, &mut st.deadline, settings).await {
            return lose(&batch, &mut st.counters);
        }
        delay = delay.saturating_mul(2).min(settings.retry_cap);
    }
}

/// Whether a head that has failed `failures` times over `failing_for` is stuck: ten failures or
/// thirty seconds, whichever comes first (ADR 0007 section 6).
pub(crate) fn is_stuck(failures: u32, failing_for: Duration) -> bool {
    failures >= STUCK_AFTER || failing_for >= STUCK_FOR
}

/// Counts `batch` as lost at stop.
fn lose(batch: &[Transition], counters: &mut WriterCounters) -> bool {
    counters.lost_at_stop = counters
        .lost_at_stop
        .saturating_add(u64::try_from(batch.len()).unwrap_or(u64::MAX));
    false
}

/// Sleeps `delay`, or less when the stop fires (then the drain deadline starts and the retry goes
/// at once). `false` when the drain deadline has already passed.
async fn wait_to_retry(
    delay: Duration,
    stop: &CancelToken,
    deadline: &mut Option<Instant>,
    settings: &Settings,
) -> bool {
    if let Some(d) = *deadline {
        if after(delay) >= d {
            tokio::time::sleep_until(d).await;
            return false;
        }
        tokio::time::sleep(delay).await;
        return true;
    }
    tokio::select! {
        biased;
        () = stop.cancelled() => {
            *deadline = Some(after(settings.drain_grace));
        }
        () = tokio::time::sleep(delay) => {}
    }
    true
}

/// Runs `call` under the drain deadline. Before the stop the call is unbounded; the stop, seen
/// before or during the call, starts the deadline (once, in `deadline`) but does not abandon a
/// call in flight, which may be about to commit. `None` when the deadline has passed: then `call`
/// was abandoned, or not polled at all if the deadline had already passed (a past deadline given
/// to `timeout_at` would still poll the call once, and so start it).
async fn bounded<F: std::future::Future>(
    call: F,
    stop: &CancelToken,
    deadline: &mut Option<Instant>,
    grace: Duration,
) -> Option<F::Output> {
    if deadline.is_none() && stop.is_cancelled() {
        *deadline = Some(after(grace));
    }
    if let Some(d) = *deadline {
        if Instant::now() >= d {
            return None;
        }
        return tokio::time::timeout_at(d, call).await.ok();
    }
    tokio::pin!(call);
    tokio::select! {
        r = &mut call => Some(r),
        () = stop.cancelled() => {
            let d = after(grace);
            *deadline = Some(d);
            tokio::time::timeout_at(d, &mut call).await.ok()
        }
    }
}

/// Applies the entries of a batch the store refused one by one: a permanent failure drops that
/// entry (counted, logged by kind and id only); a transient one keeps it for the retry. Every call
/// is bounded by the shared drain deadline, and none starts after it: the entries not tried are
/// returned with the transient ones.
async fn isolate<S>(
    store: &S,
    batch: Vec<Transition>,
    (settings, stop): (&Settings, &CancelToken),
    st: &mut Drain,
) -> Vec<Transition>
where
    S: EventStore + Sync,
    S::Error: Send + Fault,
{
    let mut rest = Vec::new();
    for t in batch {
        let applied = bounded(
            store.apply(&t),
            stop,
            &mut st.deadline,
            settings.drain_grace,
        )
        .await;
        match applied {
            Some(Ok(())) => {}
            Some(Err(e)) if e.is_permanent() => {
                st.counters.permanent_errors = st.counters.permanent_errors.saturating_add(1);
                tracing::error!(
                    health = "events_store_permanent_error",
                    event = t.event.id().get(),
                    error = %e,
                    "the event store refused an entry for good; it is dropped"
                );
            }
            None | Some(Err(_)) => rest.push(t),
        }
    }
    rest
}
