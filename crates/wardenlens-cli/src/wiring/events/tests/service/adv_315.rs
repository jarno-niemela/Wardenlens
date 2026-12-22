//! Adversary tests for #315 (round 1): the stop bound, the maintenance task at stop, and a source
//! that panics. Paused tokio time only (TEST-5); no real clock decides anything.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_core::events::{EventFeed, EventSubscribe};
use wardenlens_core::storage::StorageSnapshot;

use super::super::super::hub::Hub;
use super::super::*;

fn inputs<E>(sources: Vec<(&str, E)>) -> EventInputs<E> {
    let wall = Arc::new(AtomicU64::new(u64::try_from(T0).unwrap()));
    EventInputs {
        mono: wardenlens_ingest::InstantClock::new(),
        wall: EventInputs::<NoSource>::none()
            .with_wall(wall_clock(&wall))
            .wall,
        sources: sources
            .into_iter()
            .map(|(camera, source)| EventInput {
                camera: cam(camera),
                channel: EventSource::Onvif,
                source,
            })
            .collect(),
    }
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "the shape the scripted source takes"
)]
fn active(camera: &str) -> ScriptItem {
    Ok(SourceItem::Signal(signal(
        camera,
        SignalState::Active,
        T0,
        0,
    )))
}

use wardenlens_core::events::SignalState;

/// ADR 0007 section 5 and the writer's own documentation: "When the stop token fires the writer
/// drains: it keeps applying until the queue is empty or `drain_grace` has passed". With a store
/// that never answers, the whole stop must therefore take about one drain grace (5 s), well inside
/// the 10 s shutdown deadline of `serve`.
#[tokio::test(start_paused = true)]
async fn a_stalled_store_costs_the_stop_at_most_one_drain_grace() {
    for mode in [Mode::Down, Mode::Stall] {
        stop_bound(mode).await;
    }
}

async fn stop_bound(mode: Mode) {
    let store = FakeStore::with(|s| s.mode = Some(mode));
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
    // The Opened is taken by the writer and its (stalled) write is in flight.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let grace = Tuning::default().writer.drain_grace;
    let t0 = Instant::now();
    // A deadline far past the grace, so the measured time is the service's own.
    let on_time = service
        .stop(Instant::now() + Duration::from_secs(120))
        .await;
    let took = t0.elapsed();
    assert!(on_time);
    assert!(
        took <= grace + Duration::from_millis(100),
        "{mode:?}: the stop took {took:?}; the drain grace is {grace:?} and serve's whole deadline is 10 s"
    );
}

/// A store whose retention run takes long (a large backlog, each statement waiting for the shared
/// lock); everything else is the fake store.
struct SlowPrune(Arc<FakeStore>, Duration);

impl EventStore for SlowPrune {
    type Error = FakeError;

    fn apply(
        &self,
        t: &Transition,
    ) -> impl std::future::Future<Output = Result<(), FakeError>> + Send {
        self.0.apply(t)
    }

    fn touch(
        &self,
        ids: &[EventId],
        at: UnixMs,
    ) -> impl std::future::Future<Output = Result<(), FakeError>> + Send {
        self.0.touch(ids, at)
    }

    fn recover_open(
        &self,
        now: UnixMs,
    ) -> impl std::future::Future<Output = Result<u64, FakeError>> + Send {
        self.0.recover_open(now)
    }

    fn sweep_orphans(
        &self,
        keep: &[EventId],
        now: UnixMs,
    ) -> impl std::future::Future<Output = Result<u64, FakeError>> + Send {
        self.0.sweep_orphans(keep, now)
    }

    fn next_id(&self) -> impl std::future::Future<Output = Result<EventId, FakeError>> + Send {
        self.0.next_id()
    }

    async fn prune(&self, _policy: &PrunePolicy, _now: UnixMs) -> Result<PruneReport, FakeError> {
        tokio::time::sleep(self.1).await;
        Ok(PruneReport::default())
    }
}

/// The module documentation's shutdown order ends with "the writer drains ... and the maintenance
/// task stops". A retention run in progress at the stop (it is one long sequence of statements in
/// the real store) must not hold the whole event service past its drain: the stop of an idle
/// service takes no time beyond the drain grace whatever the maintenance task is doing.
#[tokio::test(start_paused = true)]
async fn a_long_retention_run_does_not_hold_the_stop() {
    let store = Arc::new(SlowPrune(FakeStore::with(|_| {}), Duration::from_secs(120)));
    let hub = Arc::new(Hub::new());
    let (storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let service = Service::start(
        store,
        Arc::clone(&hub),
        inputs::<NoSource>(Vec::new()),
        storage,
        Tuning::default(),
    );
    settle().await;
    // A storage tick starts retention (the first one runs at once).
    storage_tx.send_replace(StorageSnapshot::initial());
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let t0 = Instant::now();
    let on_time = service.stop(Instant::now() + Duration::from_secs(10)).await;
    assert!(
        on_time,
        "the event service overran serve's 10 s deadline (stop took {:?}) because a retention run was in progress",
        t0.elapsed()
    );
}

/// A source that yields one `Active` and then panics (a driver bug; the module documentation says a
/// panic "is contained in its `JoinHandle`").
enum PanicsAfterOne {
    Panics(bool),
    /// Another camera's healthy source that has nothing to say.
    Quiet,
}

impl EventDriver for PanicsAfterOne {}

impl SignalSource for PanicsAfterOne {
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        let Self::Panics(done) = self else {
            return std::future::pending().await;
        };
        assert!(!*done, "a source that panics (synthetic)");
        *done = true;
        Ok(SourceItem::Signal(signal(
            "cam-a",
            SignalState::Active,
            T0,
            0,
        )))
    }
}

