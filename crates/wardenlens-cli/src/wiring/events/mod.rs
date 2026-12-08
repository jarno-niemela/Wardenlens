//! The event service of `serve` (ADR 0007 sections 2, 5, 6 and 10; ticket #315): the engine task,
//! the sources, the writer and the maintenance task, and the ports the API reads.
//!
//! ```text
//! sources --mpsc 1024--> engine task --(one lock per step, no await)--> hub: open set + seq
//!   (one task per                                                        |    + broadcast 4,096 --> WebSocket tasks
//!    camera, channel)                                                    +--> write queue --> writer task --> store
//!                                                                  maintenance task: heartbeat, sweep, retention
//! ```
//!
//! **Start-up.** Before any source starts the service closes every row left open by a crash as
//! `restart` and reads the id seed from the store, retrying with the writer's backoff and raising
//! `events_startup_blocked` after 10 failures or 30 s. Until it succeeds the engine does not run:
//! the feed is empty and the list route reads the rows as they are. (ADR 0007 section 5 would
//! answer `503` meanwhile; the API has no such state to put the ports in, so this is a stated
//! deviation: nothing is invented, no event is produced and no id is guessed.)
//!
//! **Failure isolation.** Everything here runs in its own tasks. A source that fails ends its own
//! task (or reconnects inside its driver); the store being down fills the write queue and never
//! the engine; nothing here shares a lock or channel end with a camera's recorder, live hub or
//! sub session, and no lock is held across an `.await`. A panic in any of these tasks is contained
//! in its `JoinHandle`.
//!
//! **Shutdown order** ([`Service::stop`]), stated here because the tests pin it:
//! 1. the sources stop (their tasks are cancelled and joined), so nothing new reaches the engine;
//! 2. the engine drains what the sources already sent and feeds `Shutdown`: every open event closes
//!    as `restart` (a truncated event), published to the feed and queued for the store;
//! 3. the feeds are closed;
//! 4. the writer drains the queue (bounded by the drain grace) and the maintenance task stops;
//! 5. only then does [`Service::stop`] return. The caller (`stop_all`) awaits it before the service
//!    returns, so the index, held by the same service, is closed after the last event is persisted.

mod engine_task;
mod hub;
mod maintenance;
mod pump;
mod queue;
mod writer;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Engine, EnginePolicy, EventCursor, EventFilter, EventLimit, EventListError, EventLister,
    EventPage, EventSource, EventStore, EventSubscribe, SignalSource, Subscription,
};
use wardenlens_core::storage::StorageSnapshot;
use wardenlens_core::time::{Clock, UnixMs};
use wardenlens_ingest::{CancelToken, InstantClock};

pub(crate) use self::hub::{BroadcastFeed, Hub};
pub(crate) use self::maintenance::Cadence;
pub(crate) use self::writer::Fault;
use super::index::SharedIndex;

/// The engine's tick.
pub(crate) use self::engine_task::TICK;

/// One event source to run: the driver, and the camera and channel it serves.
pub(crate) struct EventInput<E> {
    pub(crate) camera: CameraId,
    pub(crate) channel: EventSource,
    pub(crate) source: E,
}

/// The event sources of a service run, with the monotonic clock their drivers stamp with (the
/// engine's deadlines compare arrivals across sources, so they must share one origin).
pub(crate) struct EventInputs<E> {
    pub(crate) mono: InstantClock,
    /// The wall clock of the engine's ticks and the store's timestamps (a test sets it by hand).
    pub(crate) wall: WallClock,
    pub(crate) sources: Vec<EventInput<E>>,
}

impl<E> EventInputs<E> {
    /// These sources, on the system wall clock and a monotonic clock whose origin is `mono`'s.
    pub(crate) fn new(mono: InstantClock, sources: Vec<EventInput<E>>) -> Self {
        Self {
            mono,
            wall: WallClock::system(),
            sources,
        }
    }

    /// No sources: the service runs its engine, store and ports with nothing feeding them.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self::new(InstantClock::new(), Vec::new())
    }

    /// The same inputs with a wall clock chosen by a test.
    #[cfg(test)]
    pub(crate) fn with_wall(
        mut self,
        now: impl Fn() -> wardenlens_core::time::Timestamp + Send + Sync + 'static,
    ) -> Self {
        self.wall = WallClock(Some(Arc::new(now)));
        self
    }
}

/// The wall clock of the event service: the system's, or a function a test supplies.
#[derive(Clone)]
pub(crate) struct WallClock(
    Option<Arc<dyn Fn() -> wardenlens_core::time::Timestamp + Send + Sync>>,
);

impl WallClock {
    pub(crate) fn system() -> Self {
        Self(None)
    }
}

