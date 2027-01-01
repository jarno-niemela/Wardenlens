//! The event service of `serve` (ADR 0007 sections 2, 5, 6 and 10; ticket #315): the engine task,
//! the sources, the writer and the maintenance task, and the ports the API reads.
//!
//! ```text
//! sources --mpsc 1024--> engine task --(one lock per step, no await)--> hub: open set + seq
//!   (one task per                      |        ^                        |    + broadcast 4,096 --> WebSocket tasks
//!    camera, channel)                  |        |                        +--> write queue --> writer task --> store
//!                 judge of the camera <-+ 64     +- 256, leases and verdicts from the judges (`wiring::judge`)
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
//! sub session, and no lock is held across an `.await`. Isolation covers **errors**. A panic is
//! contained in its task's `JoinHandle` only in an unwinding build (the tests, a debug build): the
//! release profile is `panic = "abort"`, where a panic anywhere ends the whole process. Where it is
//! contained it is never silent: each `JoinError` of a task of this service is logged at `error` with the task (and camera),
//! the engine and the other service tasks are watched while they run, and a source whose task
//! panicked is treated like one that failed for good (its events close as `source_lost`).
//!
//! **The judges** ([`judges`]) are guests: the engine never waits for one, and reads their messages after
//! those of the sources. Without them, or when one hangs, every event ends as shown. Their tasks are not of this service:
//! `wiring::judge` logs one that ends or panics while the service runs, with its camera.
//!
//! **Shutdown order** ([`Service::stop`]), stated here because the tests pin it:
//! 1. the sources stop (their tasks are cancelled, close their sessions, at most 2 s for Baichuan and
//!    all at the same time, and are joined), so nothing new reaches the engine;
//! 2. the engine drains what the sources already sent and feeds `Shutdown`: every open event closes
//!    as `restart` (a truncated event), published to the feed and queued for the store. The engine
//!    runs until this step, however many sources have ended before it: the orchestrator holds an
//!    intake sender until then, so `Shutdown` never comes mid-run;
//! 3. the feeds are closed;
//! 4. the writer drains the queue (all of it bounded by **one** drain grace, computed when the stop
//!    is first seen) and the maintenance task stops (a store call in progress is abandoned);
//! 5. only then does [`Service::stop`] return. A stop that overruns its deadline aborts the
//!    orchestrator and, with it, every task it owns (they are aborted when it is dropped). The
//!    caller (`stop_all`) awaits it before the service returns, so the index, held by the same
//!    service, is closed after the last event is persisted.

mod driver;
mod engine_task;
mod hub;
mod judges;
mod maintenance;
mod pump;
mod queue;
mod review;
mod tally;
mod vendor;
mod writer;

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::task::{AbortHandle, JoinError, JoinHandle};
use wardenlens_core::camera::CameraId;
#[cfg(test)]
use wardenlens_core::events::SignalSource;
use wardenlens_core::events::{
    Engine, EngineCounters, EnginePolicy, EventCursor, EventFilter, EventLimit, EventListError,
    EventLister, EventPage, EventSource, EventStore, EventSubscribe, Subscription, VerdictCounts,
};
use wardenlens_core::storage::StorageSnapshot;
use wardenlens_core::time::{Clock, UnixMs};
use wardenlens_ingest::{CancelToken, InstantClock};

pub(crate) use self::driver::{CameraEvents, EventDriver};
pub(crate) use self::hub::{BroadcastFeed, Hub};
pub(crate) use self::judges::{FromJudge, NOTICE_CAPACITY, Notice};
pub(crate) use self::maintenance::Cadence;
use self::review::Review;
pub(crate) use self::vendor::{
    BaichuanEvents, BlockingLookup, DahuaEvents, FingerprintKey, FingerprintKeyUnavailable, Hosts,
    OneAtATime, Parts as VendorParts,
};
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

#[cfg(test)]
impl EventDriver for NoSource {}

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
/// handed to `with_events` and to the recap. With them comes the way for a user's word on an event.
#[derive(Clone)]
pub(crate) struct Ports {
    lister: SharedIndex,
    hub: Arc<Hub>,
    review: Review,
}