/// The pump's documentation: when a source fails for good, "the task then reports the source as
/// ended so the engine closes what it had open from it" (`source_lost`). A panicking source has
/// failed for good too: its task is gone and nothing will ever report `Inactive`. Its open event
/// must not stay open (on the feed, in the snapshot of every new client, touched by the heartbeat
/// so never swept) until the engine's `max_open` (600 s), and then latched.
#[tokio::test(start_paused = true)]
async fn a_panicking_source_does_not_leave_its_event_open() {
    let store = FakeStore::with(|_| {});
    let hub = Arc::new(Hub::new());
    let (_storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let service = Service::start(
        Arc::clone(&store),
        Arc::clone(&hub),
        inputs(vec![
            ("cam-a", PanicsAfterOne::Panics(false)),
            ("cam-b", PanicsAfterOne::Quiet),
        ]),
        storage,
        Tuning::default(),
    );
    let mut sub = hub.subscribe();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    // Two minutes later: far past the 5 s hold, but short of `max_open` (600 s), the only rule
    // left that can close it.
    tokio::time::sleep(Duration::from_secs(120)).await;
    settle().await;
    let open = hub.subscribe().open.len();
    let _ = service.stop(Instant::now() + Duration::from_secs(10)).await;
    assert_eq!(
        open, 0,
        "the event of a source whose task panicked is still open 2 minutes later"
    );
}

use wardenlens_core::events::{SignalSource, SourceError, SourceItem};

/// The realistic form of the double drain: the store is down at the stop (every call fails
/// transiently, as the real index answers `Unavailable` after its 2.5 s lock deadline) while a
/// `Closed`, retried "forever", is the writer's head, and another event is open. The stop must
/// still take one drain grace, not two: two are the whole of `serve`'s 10 s shutdown deadline.
#[tokio::test(start_paused = true)]
async fn a_store_down_at_the_stop_costs_one_drain_grace_not_two() {
    use wardenlens_core::time::{DurationMs, MonotonicClock};
    let store = FakeStore::with(|_| {});
    let (feed, source) = scripted();
    let hub = Arc::new(Hub::new());
    let (_storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let mut input = inputs(vec![("cam-a", source)]);
    let mono = input.mono;
    input.sources.push(EventInput {
        camera: cam("cam-b"),
        channel: EventSource::Onvif,
        source: scripted().1,
    });
    let tuning = Tuning {
        policy: EnginePolicy::new(DurationMs::from_millis(0), DurationMs::from_secs(600)).unwrap(),
        ..Tuning::default()
    };
    let service = Service::start(Arc::clone(&store), Arc::clone(&hub), input, storage, tuning);
    let mut sub = hub.subscribe();
    settle().await;
    let sig = |camera: &str, state| {
        Ok(SourceItem::Signal(RawSignal::new(
            cam(camera),
            EventKind::Motion,
            EventSource::Onvif,
            state,
            Arrival {
                wall: ms(T0),
                mono: mono.now(),
            },
        )))
    };
    // Event 1 opens and is stored while the store works.
    feed.send(sig("cam-a", SignalState::Active)).unwrap();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The store goes down; event 1 closes (hold 0) and its Closed becomes the retried head.
    store.set_mode(Mode::Down);
    feed.send(sig("cam-a", SignalState::Inactive)).unwrap();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Closed);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        store.state(|s| s.calls.len()) > 2,
        "the Closed is being retried"
    );
    // Event 2 opens behind it; it is open at the stop.
    feed.send(sig("cam-a", SignalState::Active)).unwrap();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    let grace = Tuning::default().writer.drain_grace;
    let t0 = Instant::now();
    let on_time = service
        .stop(Instant::now() + Duration::from_secs(120))
        .await;
    let took = t0.elapsed();
    assert!(on_time);
    assert!(
        took <= grace + Duration::from_millis(100),
        "the stop took {took:?}; the drain grace is {grace:?} and serve's whole deadline is 10 s"
    );
}

use wardenlens_core::events::EnginePolicy;
