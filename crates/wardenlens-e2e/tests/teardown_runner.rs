//! `Fixture::run` (#471, #469): the async teardown always runs, and a panic of the test body is re-raised
//! after it. A plain `#[tokio::test]` that panics before `finish` leaves only `Drop` to clean up, which
//! cannot await: the directory is left for the next run's cleanup and the permit is released late.
//!
//! Needs a Chrome, so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use common::{GUARD, evaluate_promise, page};
use wardenlens_e2e::error::Error;
use wardenlens_e2e::{Fixture, World};

async fn start() -> Fixture {
    Fixture::start(
        World::new(),
        page("<p>x</p>", "window.__done = Promise.resolve(1);"),
    )
    .await
    .unwrap()
}

/// The page requests another loopback port: interception fails the request and the layers record it.
async fn break_a_rule(f: &Fixture) {
    let v = evaluate_promise(
        &f.page(),
        "fetch('http://127.0.0.1:9/x').then(() => 1, () => 2)",
    )
    .await;
    assert_eq!(v, 2, "the request was not refused");
}

/// `(browser directory, chrome pid)` of the fixture, remembered before the body panics.
type Seen = Arc<Mutex<Option<(PathBuf, u32)>>>;

fn gone(seen: &Seen) -> (bool, bool) {
    let (dir, pid) = seen.lock().unwrap().clone().unwrap();
    (
        !dir.exists(),
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
    )
}

/// A body that panics after the page was used: the panic is the test's failure (its payload intact), and
/// by then Chrome is dead and its directory deleted: the teardown ran.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_panicking_body_is_torn_down_and_its_panic_is_raised_again() {
    tokio::time::timeout(GUARD, async {
        let seen: Seen = Arc::default();
        let slot = seen.clone();
        let task = tokio::spawn(async move {
            let f = start().await;
            f.run(async move |f| {
                f.open("/").await.unwrap();
                *slot.lock().unwrap() = Some((f.browser().dir().to_path_buf(), f.browser().pid()));
                assert!(f.browser().dir().is_dir());
                panic!("the body failed");
            })
            .await
        });
        let join = task.await.unwrap_err();
        assert!(join.is_panic());
        let payload = join.into_panic();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"the body failed"));
        assert_eq!(gone(&seen), (true, true), "(directory gone, chrome gone)");
    })
    .await
    .unwrap();
}

/// A body that completes: its value, with the teardown done.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_completing_body_returns_its_value_after_the_teardown() {
    tokio::time::timeout(GUARD, async {
        let seen: Seen = Arc::default();
        let slot = seen.clone();
        let f = start().await;
        let value = f
            .run(async move |f| {
                f.open("/").await.unwrap();
                *slot.lock().unwrap() = Some((f.browser().dir().to_path_buf(), f.browser().pid()));
                41 + 1
            })
            .await
            .unwrap();
        assert_eq!(value, 42);
        assert_eq!(gone(&seen), (true, true));
    })
    .await
    .unwrap();
}

/// A body that completes but whose page broke a rule: the check's failure is the result, and the teardown
/// still ran.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_violation_is_the_result_and_the_teardown_still_ran() {
    tokio::time::timeout(GUARD, async {
        let seen: Seen = Arc::default();
        let slot = seen.clone();
        let f = start().await;
        let err = f
            .run(async move |f| {
                f.open("/").await.unwrap();
                *slot.lock().unwrap() = Some((f.browser().dir().to_path_buf(), f.browser().pid()));
                break_a_rule(f).await;
            })
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Violations { .. }), "{err}");
        assert_eq!(gone(&seen), (true, true));
    })
    .await
    .unwrap();
}

/// A panic **and** a violation: the panic wins and the teardown ran.
#[tokio::test]
#[ignore = "needs Chrome; run by scripts/gate-ui"]
async fn a_panic_wins_over_a_violation() {
    tokio::time::timeout(GUARD, async {
        let seen: Seen = Arc::default();
        let slot = seen.clone();
        let task = tokio::spawn(async move {
            let f = start().await;
            f.run(async move |f| {
                f.open("/").await.unwrap();
                *slot.lock().unwrap() = Some((f.browser().dir().to_path_buf(), f.browser().pid()));
                break_a_rule(f).await;
                panic!("both");
            })
            .await
        });
        let join = task.await.unwrap_err();
        assert_eq!(join.into_panic().downcast_ref::<&str>(), Some(&"both"));
        assert_eq!(gone(&seen), (true, true));
    })
    .await
    .unwrap();
}
