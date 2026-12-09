//! #601: what `quiesce` and `close` guarantee about the index handles that outlive a closure.

use wardenlens_core::token_store::TokenStore;
use wardenlens_storage::{LookupError, SegmentLookup};

use super::*;

/// Every way into the index from the request path, as one call each.
#[derive(Debug, Clone, Copy)]
enum Entry {
    Read,
    PreauthRead,
    Write,
    TokenFind,
    SegmentRow,
}

const ENTRIES: [Entry; 5] = [
    Entry::Read,
    Entry::PreauthRead,
    Entry::Write,
    Entry::TokenFind,
    Entry::SegmentRow,
];

/// Calls `entry` and says whether it answered `Failed` (a closed cell) without running its work.
async fn refused_as_closed(index: &SharedIndex, entry: Entry, token: &Token) -> bool {
    let ran = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&ran);
    let refused = match entry {
        Entry::Read => matches!(
            index
                .read(move |_| {
                    seen.fetch_add(1, Ordering::SeqCst);
                })
                .await,
            Err(RequestError::Failed)
        ),
        Entry::PreauthRead => matches!(
            index
                .read_preauth(move |_| {
                    seen.fetch_add(1, Ordering::SeqCst);
                })
                .await,
            Err(RequestError::Failed)
        ),
        Entry::Write => matches!(
            index
                .write(move |_| {
                    seen.fetch_add(1, Ordering::SeqCst);
                })
                .await,
            Err(RequestError::Failed)
        ),
        Entry::TokenFind => matches!(
            index.find(token.id()).await,
            Err(wardenlens_core::token_store::TokenStoreError::Failed)
        ),
        Entry::SegmentRow => {
            let lookup = index.clone();
            let got = tokio::task::spawn_blocking(move || lookup.get(SegmentId::new(1)))
                .await
                .unwrap();
            matches!(got, Err(LookupError::Failed))
        }
    };
    refused && ran.load(Ordering::SeqCst) == 0
}

/// After `quiesce` answered `true`, no closure starts: every entry (the asynchronous ones and the
/// download's blocking row read) refuses at once instead of taking the permits that `quiesce`
/// just released. Before it, every entry works (the table's control).
#[tokio::test(flavor = "multi_thread")]
async fn after_a_quiesce_no_entry_starts_a_closure() {
    for entry in ENTRIES {
        let Fixture {
            index,
            background,
            token,
            ..
        } = Fixture::new(spin);
        assert!(
            !refused_as_closed(&index, entry, &token).await,
            "{entry:?}: refused before the quiesce"
        );
        assert!(index.cell.quiesce(HANG).await);
        assert!(
            refused_as_closed(&index, entry, &token).await,
            "{entry:?}: a closure started after the quiesce"
        );
        drop(background);
    }
}

/// A `quiesce` that times out closes nothing: the closure that made it time out ends, and the
/// entries work again (the permits are not closed on a miss).
#[tokio::test(flavor = "multi_thread")]
async fn a_quiesce_that_missed_leaves_the_index_usable() {
    let Fixture {
        index,
        background,
        token,
        ..
    } = Fixture::new(spin);
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let caller = index.clone();
    let call = tokio::spawn(async move {
        caller
            .write(move |_| {
                let _ = gate.recv();
            })
            .await
    });
    until("the closure runs", || {
        index.cell.outstanding().current.load(Ordering::SeqCst) == 1
    })
    .await;
    assert!(!index.cell.quiesce(Duration::from_millis(20)).await);
    release.send(()).unwrap();
    call.await.unwrap().unwrap();
    for entry in ENTRIES {
        assert!(
            !refused_as_closed(&index, entry, &token).await,
            "{entry:?}: closed by a quiesce that answered false"
        );
    }
    drop(background);
}

/// What can hold the cell past the permit window, one row each: `close` answers `false` while it
/// does and `true`, with the file reopenable, once it is gone.
#[derive(Debug, Clone, Copy)]
enum Holder {
    SharedClone,
    BackgroundClone,
    LookupObject,
}

const HOLDERS: [Holder; 3] = [
    Holder::SharedClone,
    Holder::BackgroundClone,
    Holder::LookupObject,
];

fn hold(
    holder: Holder,
    index: &SharedIndex,
    background: &BackgroundIndex,
) -> Box<dyn std::any::Any + Send> {
    match holder {
        Holder::SharedClone => Box::new(index.clone()),
        Holder::BackgroundClone => Box::new(background.clone()),
        Holder::LookupObject => {
            let lookup: Arc<dyn SegmentLookup> = Arc::new(index.clone());
            Box::new(lookup)
        }
    }
}

