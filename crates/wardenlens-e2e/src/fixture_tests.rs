//! Unit tests of the panic handling of [`Fixture::run`] (`catch` and `settle`). That the whole runner
//! tears a real browser down after a panicking body is measured in `tests/teardown_runner.rs`.

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

fn message(payload: &Payload) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_body_that_completes_gives_its_value() {
    assert_eq!(catch(async { 7 }).await.unwrap(), 7);
}

#[tokio::test]
async fn a_panic_in_the_first_poll_is_caught_with_its_payload() {
    let err = tokio::time::timeout(
        Duration::from_secs(30),
        catch(async { panic!("boom-first") }),
    )
    .await
    .expect("catch never finished")
    .unwrap_err();
    assert_eq!(message(&err), "boom-first");
}

/// The panic happens after an await that returned `Pending`: it must be caught in a later poll too.
#[tokio::test]
async fn a_panic_after_a_suspension_is_caught() {
    // A hang guard: a `catch` that swallows the panic and stays pending must fail, not hang.
    let err = tokio::time::timeout(
        Duration::from_secs(30),
        catch(async {
            tokio::task::yield_now().await;
            panic!("boom-later");
        }),
    )
    .await
    .expect("catch never finished")
    .unwrap_err();
    assert_eq!(message(&err), "boom-later");
}

#[tokio::test]
async fn a_completed_body_with_a_clean_end_is_its_value() {
    assert_eq!(settle(Ok(3), Ok(())).unwrap(), 3);
}

#[tokio::test]
async fn a_completed_body_with_a_failed_end_is_the_failure() {
    let err = settle(Ok(3), Err(Error::Router("check".into()))).unwrap_err();
    assert!(err.to_string().contains("check"), "{err}");
}

/// The order the runner relies on: the end-of-test work runs between the catch and the re-raise, and the
/// re-raised payload is the original one, also when the end of the test failed too.
#[tokio::test]
async fn the_end_runs_before_the_panic_is_raised_again_with_its_original_payload() {
    for end in [Ok(()), Err(Error::Router("second failure".into()))] {
        let ended = Arc::new(AtomicBool::new(false));
        let flag = ended.clone();
        let task = tokio::spawn(async move {
            let outcome = catch(async { panic!("the body") }).await;
            flag.store(true, Ordering::SeqCst);
            settle::<()>(outcome, end)
        });
        let join = tokio::time::timeout(Duration::from_secs(30), task)
            .await
            .expect("the task never finished")
            .unwrap_err();
        assert!(join.is_panic());
        assert!(ended.load(Ordering::SeqCst), "the end did not run first");
        assert_eq!(message(&join.into_panic()), "the body");
    }
}