impl Clock for WallClock {
    fn now(&self) -> wardenlens_core::time::Timestamp {
        match &self.0 {
            Some(f) => f(),
            None => super::wall_now(),
        }
    }
}

/// A source type with no value: for a run without event sources.
#[cfg(test)]
pub(crate) enum NoSource {}

#[cfg(test)]
impl SignalSource for NoSource {
    async fn next(
        &mut self,
    ) -> Result<wardenlens_core::events::SourceItem, wardenlens_core::events::SourceError> {
        match *self {}
    }
}

/// Knobs with production defaults; tests shrink them.
#[derive(Clone, Copy)]
pub(crate) struct Tuning {
    pub(crate) policy: EnginePolicy,
    pub(crate) tick: Duration,
    pub(crate) writer: writer::Settings,
    pub(crate) cadence: Cadence,
    /// Retry delays of the start-up recovery.
    pub(crate) startup_first: Duration,
    pub(crate) startup_cap: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            policy: EnginePolicy::default(),
            tick: TICK,
            writer: writer::Settings::default(),
            cadence: Cadence::default(),
            startup_first: Duration::from_millis(100),
            startup_cap: Duration::from_secs(30),
        }
    }
}

/// The ports of the event routes: the store's lister and the hub's subscription. Cheap to clone;
/// handed to `with_events` and to the recap.
#[derive(Clone)]
pub(crate) struct Ports {
    lister: SharedIndex,
    hub: Arc<Hub>,
}

impl Ports {
    pub(crate) fn new(lister: SharedIndex, hub: Arc<Hub>) -> Self {
        Self { lister, hub }
    }
}

impl EventLister for Ports {
    fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> impl std::future::Future<Output = Result<EventPage, EventListError>> + Send {
        EventLister::list(&self.lister, filter, limit, cursor)
    }

    fn get(
        &self,
        id: wardenlens_core::events::EventId,
    ) -> impl std::future::Future<
        Output = Result<Option<wardenlens_core::events::Event>, EventListError>,
    > + Send {
        EventLister::get(&self.lister, id)
    }
}

impl EventSubscribe for Ports {
    type Feed = BroadcastFeed;

    fn subscribe(&self) -> Subscription<BroadcastFeed> {
        self.hub.subscribe()
    }
}

/// The wall clock as the engine's stamp: inside 2000 to 2099, clamped to the nearest bound.
pub(crate) fn wall_ms<W: Clock>(wall: &W) -> UnixMs {
    match UnixMs::try_from(wall.now()) {
        Ok(w) => w,
        Err(wardenlens_core::time::WallClockError::TooLate(_)) => UnixMs::MAX,
        Err(_) => UnixMs::MIN,
    }
}

/// Starts the event service on the one index: its own tasks, started after storage (retention runs
/// on its ticks) and never waited on by a recorder. The ports exist from now on; the feed is empty
/// until the service's start-up recovery has succeeded.
pub(crate) fn start<E>(
    index: &SharedIndex,
    sources: EventInputs<E>,
    storage: watch::Receiver<StorageSnapshot>,
    tuning: Tuning,
) -> (Service, Ports)
where
    E: SignalSource + Send + 'static,
{
    let hub = Arc::new(Hub::new());
    let ports = Ports::new(index.clone(), Arc::clone(&hub));
    let service = Service::start(Arc::new(index.clone()), hub, sources, storage, tuning);
    (service, ports)
}

/// The instant `by` from now; a delay too large to represent is "now" (stop waiting rather than
/// panic, ERR-1).
pub(crate) fn after(by: Duration) -> tokio::time::Instant {
    let now = tokio::time::Instant::now();
    now.checked_add(by).unwrap_or(now)
}

/// A running event service.
pub(crate) struct Service {
    cancel: CancelToken,
    task: JoinHandle<()>,
}

impl Service {
    /// Starts the service: the start-up recovery, then the tasks. The ports of `hub` answer from
    /// the first moment (empty until the engine runs).
    pub(crate) fn start<S, E>(
        store: Arc<S>,
        hub: Arc<Hub>,
        inputs: EventInputs<E>,
        storage: watch::Receiver<StorageSnapshot>,
        tuning: Tuning,
    ) -> Self
    where
        S: EventStore + Send + Sync + 'static,
        S::Error: Send + Fault + 'static,
        E: SignalSource + Send + 'static,
    {
        let cancel = CancelToken::new();
        let task = tokio::spawn(orchestrate(
            store,
            hub,
            inputs,
            storage,
            tuning,
            cancel.clone(),
        ));
        Self { cancel, task }
    }

    /// Asks the service to stop, in the order of the module documentation, and waits for it up to
    /// `deadline`. `false` when it did not finish in time (the task is then aborted).
    pub(crate) async fn stop(self, deadline: tokio::time::Instant) -> bool {
        self.cancel.cancel();
        let abort = self.task.abort_handle();
        let done = tokio::time::timeout_at(deadline, self.task).await;
        let on_time = matches!(done, Ok(Ok(())));
        if !on_time {
            abort.abort();
        }
        on_time
    }
}