/// Held through the bound: `close` answers `false` and the file is not reopenable; the holder
/// then goes and the file is. (A cell is closed once: a second `close` would find its permits
/// closed, so each half is its own cell.)
#[tokio::test(flavor = "multi_thread")]
async fn close_is_false_while_any_kind_of_handle_is_held() {
    for holder in HOLDERS {
        let Fixture {
            _dir: dir,
            index,
            background,
            ..
        } = Fixture::new(spin);
        let held = hold(holder, &index, &background);
        drop(background);
        let state = dir.path().join("state/index.db");
        let until = tokio::time::Instant::now() + Duration::from_millis(30);
        assert!(!close(index, until).await, "{holder:?}: closed while held");
        assert!(
            Index::open(&state).is_err(),
            "{holder:?}: it was not closed"
        );
        drop(held);
        assert!(Index::open(&state).is_ok(), "{holder:?}: not reopenable");
    }
}

/// Released during the wait: `close` answers `true`, and the file is reopenable at once.
#[tokio::test(flavor = "multi_thread")]
async fn close_is_true_once_any_kind_of_handle_is_released() {
    for holder in HOLDERS {
        let Fixture {
            _dir: dir,
            index,
            background,
            ..
        } = Fixture::new(spin);
        let held = hold(holder, &index, &background);
        drop(background);
        let state = dir.path().join("state/index.db");
        let closing = tokio::spawn(close(index, tokio::time::Instant::now() + HANG));
        drop(held);
        assert!(
            closing.await.unwrap(),
            "{holder:?}: not closed after the release"
        );
        assert!(Index::open(&state).is_ok(), "{holder:?}: not reopenable");
    }
}

/// Blocks inside the cell's drop, before the `Index` is dropped (it is declared before `mutex`).
struct HoldDrop {
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Drop for HoldDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let _ = self.release.lock().unwrap().recv();
    }
}

/// `close` waits for the **end** of the cell's drop, not for the strong count (which is zero
/// before the drop runs). The last handle is dropped on a plain thread that is held inside the
/// drop, before the `Index` closes; `close` must not answer `true` until the gate opens, and the
/// file opens at once after. Paused time: the wait is virtual, the holder is a plain thread.
#[tokio::test(start_paused = true)]
async fn close_waits_for_the_end_of_the_cells_drop_and_the_file_then_opens() {
    let dir = tempfile::tempdir().unwrap();
    let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let clock: Arc<dyn MonotonicClock> = Arc::new(FakeClock::default());
    let sleeper: Arc<dyn Sleeper> = Arc::new(SpinSleeper);
    let mut cell = IndexCell::new(open_index(dir.path()), clock, sleeper);
    cell.set_drop_hook(Box::new(HoldDrop {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
    }));
    let cell = Arc::new(cell);
    let index = SharedIndex {
        cell: Arc::clone(&cell),
    };
    let weak = Arc::downgrade(&cell);
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        wait.recv().unwrap();
        drop(cell);
    });
    let mut closing = tokio::spawn(close(index, tokio::time::Instant::now() + HANG));
    until("close dropped its handle", || weak.strong_count() == 1).await;
    go.send(()).unwrap();
    // The holder is inside the cell's drop (the count is already zero), the `Index` still open.
    entered.recv().unwrap();
    let early = tokio::time::timeout(Duration::from_secs(10), &mut closing).await;
    assert!(early.is_err(), "close answered while the cell was dropping");
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    assert!(closing.await.unwrap(), "closed once the drop ended");
    assert!(Index::open(&dir.path().join("state/index.db")).is_ok());
}

/// The cell signals only at the end of its drop: nothing while a handle lives, and every
/// receiver (a cell may be asked twice) sees it once the last field is gone.
#[tokio::test]
async fn the_closed_signal_fires_only_when_the_cell_is_gone() {
    let Fixture {
        index, background, ..
    } = Fixture::new(spin);
    let mut first = index.cell.closed();
    let mut second = index.cell.closed();
    assert!(
        matches!(first.has_changed(), Ok(false)),
        "signalled while held"
    );
    drop(index);
    assert!(
        matches!(second.has_changed(), Ok(false)),
        "signalled with one handle left"
    );
    drop(background);
    assert!(
        first.has_changed().is_err(),
        "not signalled when the cell is gone"
    );
    assert!(first.changed().await.is_err());
    assert!(second.changed().await.is_err());
}
