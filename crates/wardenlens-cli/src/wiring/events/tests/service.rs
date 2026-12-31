//! The whole service: start-up order, R7 with a stalling and a failing store, failure isolation
//! between sources, and the shutdown order (the ticket's fourth criterion).

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use wardenlens_core::events::{EventFeed, EventSubscribe, SourceError, Verdict};
use wardenlens_core::storage::StorageSnapshot;

use super::super::engine_task::INTAKE_CAPACITY;
use super::super::hub::Hub;
use super::*;
use crate::wiring::tests::events_ws_300::{Client, rig_of_events};

struct Rig {
    hub: Arc<Hub>,
    store: Arc<FakeStore>,
    service: Service,
    _storage: watch::Sender<StorageSnapshot>,
    mono: wardenlens_ingest::InstantClock,
}

fn start(store: Arc<FakeStore>, sources: Vec<(&str, Scripted)>) -> Rig {
    start_with(store, sources, Tuning::default())
}

fn start_with(store: Arc<FakeStore>, sources: Vec<(&str, Scripted)>, tuning: Tuning) -> Rig {
    let hub = Arc::new(Hub::new());
    let (storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let wall = Arc::new(AtomicU64::new(u64::try_from(T0).unwrap()));
    let mono = wardenlens_ingest::InstantClock::new();
    let inputs = EventInputs {
        mono,
        wall: EventInputs::<Scripted>::none()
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
    };
    let service = Service::start(
        Arc::clone(&store),
        Arc::clone(&hub),
        inputs,
        storage,
        tuning,
    );
    Rig {
        hub,
        store,
        service,
        _storage: storage_tx,
        mono,
    }
}

impl Rig {
    fn arrival_now(&self) -> Arrival {
        Arrival {
            wall: ms(T0),
            mono: wardenlens_core::time::MonotonicClock::now(&self.mono),
        }
    }

    fn active(&self, camera: &str) -> ScriptItem {
        #[expect(
            clippy::unnecessary_wraps,
            reason = "the shape the scripted source takes"
        )]
        fn ok(item: SourceItem) -> ScriptItem {
            Ok(item)
        }
        ok(SourceItem::Signal(RawSignal::new(
            cam(camera),
            EventKind::Motion,
            EventSource::Onvif,
            SignalState::Active,
            self.arrival_now(),
        )))
    }

    async fn stop(self) -> bool {
        self.service
            .stop(Instant::now() + Duration::from_secs(10))
            .await
    }
}

use wardenlens_core::events::SignalState;

impl Rig {
    /// A judge of `camera` that joins, holds a lease and never reads what it is told.
    async fn hung_judge(&self, camera: &str) -> mpsc::Receiver<Notice> {
        let (notices, never_read) = mpsc::channel(1);
        let (camera, frame) = (cam(camera), self.arrival_now().mono);
        let join = FromJudge::Join {
            camera: camera.clone(),
            notices,
        };
        for message in [join, FromJudge::Analysed { camera, frame }] {
            self.service.judges().send(message).await.unwrap();
        }
        settle().await;
        never_read
    }
}

/// The verdict of an event that opens, without a judge and with one that holds a lease.
fn verdict_at_open(is_judged: bool) -> Verdict {
    if is_judged {
        Verdict::Pending
    } else {
        Verdict::None
    }
}

/// R7 (ADR 0007 section 10): a notification is on the feed within 500 ms of its arrival even
/// while the store stalls or fails, and with the intake full. On paused time the elapsed time is
/// exactly what the code waited for: nothing (a step takes no time and never awaits the store).
/// The same with a judge that hangs (#824).
#[tokio::test(start_paused = true)]
async fn a_notification_reaches_the_feed_at_once_whatever_the_store_does() {
    for (mode, is_judged) in [Mode::Ok, Mode::Stall, Mode::Down]
        .into_iter()
        .flat_map(|m| [(m, false), (m, true)])
    {
        let store = FakeStore::with(|s| s.mode = Some(mode));
        let (feed, source) = scripted();
        let r = start(store, vec![("cam-a", source)]);
        let mut sub = r.hub.subscribe();
        settle().await;
        let mut judges = Vec::new();
        if is_judged {
            judges.push(r.hung_judge("cam-a").await);
        }
        let t0 = Instant::now();
        feed.send(r.active("cam-a")).unwrap();
        let t = sub.feed.recv().await.unwrap();
        assert_eq!(t.change, Change::Opened, "{mode:?}");
        assert_eq!(t.event.verdict(), verdict_at_open(is_judged), "{mode:?}");
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "{mode:?}: {:?}",
            t0.elapsed()
        );
        assert_eq!(
            t0.elapsed(),
            Duration::ZERO,
            "{mode:?}: not one timer on the path"
        );
        assert!(r.stop().await, "{mode:?}");
    }
}