/// The recovery, then the tasks, then the ordered stop.
async fn orchestrate<S, E>(
    store: Arc<S>,
    hub: Arc<Hub>,
    inputs: EventInputs<E>,
    storage: watch::Receiver<StorageSnapshot>,
    tuning: Tuning,
    cancel: CancelToken,
) where
    S: EventStore + Send + Sync + 'static,
    S::Error: Send + Fault + 'static,
    E: SignalSource + Send + 'static,
{
    let (wall, mono) = (inputs.wall.clone(), inputs.mono);
    let Some(first_id) = startup(&*store, &wall, &tuning, &cancel).await else {
        return;
    };
    let (tx, rx) = mpsc::channel(engine_task::INTAKE_CAPACITY);
    let sources_stop = CancelToken::new();
    let pumps: Vec<JoinHandle<()>> = inputs
        .sources
        .into_iter()
        .map(|i| {
            tokio::spawn(pump::run(
                i.source,
                (i.camera, i.channel),
                tx.clone(),
                sources_stop.clone(),
                mono,
            ))
        })
        .collect();
    drop(tx);
    let engine = Engine::new(tuning.policy, first_id);
    let engine_task = tokio::spawn(engine_task::run(
        engine,
        Arc::clone(&hub),
        rx,
        (wall.clone(), mono),
        tuning.tick,
    ));
    let writer_stop = CancelToken::new();
    let writer = tokio::spawn(writer::run(
        Arc::clone(&store),
        Arc::clone(&hub),
        tuning.writer,
        writer_stop.clone(),
    ));
    let maintenance = tokio::spawn(maintenance::run(
        store,
        Arc::clone(&hub),
        wall,
        storage,
        tuning.cadence,
        writer_stop.clone(),
    ));

    cancel.cancelled().await;
    // 1. The sources stop; 2. the engine drains the intake and closes what is open; 3. the feeds
    // end; 4. the writer drains the queue; 5. return (see the module documentation).
    sources_stop.cancel();
    for p in pumps {
        let _ = p.await;
    }
    let _ = engine_task.await;
    hub.close();
    writer_stop.cancel();
    if let Ok(c) = writer.await {
        tracing::info!(
            dropped_after_retries = c.dropped_after_retries,
            permanent_errors = c.permanent_errors,
            lost_at_stop = c.lost_at_stop,
            write_overflow = hub.queue_counters().write_overflow,
            lost_closed = hub.queue_counters().lost_closed,
            "event writer stopped"
        );
    }
    let _ = maintenance.await;
}

/// Failures after which the wait for the store is loud (`events_startup_blocked`).
const BLOCKED_AFTER: u32 = 10;
/// Time after which the wait for the store is loud.
const BLOCKED_FOR: Duration = Duration::from_secs(30);

/// Whether the start-up wait is loud: after ten failures or thirty seconds, whichever comes first
/// (ADR 0007 section 5).
pub(crate) fn startup_blocked(failures: u32, waited: Duration) -> bool {
    failures >= BLOCKED_AFTER || waited >= BLOCKED_FOR
}

/// Closes the rows a crash left open and reads the id seed, retrying with backoff; `None` when the
/// stop came first. Raises `events_startup_blocked` after 10 failures or 30 s.
async fn startup<S, W>(
    store: &S,
    wall: &W,
    tuning: &Tuning,
    cancel: &CancelToken,
) -> Option<wardenlens_core::events::EventId>
where
    S: EventStore + Sync,
    W: Clock,
{
    let started = tokio::time::Instant::now();
    let mut failures = 0_u32;
    let mut delay = tuning.startup_first;
    loop {
        let attempt = async {
            let closed = store.recover_open(wall_ms(wall)).await?;
            let id = store.next_id().await?;
            Ok::<_, S::Error>((closed, id))
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            r = attempt => r,
        };
        if let Ok((closed, id)) = result {
            if closed > 0 {
                tracing::warn!(
                    closed,
                    "events left open by the last run were closed as restart"
                );
            }
            return Some(id);
        }
        failures = failures.saturating_add(1);
        if startup_blocked(failures, started.elapsed()) {
            tracing::error!(
                health = "events_startup_blocked",
                failures,
                "the event store is not ready; no event is served until it is"
            );
        } else {
            tracing::warn!(failures, "the event store is not ready; retrying");
        }
        tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            () = tokio::time::sleep(delay) => {}
        }
        delay = delay.saturating_mul(2).min(tuning.startup_cap);
    }
}

#[cfg(test)]
mod tests;
