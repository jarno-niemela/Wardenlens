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

/// TEST-9: the two thresholds, each on both sides: by count (10 failures, however quick) and by
/// time (30 s, however few failures).
#[tokio::test(start_paused = true)]
async fn ten_failures_or_thirty_seconds_raise_the_health_error_and_fewer_do_not() {
    let quick = Duration::from_millis(100);
    let slow = Duration::from_secs(8);
    for (failures, first, cap, loud) in [
        (9_u32, quick, quick, false),
        (10, quick, quick, true),
        (3, slow, Duration::from_secs(30), false),
        (4, slow, Duration::from_secs(30), true),
    ] {
        let capture = crate::wiring::ui::tests::Capture::default();
        let _guard = tracing::subscriber::set_default(capture.subscriber());
        let store = FakeStore::with(|s| s.recover_failures = failures);
        let t = Tuning {
            startup_first: first,
            startup_cap: cap,
            ..tuning()
        };
        startup(&*store, &WallClock::system(), &t, &CancelToken::new())
            .await
            .unwrap();
        let text = capture.text();
        assert_eq!(
            text.contains("events_startup_blocked"),
            loud,
            "{failures} failures, first wait {first:?}: {text}"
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