/// The same up to a client of the event socket, with a store that hangs or fails and a judge that hangs. The queue to the
/// judge has room for one notice, so all but the first event find it full.
#[tokio::test(start_paused = true)]
async fn a_client_hears_of_an_event_at_once_while_the_store_and_the_judge_hang() {
    for mode in [Mode::Stall, Mode::Down] {
        let store = FakeStore::with(|s| s.mode = Some(mode));
        let (feed, source) = scripted();
        let r = start(store, vec![("cam-a", source)]);
        let dir = tempfile::tempdir().unwrap();
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(dir.path(), private).unwrap();
        let index = wardenlens_index::Index::open(&dir.path().join("index.db")).unwrap();
        let (index, _background) = crate::wiring::index::handles(index);
        let server = rig_of_events(Ports::new(
            index,
            Arc::clone(&r.hub),
            r.service.judges().clone(),
        ));
        let mut client = Client::open(&server, &server.bearers[0]).await;
        while client.message().await["type"] != "snapshot" {}
        let _judge = r.hung_judge("cam-a").await;
        for _ in 0..3 {
            let t0 = Instant::now();
            feed.send(r.active("cam-a")).unwrap();
            let told = client.message().await;
            let took = t0.elapsed();
            assert_eq!(
                (&told["type"], &told["change"]),
                (&"event".into(), &"opened".into())
            );
            assert_eq!(told["event"]["verdict"], "pending", "{mode:?}");
            assert!(took < Duration::from_millis(500), "{mode:?}: {took:?}");
            let lost = SourceItem::Lost {
                camera: cam("cam-a"),
                source: EventSource::Onvif,
                at: r.arrival_now(),
            };
            feed.send(Ok(lost)).unwrap();
            while client.message().await["change"] != "closed" {}
        }
    }
}

