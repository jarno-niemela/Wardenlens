//! Round 2 of #315: every failed task is reported, a source whose task panicked closes its events,
//! the engine outlives its sources, a stop that overruns leaves no task behind, and a stop is not
//! held by a store call in progress. Paused tokio time only (TEST-5).
//!
//! A panic is caught in these tests because the test profile unwinds; the release profile is
//! `panic = "abort"` and the process ends (see the module documentation of `wiring::events`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_core::events::{EventFeed, EventSubscribe, SignalSource, SourceError, SourceItem};
use wardenlens_core::storage::StorageSnapshot;

use super::super::super::hub::Hub;
use super::super::*;

fn inputs_with_wall<E>(
    wall: impl Fn() -> wardenlens_core::time::Timestamp + Send + Sync + 'static,
    sources: Vec<(&str, E)>,
) -> EventInputs<E> {
    let mut inputs = EventInputs::<E>::none().with_wall(wall);
    inputs.sources = sources
        .into_iter()
        .map(|(camera, source)| EventInput {
            camera: cam(camera),
            channel: EventSource::Onvif,
            source,
        })
        .collect();
    inputs
}

fn inputs<E>(sources: Vec<(&str, E)>) -> EventInputs<E> {
    let wall = Arc::new(AtomicU64::new(u64::try_from(T0).unwrap()));
    inputs_with_wall(wall_clock(&wall), sources)
}

fn active(camera: &str) -> ScriptItem {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the shape the scripted source takes"
    )]
    fn ok(item: SourceItem) -> ScriptItem {
        Ok(item)
    }
    ok(SourceItem::Signal(signal(
        camera,
        SignalState::Active,
        T0,
        0,
    )))
}

use wardenlens_core::events::SignalState;

/// A source that yields one `Active` and then panics.
struct PanicsAfterOne(bool);

impl EventDriver for PanicsAfterOne {}

impl SignalSource for PanicsAfterOne {
    fn next(
        &mut self,
    ) -> impl std::future::Future<Output = Result<SourceItem, SourceError>> + Send {
        assert!(!self.0, "a source that panics (synthetic)");
        self.0 = true;
        std::future::ready(active("cam-a"))
    }
}

