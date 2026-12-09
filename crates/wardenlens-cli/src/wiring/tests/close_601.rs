//! Closing the index at the stop (#601): the bound, the answer when it is still held, and the
//! variant that names it. The paused-time tests move tokio time only; no real clock or sleep.

use tokio::sync::oneshot;

use super::*;

/// A site's index as the two handles `run` builds.
fn handles_of(site: &Site) -> (index::SharedIndex, index::BackgroundIndex) {
    index::handles(Index::open(site.config.database_path()).unwrap())
}

/// `drain_until`: `drain` from now, never past the deadline, and never a panic on a value that
/// cannot be represented. Every row is (remaining until the deadline, drain, expected offset).
#[tokio::test(start_paused = true)]
async fn the_wait_for_the_index_is_the_drain_but_never_past_the_deadline() {
    let now = Instant::now();
    let ms = Duration::from_millis;
    let table = [
        // The drain fits in what is left: the drain.
        (ms(10_000), ms(3_000), ms(3_000)),
        // The drain is longer than what is left: what is left (the 10 s stay 10 s).
        (ms(1_000), ms(3_000), ms(1_000)),
        // Exactly what is left.
        (ms(3_000), ms(3_000), ms(3_000)),
        // The stop used the whole deadline: no wait at all.
        (ms(0), ms(3_000), ms(0)),
        // A zero drain waits for nothing.
        (ms(10_000), ms(0), ms(0)),
        // A drain that cannot be represented is the deadline, not a panic and not "now".
        (ms(10_000), Duration::MAX, ms(10_000)),
    ];
    for (left, drain, expect) in table {
        assert_eq!(
            drain_until(now, now + left, drain),
            now + expect,
            "left {left:?}, drain {drain:?}"
        );
    }
    // A deadline already in the past stays in the past.
    let past = now + ms(10);
    tokio::time::advance(ms(50)).await;
    assert_eq!(drain_until(Instant::now(), past, ms(3_000)), past);
}

/// The timeout branch of the stop (the old `quiesce` miss): a closure that holds a permit past
/// the bound is an error naming the index, never `Ok`. The closure cannot end before the release
/// at the end of the test, so the answer does not depend on speed.
#[tokio::test(start_paused = true)]
async fn a_closure_still_running_at_the_bound_is_an_error_not_a_clean_stop() {
    let site = Site::new();
    let (shared, background) = handles_of(&site);
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let (running_tx, running) = oneshot::channel::<()>();
    let caller = shared.clone();
    let call = tokio::spawn(async move {
        caller
            .write(move |_| {
                let _ = running_tx.send(());
                let _ = gate.recv();
            })
            .await
    });
    running.await.unwrap();
    let started = Instant::now();
    let closing = tokio::spawn(close_index(shared, started + Duration::from_secs(3)));
    // A blocking closure in flight stops tokio from advancing paused time by itself, so the
    // test moves it: first to just before the bound (still waiting), then to the bound.
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(2_999)).await;
    tokio::task::yield_now().await;
    assert!(!closing.is_finished(), "answered before the bound");
    tokio::time::advance(Duration::from_millis(1)).await;
    let result = closing.await.unwrap();
    assert!(
        matches!(result, Err(ServeError::IndexBusyAtShutdown)),
        "{result:?}"
    );
    release.send(()).unwrap();
    call.await.unwrap().unwrap();
    drop(background);
}

/// The same bound for a holder that is not a closure: a handle somebody keeps. Present at the
/// bound: an error; gone before it: `Ok`, at the moment it goes (no wait for the whole bound).
#[tokio::test(start_paused = true)]
async fn a_handle_kept_past_the_bound_is_an_error_and_one_released_before_it_is_not() {
    for (held_for, ok) in [
        (Duration::from_secs(1), true),
        (Duration::from_secs(5), false),
    ] {
        let site = Site::new();
        let (shared, background) = handles_of(&site);
        let keeper = background.clone();
        let release = tokio::spawn(async move {
            tokio::time::sleep(held_for).await;
            drop(keeper);
        });
        drop(background);
        let started = Instant::now();
        let result = close_index(shared, started + Duration::from_secs(3)).await;
        assert_eq!(result.is_ok(), ok, "held for {held_for:?}: {result:?}");
        let took = started.elapsed();
        if ok {
            assert!(
                took >= held_for && took < Duration::from_secs(3),
                "{took:?}"
            );
        } else {
            assert_eq!(took, Duration::from_secs(3));
        }
        release.abort();
    }
}

/// With nothing holding it, closing is immediate and `Ok`, even at an already passed bound.
#[tokio::test(start_paused = true)]
async fn an_index_nobody_holds_closes_at_once() {
    let site = Site::new();
    let (shared, background) = handles_of(&site);
    drop(background);
    let started = Instant::now();
    close_index(shared, started).await.unwrap();
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert!(Index::open(site.config.database_path()).is_ok());
}
