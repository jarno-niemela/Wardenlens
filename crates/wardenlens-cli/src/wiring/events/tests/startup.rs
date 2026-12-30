//! Start-up (ADR 0007 section 5): the recovery and the id seed come before the engine, with
//! retries, and `events_startup_blocked` is raised after ten failures or thirty seconds.

use std::time::Duration;

use tokio::time::Instant;
use wardenlens_ingest::CancelToken;

use super::super::startup;
use super::*;

fn tuning() -> Tuning {
    Tuning::default()
}

#[tokio::test(start_paused = true)]
async fn the_recovery_runs_first_and_the_engine_is_seeded_from_the_store() {
    let store = FakeStore::with(|s| {
        s.seed = 41;
        s.recovered = 3;
    });
    let id = startup(
        &*store,
        &WallClock::system(),
        &tuning(),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(id.get(), 41);
    assert_eq!(store.state(|s| s.log.clone()), ["recover"]);
}

#[tokio::test(start_paused = true)]
async fn a_failing_store_is_retried_with_a_doubling_backoff_until_it_answers() {
    let store = FakeStore::with(|s| {
        s.seed = 7;
        s.recover_failures = 4;
    });
    let t0 = Instant::now();
    let id = startup(
        &*store,
        &WallClock::system(),
        &tuning(),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(id.get(), 7);
    // 100 + 200 + 400 + 800 ms of waiting for four failures.
    assert_eq!(t0.elapsed(), Duration::from_millis(1_500));
    assert_eq!(store.state(|s| s.recover_calls), 5);
}

#[tokio::test(start_paused = true)]
async fn the_backoff_is_capped() {
    let store = FakeStore::with(|s| s.recover_failures = 12);
    let t = Tuning {
        startup_cap: Duration::from_secs(1),
        ..tuning()
    };
    let t0 = Instant::now();
    startup(&*store, &WallClock::system(), &t, &CancelToken::new())
        .await
        .unwrap();
    // 100, 200, 400, 800, then 1 s for the eight others.
    assert_eq!(t0.elapsed(), Duration::from_millis(1_500 + 8_000));
}

/// TEST-9: the two thresholds of the start-up health error, each on both sides: by count (10
/// failures, however quick) and by time (30 s, however few failures).
#[test]
fn ten_failures_or_thirty_seconds_raise_the_health_error_and_fewer_do_not() {
    let secs = Duration::from_secs;
    for (failures, waited, loud) in [
        (1, secs(0), false),
        (9, secs(29), false),
        (10, secs(0), true),
        (11, secs(0), true),
        (1, Duration::from_millis(29_999), false),
        (1, secs(30), true),
        (3, secs(31), true),
    ] {
        assert_eq!(
            super::super::startup_blocked(failures, waited),
            loud,
            "{failures} failures over {waited:?}"
        );
    }
}

/// The same thresholds through the real loop: nine quick failures leave the tenth call a success
/// (never loud), and a slow store crosses 30 s on its fourth failure.
#[tokio::test(start_paused = true)]
async fn the_loop_raises_the_health_error_at_the_thresholds() {
    for (failures, first, cap) in [
        (
            10_u32,
            Duration::from_millis(100),
            Duration::from_millis(100),
        ),
        (4, Duration::from_secs(8), Duration::from_secs(30)),
    ] {
        let store = FakeStore::with(|s| s.recover_failures = failures);
        let t = Tuning {
            startup_first: first,
            startup_cap: cap,
            ..tuning()
        };
        let t0 = Instant::now();
        startup(&*store, &WallClock::system(), &t, &CancelToken::new())
            .await
            .unwrap();
        assert_eq!(store.state(|s| s.recover_calls), failures + 1);
        // The wait really is what the thresholds are judged against.
        assert!(
            super::super::startup_blocked(failures, t0.elapsed()),
            "{failures} failures over {:?}",
            t0.elapsed()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_start_up_ends_it_without_a_seed() {
    let store = FakeStore::with(|s| s.recover_failures = u32::MAX);
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let task = tokio::spawn(async move {
        startup(&*store, &WallClock::system(), &Tuning::default(), &c).await
    });
    tokio::time::sleep(Duration::from_secs(5)).await;
    cancel.cancel();
    assert!(task.await.unwrap().is_none());
}

/// A failed start-up attempt is logged with the store's error (never silent, ERR-6).
#[tokio::test(start_paused = true)]
async fn a_failed_start_up_attempt_logs_the_stores_error() {
    let logs = capture_logs();
    let store = FakeStore::with(|s| s.recover_failures = 1);
    startup(
        &*store,
        &WallClock::system(),
        &tuning(),
        &CancelToken::new(),
    )
    .await
    .unwrap();
    let text = logs.text();
    assert!(
        text.contains("error=fake store failure (permanent: false)"),
        "{text}"
    );
}

/// Every retry asks with the time of the start: what the recorders store meanwhile must not count
/// as the end of the last run.
#[tokio::test(start_paused = true)]
async fn every_attempt_of_the_recovery_gets_the_time_of_the_start() {
    let store = FakeStore::with(|s| s.recover_failures = 2);
    let now = Arc::new(AtomicU64::new(u64::try_from(T0).unwrap()));
    let clock = wall_clock(&now);
    let ticking = move || {
        now.fetch_add(1_000, Ordering::SeqCst);
        clock()
    };
    let wall = WallClock(Some(Arc::new(ticking)));
    startup(&*store, &wall, &tuning(), &CancelToken::new())
        .await
        .unwrap();
    assert_eq!(store.state(|s| s.recover_nows.clone()), [ms(T0 + 1_000); 3]);
}
