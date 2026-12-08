//! Adversarial tests, round 3 of PR #599 (#315): what `quiesce` does and does not cover.

use wardenlens_storage::SegmentLookup;

use super::*;

/// A download's `open_segment` runs on a blocking thread that holds the request files, and with
/// them an `Arc` of the request handle (`Storage::open_on(.., Arc::new(request))`), for the whole
/// open: the row read takes and releases a permit (`read_blocking_until`), then the file is opened
/// (an archive open can hang). `quiesce` sees only the permit, so it answers `true` while that
/// thread still holds the cell. **Turned around in #601** (the claim "quiesce true means the
/// index is closed" is narrowed, and the guarantee moved to `SharedIndex::close`, which waits for
/// the cell itself): `quiesce` may answer `true` while the download holds it, but `close` answers
/// `false` until the thread lets go, and `true` (the file reopenable) once it has.
#[tokio::test(flavor = "multi_thread")]
async fn close_waits_for_a_download_thread_that_still_holds_the_index() {
    let Fixture {
        _dir: dir,
        index,
        background,
        ..
    } = Fixture::new(spin);
    let lookup: Arc<dyn SegmentLookup> = Arc::new(index.clone());
    let (looked_up, after_lookup) = std::sync::mpsc::channel::<()>();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let download = std::thread::spawn(move || {
        // The row read: one permit, released when it returns.
        let _ = lookup.get(SegmentId::new(1));
        looked_up.send(()).unwrap();
        // The file open that follows (a slow archive): the thread still holds `lookup`.
        let _ = gate.recv();
        drop(lookup);
    });
    tokio::task::spawn_blocking(move || after_lookup.recv().unwrap())
        .await
        .unwrap();
    // Every permit is free here, so a `quiesce` would answer `true` now: the narrower claim.
    drop(background);
    // `close` is still waiting for the thread, which only the release below ends.
    let closing = tokio::spawn(index.close(tokio::time::Instant::now() + HANG));
    tokio::task::yield_now().await;
    assert!(
        !closing.is_finished(),
        "close answered with the thread alive"
    );
    release.send(()).unwrap();
    assert!(closing.await.unwrap(), "the thread let go inside the bound");
    download.join().unwrap();
    let reopened = Index::open(&dir.path().join("state/index.db"));
    assert!(reopened.is_ok(), "{:?}", reopened.err());
}

/// A request-path closure that panics (an unwinding build) still releases the cell before its
/// permits, so the first `quiesce` that answers `true` leaves the index reopenable.
#[tokio::test(flavor = "multi_thread")]
async fn a_panicking_closure_releases_the_index_before_quiesce_answers() {
    for _ in 0..20 {
        let Fixture {
            _dir: dir,
            index,
            background,
            ..
        } = Fixture::new(spin);
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let caller = index.clone();
        let call = tokio::spawn(async move {
            caller
                .write(move |_| {
                    let _ = gate.recv();
                    panic!("an injected panic in the work");
                })
                .await
        });
        until("the closure runs", || {
            index.cell.outstanding().current.load(Ordering::SeqCst) == 1
        })
        .await;
        release.send(()).unwrap();
        assert!(index.cell.quiesce(HANG).await);
        let answered = call.await.unwrap();
        assert!(answered.is_err(), "a panicked closure is an error");
        drop(index);
        drop(background);
        let reopened = Index::open(&dir.path().join("state/index.db"));
        assert!(reopened.is_ok(), "{:?}", reopened.err());
    }
}

/// SEC-10 scan (round-2 security minor, carried): the events allowed set is chosen by
/// `ends_with("index/events.rs")`, which also matches a file named `events.rs` in any directory
/// whose name ends in `index` (`wiring/live/sub_index/events.rs`). Such a file must get the
/// "no impl for `SharedIndex`" rule, not the allowed set of `wiring/index/events.rs`.
#[test]
fn the_events_allowed_set_is_only_for_wiring_index_events_rs() {
    let code = "impl SharedIndex { fn f(&self) {} }\n\
                impl EventStore for SharedIndex {}\n\
                impl EventLister for SharedIndex {}\n";
    let path = "crates/wardenlens-cli/src/wiring/live/sub_index/events.rs";
    let code = code_only(code);
    let refused = std::panic::catch_unwind(|| check_other_source(path, &code));
    assert!(
        refused.is_err(),
        "{path}: impls for SharedIndex were accepted outside wiring/index/events.rs"
    );
}
