//! The maintenance task: the heartbeat, the orphan sweep and retention on the storage tick.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use tokio::sync::watch;
use wardenlens_core::storage::StorageSnapshot;
use wardenlens_ingest::CancelToken;

use super::super::hub::Hub;
use super::super::maintenance::{self, Cadence, PRUNE_EVERY, SWEEP_EVERY, TOUCH_EVERY};
use super::*;

struct Rig {
    hub: Arc<Hub>,
    store: Arc<FakeStore>,
    storage: watch::Sender<StorageSnapshot>,
    wall: Arc<AtomicU64>,
    stop: CancelToken,
    task: tokio::task::JoinHandle<()>,
}

fn rig() -> Rig {
    let hub = Arc::new(Hub::new());
    let store = FakeStore::with(|_| {});
    let (storage, rx) = watch::channel(StorageSnapshot::initial());
    let wall = Arc::new(AtomicU64::new(u64::try_from(T0).unwrap()));
    let stop = CancelToken::new();
    let clock = WallClock::system().clone();
    let _ = clock;
    let task = tokio::spawn(maintenance::run(
        Arc::clone(&store),
        Arc::clone(&hub),
        EventInputs::<NoSource>::none()
            .with_wall(wall_clock(&wall))
            .wall,
        rx,
        Cadence::default(),
        stop.clone(),
    ));
    Rig {
        hub,
        store,
        storage,
        wall,
        stop,
        task,
    }
}

impl Rig {
    async fn end(self) {
        self.stop.cancel();
        tokio::time::timeout(Duration::from_secs(1), self.task)
            .await
            .unwrap()
            .unwrap();
    }

    async fn run_for(&self, d: Duration) {
        tokio::time::sleep(d).await;
        settle().await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_heartbeat_touches_every_open_event_each_thirty_seconds_and_not_before() {
    let r = rig();
    r.hub
        .publish(vec![opened(1, 1), opened(2, 2), closed(3, 2)]);
    r.run_for(TOUCH_EVERY.checked_sub(Duration::from_millis(1)).unwrap())
        .await;
    assert!(
        r.store.state(|s| s.touches.is_empty()),
        "not before the interval"
    );
    r.wall.store(
        u64::try_from(T0).unwrap() + 30_000,
        std::sync::atomic::Ordering::SeqCst,
    );
    r.run_for(Duration::from_millis(2)).await;
    let touches = r.store.state(|s| s.touches.clone());
    assert_eq!(touches.len(), 1);
    assert_eq!(
        touches[0].0,
        vec![eid(1)],
        "only the open event: 2 was closed"
    );
    assert_eq!(touches[0].1, ms(T0 + 30_000), "stamped with the wall clock");
    r.run_for(TOUCH_EVERY).await;
    assert_eq!(r.store.state(|s| s.touches.len()), 2, "and again");
    r.end().await;
}

#[tokio::test(start_paused = true)]
async fn the_sweep_runs_every_minute_with_open_queued_and_in_flight_ids_as_keep() {
    let r = rig();
    r.hub.publish(vec![opened(1, 1), opened(2, 2)]);
    // Id 1 is in flight, id 2 is open and 3 is a queued close.
    let taken = r.hub.take_batch(1);
    assert_eq!(taken.len(), 1);
    r.hub.publish(vec![closed(3, 3)]);
    r.run_for(SWEEP_EVERY.checked_sub(Duration::from_millis(1)).unwrap())
        .await;
    assert!(r.store.state(|s| s.sweeps.is_empty()));
    r.run_for(Duration::from_millis(2)).await;
    let sweeps = r.store.state(|s| s.sweeps.clone());
    assert_eq!(sweeps.len(), 1);
    let mut keep: Vec<u64> = sweeps[0].0.iter().map(|i| i.get()).collect();
    keep.sort_unstable();
    keep.dedup();
    assert_eq!(keep, [1, 2, 3]);
    r.end().await;
}

#[tokio::test(start_paused = true)]
async fn retention_runs_on_the_first_storage_tick_and_then_at_most_every_five_minutes() {
    let r = rig();
    r.run_for(Duration::from_secs(1)).await;
    assert_eq!(
        r.store.state(|s| s.prunes),
        0,
        "no storage tick yet, no retention"
    );
    let first = tokio::time::Instant::now();
    r.storage.send_replace(StorageSnapshot::initial());
    r.run_for(Duration::from_millis(1)).await;
    assert_eq!(
        r.store.state(|s| s.prunes),
        1,
        "the first tick runs it at once"
    );
    // Storage ticks every 30 s in production; ticks inside the floor do nothing.
    for _ in 0..9 {
        r.run_for(Duration::from_secs(30)).await;
        r.storage.send_replace(StorageSnapshot::initial());
        r.run_for(Duration::from_millis(1)).await;
    }
    assert_eq!(
        r.store.state(|s| s.prunes),
        1,
        "270 s in: still inside the floor"
    );
    tokio::time::sleep_until(first + PRUNE_EVERY - Duration::from_millis(1)).await;
    r.storage.send_replace(StorageSnapshot::initial());
    r.run_for(Duration::from_millis(0)).await;
    assert_eq!(
        r.store.state(|s| s.prunes),
        1,
        "one millisecond short of five minutes"
    );
    tokio::time::sleep_until(first + PRUNE_EVERY).await;
    r.storage.send_replace(StorageSnapshot::initial());
    r.run_for(Duration::from_millis(0)).await;
    assert_eq!(r.store.state(|s| s.prunes), 2, "at five minutes");
    r.end().await;
}

#[tokio::test(start_paused = true)]
async fn a_closed_storage_channel_neither_spins_nor_stops_the_other_duties() {
    let Rig {
        hub,
        store,
        storage,
        wall: _,
        stop,
        task,
    } = rig();
    drop(storage);
    hub.publish(vec![opened(1, 1)]);
    tokio::time::sleep(TOUCH_EVERY + Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(store.state(|s| s.touches.len()), 1);
    assert_eq!(store.state(|s| s.prunes), 0);
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
}