impl Ports {
    pub(crate) fn new(lister: SharedIndex, hub: Arc<Hub>, engine: mpsc::Sender<FromJudge>) -> Self {
        let review = Review::new(Arc::clone(&hub), engine);
        Self {
            lister,
            hub,
            review,
        }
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
    E: EventDriver + Send + 'static,
{
    let hub = Arc::new(Hub::new());
    let store = Arc::new(index.clone());
    let service = Service::start(store, Arc::clone(&hub), sources, storage, tuning);
    let ports = Ports::new(index.clone(), hub, service.judges().clone());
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
    judges: mpsc::Sender<FromJudge>,
    hub: Arc<Hub>,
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
        E: EventDriver + Send + 'static,
    {
        let cancel = CancelToken::new();
        let (judges, messages) = mpsc::channel(judges::JUDGED_CAPACITY);
        let task = tokio::spawn(orchestrate(
            store,
            Arc::clone(&hub),
            (inputs, messages),
            storage,
            tuning,
            cancel.clone(),
        ));
        Self {
            cancel,
            task,
            judges,
            hub,
        }
    }

    /// Tells whether an event waits to be written or is being written, for whoever writes to the same store and must
    /// not get ahead of the events.
    pub(crate) fn has_unwritten(&self) -> impl Fn() -> bool + Send + Sync + 'static {
        let hub = Arc::clone(&self.hub);
        move || !hub.queue_idle()
    }

    /// Tells how the `motion` events of a camera ended since the start.
    pub(crate) fn verdict_counts(
        &self,
    ) -> impl Fn(&CameraId) -> VerdictCounts + Send + Sync + 'static {
        let hub = Arc::clone(&self.hub);
        move |camera| {
            let counts = hub
                .verdict_counts()
                .into_iter()
                .find(|(of, _)| of == camera);
            counts.map_or_default(|(_, counts)| counts)
        }
    }

    /// Where the judges of the cameras send. The engine reads it once the start-up recovery is done.
    pub(crate) const fn judges(&self) -> &mpsc::Sender<FromJudge> {
        &self.judges
    }

    /// Asks the service to stop, in the order of the module documentation, and waits for it up to
    /// `deadline`. `false` when it did not finish in time: the orchestrator is then aborted, and
    /// every task it owns with it.
    pub(crate) async fn stop(mut self, deadline: tokio::time::Instant) -> bool {
        self.cancel.cancel();
        match tokio::time::timeout_at(deadline, &mut self.task).await {
            Ok(Ok(())) => true,
            Ok(Err(e)) => {
                log_ended("orchestrator", None, &e);
                false
            }
            Err(_) => {
                self.task.abort();
                // The abort drops the orchestrator's future, which aborts its children.
                let _ = (&mut self.task).await;
                false
            }
        }
    }
}

/// Aborts its task when dropped, so a task never outlives the owner that was to stop it.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One spawned service task: watched while it runs, joined (and its failure logged) at the stop,
/// aborted if its owner is dropped first.
struct Task<T> {
    name: &'static str,
    handle: Option<JoinHandle<T>>,
    _abort: AbortOnDrop,
}

impl<T: Send + 'static> Task<T> {
    fn spawn(
        name: &'static str,
        work: impl std::future::Future<Output = T> + Send + 'static,
    ) -> Self {
        let handle = tokio::spawn(work);
        let abort = AbortOnDrop(handle.abort_handle());
        Self {
            name,
            handle: Some(handle),
            _abort: abort,
        }
    }

    /// Completes, once, when the task has ended before it was joined; pending afterwards. Cancel
    /// safe. The task's failure, if it failed, is logged here and nowhere else.
    async fn ended(&mut self) {
        let Some(handle) = self.handle.as_mut() else {
            std::future::pending::<()>().await;
            return;
        };
        let result = handle.await;
        self.handle = None;
        match result {
            Ok(_) => tracing::error!(
                task = self.name,
                health = "events_task_ended",
                "an event service task ended before the service was stopped"
            ),
            Err(e) => log_ended(self.name, None, &e),
        }
    }

    /// Waits for the task at the stop; its value, unless it failed (logged) or was reported by
    /// [`Task::ended`] already.
    async fn join(&mut self) -> Option<T> {
        let handle = self.handle.take()?;
        match handle.await {
            Ok(v) => Some(v),
            Err(e) => {
                log_ended(self.name, None, &e);
                None
            }
        }
    }
}

/// Logs a failed task at `error`: which task, which camera, and whether it panicked. (A panic is
/// only caught in an unwinding build; the release profile aborts, see the module documentation.)
fn log_ended(task: &'static str, camera: Option<&CameraId>, e: &JoinError) {
    let camera = camera.map_or("", CameraId::as_str);
    tracing::error!(
        task,
        camera,
        is_panic = e.is_panic(),
        health = "events_task_failed",
        "an event service task failed"
    );
}

/// Runs one source's pump as a child task and **supervises** it: a pump that panics is reported at
/// once and treated like a source that failed for good, so its events close as `source_lost` and
/// do not stay open until `max_open`.
async fn supervise<E: EventDriver + Send + 'static>(
    input: EventInput<E>,
    intake: mpsc::Sender<engine_task::Item>,
    stop: CancelToken,
    mono: InstantClock,
) {
    let EventInput {
        camera,
        channel,
        source,
    } = input;
    let pump = tokio::spawn(pump::run(
        source,
        (camera.clone(), channel),
        intake.clone(),
        stop.clone(),
        mono,
    ));
    let _abort = AbortOnDrop(pump.abort_handle());
    if let Err(e) = pump.await {
        log_ended("event source", Some(&camera), &e);
        let ended = engine_task::Item::Ended {
            camera,
            source: channel,
        };
        tokio::select! {
            biased;
            () = stop.cancelled() => {}
            _ = intake.send(ended) => {}
        }
    }
}