/// The same with a hanging judge for every camera (#824).
#[tokio::test(start_paused = true)]
async fn a_full_intake_does_not_delay_the_feed_beyond_the_backlog() {
    for is_judged in [false, true] {
        let store = FakeStore::with(|s| s.mode = Some(Mode::Down));
        let (feed, source) = scripted();
        let r = start(store, vec![("cam-a", source)]);
        let mut sub = r.hub.subscribe();
        settle().await;
        let n = INTAKE_CAPACITY + 200;
        let mut judges = Vec::new();
        if is_judged {
            for i in 0..n {
                judges.push(r.hung_judge(&format!("cam-{i}")).await);
            }
        }
        let t0 = Instant::now();
        for i in 0..n {
            // Distinct cameras: every one opens an event.
            let item = r.active(&format!("cam-{i}"));
            feed.send(item).unwrap();
        }
        for _ in 0..n {
            let t = sub.feed.recv().await.unwrap();
            assert_eq!(t.change, Change::Opened);
            assert_eq!(t.event.verdict(), verdict_at_open(is_judged));
        }
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "{:?}",
            t0.elapsed()
        );
        drop(r);
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_is_produced_before_the_start_up_recovery_has_succeeded() {
    let store = FakeStore::with(|s| s.recover_failures = 3);
    let (feed, source) = scripted();
    let r = start(store, vec![("cam-a", source)]);
    feed.send(r.active("cam-a")).unwrap();
    settle().await;
    assert!(
        r.hub.subscribe().open.is_empty(),
        "the engine does not run yet"
    );
    // 100 + 200 + 400 ms of backoff later the recovery succeeds and the source starts.
    tokio::time::sleep(Duration::from_millis(800)).await;
    settle().await;
    assert_eq!(r.hub.subscribe().open.len(), 1);
    // The recovery came before the first write.
    r.store.state(|s| {
        let first = s.log.first().cloned().unwrap_or_default();
        assert_eq!(first, "recover");
    });
    assert!(r.stop().await);
}

#[tokio::test(start_paused = true)]
async fn a_source_that_fails_for_good_does_not_disturb_another_source() {
    let store = FakeStore::with(|_| {});
    let (bad_tx, bad) = scripted();
    let (good_tx, good) = scripted();
    let r = start(store, vec![("cam-bad", bad), ("cam-good", good)]);
    let mut sub = r.hub.subscribe();
    settle().await;
    bad_tx.send(r.active("cam-bad")).unwrap();
    assert_eq!(
        sub.feed.recv().await.unwrap().event.camera().as_str(),
        "cam-bad"
    );
    bad_tx.send(Err(SourceError::CredentialsRefused)).unwrap();
    // The failed source's event is closed as source_lost, and the other source goes on.
    let t = sub.feed.recv().await.unwrap();
    assert_eq!(
        (t.change, t.event.end_reason()),
        (Change::Closed, Some(EndReason::SourceLost))
    );
    good_tx.send(r.active("cam-good")).unwrap();
    assert_eq!(
        sub.feed.recv().await.unwrap().event.camera().as_str(),
        "cam-good"
    );
    assert!(r.stop().await);
}

#[tokio::test(start_paused = true)]
async fn shutdown_closes_open_events_as_restart_and_persists_them_before_it_returns() {
    let store = FakeStore::with(|_| {});
    let (feed, source) = scripted();
    let r = start(Arc::clone(&store), vec![("cam-a", source)]);
    let mut sub = r.hub.subscribe();
    settle().await;
    feed.send(r.active("cam-a")).unwrap();
    assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    // Let the Opened reach the store, then stop with the event still open.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(store.row(1).unwrap().is_open());
    let hub = Arc::clone(&r.hub);
    assert!(r.stop().await, "stops inside its deadline");
    // By the time `stop` returned the close is in the store: the index (dropped by the caller after
    // this) never sees an event still open.
    let row = store.row(1).unwrap();
    assert!(!row.is_open());
    assert_eq!(row.end_reason(), Some(EndReason::Restart));
    assert!(row.truncated(), "closed as truncated");
    // The feed saw the close and then ended; the order in the store was open before close.
    let t = sub.feed.recv().await.unwrap();
    assert_eq!(
        (t.change, t.event.end_reason()),
        (Change::Closed, Some(EndReason::Restart))
    );
    assert_eq!(
        sub.feed.recv().await.unwrap_err(),
        wardenlens_core::events::FeedError::Closed
    );
    let log = store.state(|s| s.log.clone());
    let at = |needle: &str| log.iter().position(|l| l.contains(needle)).unwrap();
    assert!(at("apply 1 open") < at("apply 1 closed"), "{log:?}");
    assert!(hub.subscribe().open.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_store_that_never_answers_makes_stop_late_not_stuck() {
    let store = FakeStore::with(|s| s.mode = Some(Mode::Stall));
    let (feed, source) = scripted();
    let r = start(store, vec![("cam-a", source)]);
    settle().await;
    feed.send(r.active("cam-a")).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The drain grace is 5 s; a deadline of 1 s is hit first: reported as late, task aborted.
    let t0 = Instant::now();
    let on_time = r
        .service
        .stop(Instant::now() + Duration::from_secs(1))
        .await;
    assert!(!on_time);
    assert!(
        t0.elapsed() <= Duration::from_millis(1_001),
        "{:?}",
        t0.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_before_the_recovery_succeeds_ends_without_starting_anything() {
    let store = FakeStore::with(|s| s.recover_failures = u32::MAX);
    let (feed, source) = scripted();
    let r = start(Arc::clone(&store), vec![("cam-a", source)]);
    feed.send(r.active("cam-a")).unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(r.stop().await);
    assert!(store.state(|s| s.calls.is_empty()));
}

/// A large `Shutdown` step: with many events open, the one step closes every one of them as
/// `restart`, and all of the closes (more than the writer's batch) are persisted before `stop`
/// returns. (The order itself, sources then engine then writer, is pinned end to end by
/// `shutdown_closes_open_events_as_truncated_before_the_index_closes` in `wiring::tests`, which
/// runs on real threads: on this paused single-thread runtime the writer would happen to run
/// after the engine whichever way the two stops were written.)
#[tokio::test(start_paused = true)]
async fn a_large_shutdown_step_is_persisted_in_full_before_stop_returns() {
    let store = FakeStore::with(|_| {});
    let (feed, source) = scripted();
    let r = start(Arc::clone(&store), vec![("cam-a", source)]);
    let mut sub = r.hub.subscribe();
    settle().await;
    let n = 700_u64;
    for i in 0..n {
        feed.send(r.active(&format!("cam-{i}"))).unwrap();
    }
    for _ in 0..n {
        assert_eq!(sub.feed.recv().await.unwrap().change, Change::Opened);
    }
    let hub = Arc::clone(&r.hub);
    assert!(r.stop().await);
    let rows = store.state(|s| s.rows.values().cloned().collect::<Vec<_>>());
    assert_eq!(rows.len(), usize::try_from(n).unwrap());
    assert!(
        rows.iter()
            .all(|e| e.end_reason() == Some(EndReason::Restart)),
        "every event is closed as restart"
    );
    let batches = store.state(|s| s.calls.iter().map(Vec::len).collect::<Vec<_>>());
    assert!(batches.iter().all(|b| *b <= 256), "{batches:?}");
    assert!(hub.subscribe().open.is_empty());
}

/// The wall clock handed to the engine and the store is always inside 2000 to 2099: a clock outside
/// is clamped to the nearest bound, never passed on (ADR 0005).
#[test]
fn the_wall_stamp_is_clamped_into_the_supported_years() {
    use wardenlens_core::time::Timestamp;
    let at = |ms: i64| {
        let clock = EventInputs::<Scripted>::none()
            .with_wall(move || Timestamp::from_unix_millis(ms))
            .wall;
        super::super::wall_ms(&clock)
    };
    assert_eq!(at(0), UnixMs::MIN, "1970");
    assert_eq!(at(-5), UnixMs::MIN);
    assert_eq!(at(T0), ms(T0), "in range: unchanged");
    assert_eq!(at(i64::MAX), UnixMs::MAX, "far future");
    assert_eq!(at(4_200_000_000_000), UnixMs::MAX, "year 2103");
}

/// Adversary tests (#315, round 1).
mod adv_315;
/// Supervision and stop tests (#315, round 2).
mod supervision;
