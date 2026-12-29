//! Adversarial tests, round 3 of PR #599 (#315). Synthetic temporary sites only.
//!
//! **Turned around in #601**: the claim cannot be made true for a set-up that never ends (it is
//! abandoned at the stop on purpose, so that it cannot hold the stop), so `run` now answers
//! `IndexBusyAtShutdown` (exit 1), never `Clean`, while it holds the index; and once it lets go
//! the file reopens.
//!
//! The claim under attack (05af592, `shut_down_and_close`): "waiting for [the index closures]
//! makes `run` returning mean that the index is closed", with the implementer's note that every
//! other holder (the `BackgroundIndex` callers) is joined by `stop_all`.

use std::sync::Mutex;

use super::*;

/// A stop that arrives while a camera's recorder is being built abandons the set-up (by design:
/// "a set-up that hangs must not hold the stop"). The abandoned blocking closure holds a clone of
/// the background handle, and so the index; it is neither a request-path closure (`quiesce` does
/// not see it) nor joined by `stop_all`. `run` therefore must not answer `Clean`: it waits for the
/// index, within `index_drain`, and answers `IndexBusyAtShutdown`; when the set-up ends the index
/// closes and reopens.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_with_a_camera_set_up_abandoned_is_not_clean_and_the_index_closes_when_it_ends() {
    let site = Site::new();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let entered = Mutex::new(Some(entered_tx));
    let release = Mutex::new(release_rx);
    let mut tuning = quick();
    // The wait for the index is shortened, not skipped: it is what the test is about.
    tuning.index_drain = Duration::from_millis(200);
    tuning.before_recorder = Some(Arc::new(move || {
        if let Some(tx) = entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let _ = release.lock().unwrap().recv();
    }));
    let (_tx, rx) = mpsc::unbounded_channel();
    let svc = site
        .start(
            vec![CameraInput {
                registration: None,
                camera: camera("cam-ok", "192.0.2.10"),
                source: Fake::Live(Some(rx)),
                sub: None,
            }],
            tuning,
        )
        .await;
    tokio::task::spawn_blocking(move || entered_rx.recv().unwrap())
        .await
        .unwrap();
    let (_, result) = svc.shutdown().await;
    assert!(
        matches!(result, Err(ServeError::IndexBusyAtShutdown)),
        "{result:?}"
    );
    // The set-up ends: its handle goes with the abandoned task, and the file opens afresh.
    release_tx.send(()).unwrap();
    eventually("the abandoned set-up let go of the index", || async {
        Index::open(site.config.database_path()).is_ok()
    })
    .await;
}