/// The recovery, then the tasks, then the ordered stop.
async fn orchestrate<S, E>(
    store: Arc<S>,
    hub: Arc<Hub>,
    (inputs, from_judges): (EventInputs<E>, mpsc::Receiver<FromJudge>),
    storage: watch::Receiver<StorageSnapshot>,
    tuning: Tuning,
    cancel: CancelToken,
) where
    S: EventStore + Send + Sync + 'static,
    S::Error: Send + Fault + 'static,
    E: EventDriver + Send + 'static,
{
    let (wall, mono) = (inputs.wall.clone(), inputs.mono);
    let Some(first_id) = startup(&*store, &wall, &tuning, &cancel).await else {
        return;
    };
    let (tx, rx) = mpsc::channel(engine_task::INTAKE_CAPACITY);
    let sources_stop = CancelToken::new();
    let mut pumps: Vec<Task<()>> = inputs
        .sources
        .into_iter()
        .map(|i| {
            Task::spawn(
                "event source supervisor",
                supervise(i, tx.clone(), sources_stop.clone(), mono),
            )
        })
        .collect();
    // `tx` stays alive until the stop: the engine ends when every sender is gone, and that must be
    // the stop's doing, not the last source ending.
    let mut engine = Task::spawn(
        "engine",
        engine_task::run(
            Engine::new(tuning.policy, first_id),
            Arc::clone(&hub),
            (rx, from_judges),
            (wall.clone(), mono),
            tuning.tick,
        ),
    );
    let writer_stop = CancelToken::new();
    let mut writer = Task::spawn(
        "writer",
        writer::run(
            Arc::clone(&store),
            Arc::clone(&hub),
            tuning.writer,
            writer_stop.clone(),
        ),
    );
    let mut maintenance = Task::spawn(
        "maintenance",
        maintenance::run(
            store,
            Arc::clone(&hub),
            wall,
            storage,
            tuning.cadence,
            writer_stop.clone(),
        ),
    );

    // While running, any of these ending is a failure, reported at once (it is logged by `ended`).
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            () = engine.ended() => {}
            () = writer.ended() => {}
            () = maintenance.ended() => {}
        }
    }
    // 1. The sources stop; 2. the engine drains the intake and closes what is open; 3. the feeds
    // end; 4. the writer drains the queue; 5. return (see the module documentation).
    sources_stop.cancel();
    for p in &mut pumps {
        p.join().await;
    }
    drop(tx);
    let counters = engine.join().await.map(|e| e.counters());
    hub.close();
    log_verdicts(&hub, counters);
    writer_stop.cancel();
    if let Some(c) = writer.join().await {
        tracing::info!(
            dropped_after_retries = c.dropped_after_retries,
            permanent_errors = c.permanent_errors,
            lost_at_stop = c.lost_at_stop,
            write_overflow = hub.queue_counters().write_overflow,
            lost_closed = hub.queue_counters().lost_closed,
            "event writer stopped"
        );
    }
    maintenance.join().await;
}

/// What became of the `motion` events of each camera, and what the engine did not take from the judges (`None`: it failed,
/// and nobody knows).
fn log_verdicts(hub: &Hub, engine: Option<EngineCounters>) {
    for (camera, counts) in hub.verdict_counts() {
        let [usual_motion, streak, light_change, not_watched] = counts.filtered;
        tracing::info!(
            camera = %camera,
            real = counts.real,
            unjudged = counts.none,
            usual_motion,
            streak,
            light_change,
            not_watched,
            "motion events since the start, by verdict"
        );
    }
    let Some(engine) = engine else { return };
    tracing::info!(
        refused = engine.verdicts_refused,
        unknown_event = engine.verdicts_unknown_event,
        wrong_kind = engine.verdicts_wrong_kind,
        "verdicts that changed nothing"
    );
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

/// Closes the rows a crash left open, resets the verdicts it cut off and reads the id seed, retrying
/// with backoff; `None` when the stop came first. Raises `events_startup_blocked` after 10 failures or 30 s.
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
    // Read once: by a retry the recorders may have stored video of this run (`EventStore::recover_open`).
    let started_wall = wall_ms(wall);
    let mut failures = 0_u32;
    let mut delay = tuning.startup_first;
    loop {
        let attempt = async {
            let closed = store.recover_open(started_wall).await?;
            let id = store.next_id().await?;
            Ok::<_, S::Error>((closed, id))
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => return None,
            r = attempt => r,
        };
        let error = match result {
            Ok((closed, id)) => {
                if closed > 0 {
                    tracing::warn!(
                        closed,
                        "events left open by the last run were closed as restart"
                    );
                }
                return Some(id);
            }
            Err(e) => e,
        };
        failures = failures.saturating_add(1);
        if startup_blocked(failures, started.elapsed()) {
            tracing::error!(
                health = "events_startup_blocked",
                failures,
                error = %error,
                "the event store is not ready; no event is served until it is"
            );
        } else {
            tracing::warn!(failures, error = %error, "the event store is not ready; retrying");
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