/// Finding: `let _ = p.await` discarded every `JoinError`. Now each is logged at `error` with the
/// task, the camera and `is_panic`, at once (not at the stop), and the event the source had open
/// closes as `source_lost` on the feed.
#[tokio::test(start_paused = true)]
async fn a_panicking_source_is_logged_with_its_camera_and_its_event_closes_as_source_lost() {
    let logs = capture_logs();
    let store = FakeStore::with(|_| {});
    let hub = Arc::new(Hub::new());
    let (_storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let service = Service::start(
        Arc::clone(&store),
        Arc::clone(&hub),
        inputs(vec![("cam-a", PanicsAfterOne(false))]),
        storage,
        Tuning::default(),
    );
    let mut sub = hub.subscribe();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    let closed = sub.feed.recv().await.unwrap();
    assert_eq!(
        (closed.change, closed.event.end_reason()),
        (Change::Closed, Some(EndReason::SourceLost))
    );
    // Not yet stopped, and already reported.
    let text = logs.text();
    for needle in [
        "ERROR",
        "task=\"event source\"",
        "camera=\"cam-a\"",
        "is_panic=true",
    ] {
        assert!(text.contains(needle), "missing {needle}: {text}");
    }
    assert!(service.stop(Instant::now() + Duration::from_secs(10)).await);
}

/// A wall clock that panics once the test says so: it stands in for a bug in the engine task.
fn tripwire(broken: &Arc<AtomicBool>) -> impl Fn() -> wardenlens_core::time::Timestamp + use<> {
    let broken = Arc::clone(broken);
    move || {
        assert!(!broken.load(Ordering::SeqCst), "engine bug (synthetic)");
        wardenlens_core::time::Timestamp::from_unix_millis(T0)
    }
}

/// Finding: the engine task's death stopped the live feed silently. Now it is reported at once,
/// while the service runs, and the stop that follows still finishes.
#[tokio::test(start_paused = true)]
async fn an_engine_that_dies_while_running_is_reported_at_once() {
    let logs = capture_logs();
    let broken = Arc::new(AtomicBool::new(false));
    let hub = Arc::new(Hub::new());
    let (_storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let service = Service::start(
        FakeStore::with(|_| {}),
        Arc::clone(&hub),
        inputs_with_wall::<NoSource>(tripwire(&broken), Vec::new()),
        storage,
        Tuning::default(),
    );
    settle().await;
    assert!(
        !logs.text().contains("ERROR"),
        "a healthy service logs no error: {}",
        logs.text()
    );
    broken.store(true, Ordering::SeqCst);
    // The next 250 ms tick reads the wall clock and panics.
    tokio::time::sleep(Duration::from_millis(300)).await;
    settle().await;
    let text = logs.text();
    for needle in ["ERROR", "task=\"engine\"", "is_panic=true"] {
        assert!(text.contains(needle), "missing {needle}: {text}");
    }
    assert!(service.stop(Instant::now() + Duration::from_secs(10)).await);
}

/// Finding: the engine ended when its last source ended and fed `Shutdown` mid-run. It now runs
/// until the stop: nothing reports it ended and the feeds stay open until the stop closes them.
#[tokio::test(start_paused = true)]
async fn the_engine_outlives_every_source_that_has_ended() {
    let logs = capture_logs();
    let hub = Arc::new(Hub::new());
    let (_storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let (tx, source) = scripted();
    let service = Service::start(
        FakeStore::with(|_| {}),
        Arc::clone(&hub),
        inputs(vec![("cam-a", source)]),
        storage,
        Tuning::default(),
    );
    let mut sub = hub.subscribe();
    tx.send(Err(SourceError::CredentialsRefused)).unwrap();
    settle().await;
    // The only source has ended. The service is running and its engine with it.
    tokio::time::sleep(Duration::from_secs(60)).await;
    settle().await;
    let text = logs.text();
    assert!(
        !text.contains("task=\"engine\""),
        "the engine must not end mid-run: {text}"
    );
    assert!(
        text.contains("event source ended"),
        "the source's own end is logged: {text}"
    );
    assert!(hub.subscribe().open.is_empty());
    assert!(service.stop(Instant::now() + Duration::from_secs(10)).await);
    // The feeds end at the stop, not before.
    assert_eq!(
        sub.feed.recv().await.unwrap_err(),
        wardenlens_core::events::FeedError::Closed
    );
}

/// Finding: a stop that overran aborted only the orchestrator; the writer kept retrying. Now every
/// task it owns is gone when the stop has returned.
#[tokio::test(start_paused = true)]
async fn a_stop_that_overruns_leaves_no_task_running() {
    let store = FakeStore::with(|s| s.mode = Some(Mode::Down));
    let (feed, source) = scripted();
    let hub = Arc::new(Hub::new());
    let (_storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let service = Service::start(
        Arc::clone(&store),
        Arc::clone(&hub),
        inputs(vec![("cam-a", source)]),
        storage,
        Tuning::default(),
    );
    let mut sub = hub.subscribe();
    settle().await;
    feed.send(active("cam-a")).unwrap();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(store.state(|s| s.calls.len()) > 1, "the writer is retrying");
    // The drain grace (5 s) is longer than this deadline.
    let on_time = service.stop(Instant::now() + Duration::from_secs(1)).await;
    assert!(!on_time);
    settle().await;
    let (calls, touches) = store.state(|s| (s.calls.len(), s.touches.len()));
    tokio::time::sleep(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(
        store.state(|s| (s.calls.len(), s.touches.len())),
        (calls, touches),
        "the writer or the maintenance task kept running after the stop returned"
    );
    drop(feed);
}

/// Which store call stalls forever.
#[derive(Debug, Clone, Copy)]
enum Stalls {
    Touch,
    Sweep,
    Prune,
}

/// The fake store, except that one call never answers.
struct StallsOn(Arc<FakeStore>, Stalls);

impl EventStore for StallsOn {
    type Error = FakeError;

    fn apply(
        &self,
        t: &Transition,
    ) -> impl std::future::Future<Output = Result<(), FakeError>> + Send {
        self.0.apply(t)
    }

    async fn touch(&self, ids: &[EventId], at: UnixMs) -> Result<(), FakeError> {
        if matches!(self.1, Stalls::Touch) {
            return std::future::pending().await;
        }
        self.0.touch(ids, at).await
    }

    fn recover_open(
        &self,
        now: UnixMs,
    ) -> impl std::future::Future<Output = Result<u64, FakeError>> + Send {
        self.0.recover_open(now)
    }

    async fn sweep_orphans(&self, keep: &[EventId], now: UnixMs) -> Result<u64, FakeError> {
        if matches!(self.1, Stalls::Sweep) {
            return std::future::pending().await;
        }
        self.0.sweep_orphans(keep, now).await
    }

    fn next_id(&self) -> impl std::future::Future<Output = Result<EventId, FakeError>> + Send {
        self.0.next_id()
    }

    async fn prune(&self, policy: &PrunePolicy, now: UnixMs) -> Result<PruneReport, FakeError> {
        if matches!(self.1, Stalls::Prune) {
            return std::future::pending().await;
        }
        self.0.prune(policy, now).await
    }
}

/// TEST-9: the stop is not held by any of the maintenance task's store calls (heartbeat, sweep,
/// retention) however long it has been stuck.
#[tokio::test(start_paused = true)]
async fn a_maintenance_call_in_progress_does_not_hold_the_stop() {
    for stalls in [Stalls::Touch, Stalls::Sweep, Stalls::Prune] {
        let store = Arc::new(StallsOn(FakeStore::with(|_| {}), stalls));
        let (feed, source) = scripted();
        let hub = Arc::new(Hub::new());
        let (storage_tx, storage) = watch::channel(StorageSnapshot::initial());
        let service = Service::start(
            store,
            Arc::clone(&hub),
            inputs(vec![("cam-a", source)]),
            storage,
            Tuning::default(),
        );
        let mut sub = hub.subscribe();
        settle().await;
        // An open event, so the heartbeat has something to touch.
        feed.send(active("cam-a")).unwrap();
        assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
        storage_tx.send_replace(StorageSnapshot::initial());
        // Past the heartbeat (30 s) and the sweep (60 s).
        tokio::time::sleep(Duration::from_secs(61)).await;
        settle().await;
        let t0 = Instant::now();
        let on_time = service.stop(Instant::now() + Duration::from_secs(10)).await;
        assert!(
            on_time,
            "{stalls:?}: the stop was held by a store call ({:?})",
            t0.elapsed()
        );
    }
}
