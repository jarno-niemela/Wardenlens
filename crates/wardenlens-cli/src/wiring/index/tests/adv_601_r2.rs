//! #601 round 2 adversary: the drop order the closed signal relies on, and `close` at the edges
//! of its bound. Synthetic temporary sites only; paused tokio time where time matters.

use std::path::PathBuf;
use std::sync::Mutex;

use wardenlens_storage::SegmentLookup;

use super::*;

/// What a probe saw from inside the cell's drop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Seen {
    /// `Index::open` on the same file succeeded (the cell's `Index` was already dropped).
    reopenable: bool,
    /// The closed signal had already fired (`has_changed` answered an error).
    signalled: bool,
}

/// Probes, from its own drop, whether the `Index` is closed and whether the closed signal fired.
struct Probe {
    path: PathBuf,
    rx: Mutex<Option<tokio::sync::watch::Receiver<()>>>,
    out: Arc<Mutex<Option<Seen>>>,
}

impl Probe {
    fn look(&self) {
        let rx = self.rx.lock().unwrap().take();
        let signalled = rx.is_none_or(|rx| rx.has_changed().is_err());
        let reopenable = Index::open(&self.path).is_ok();
        *self.out.lock().unwrap() = Some(Seen {
            reopenable,
            signalled,
        });
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.look();
    }
}

/// The probe as the test drop hook: dropped **before** `mutex`.
struct ProbeHook {
    _probe: Probe,
}

/// A sleeper (dropped after `mutex`, before `closed`) that hands the cell's own receiver to its
/// probe as it is dropped: the receiver is made after the cell exists.
struct Late {
    inner: Probe,
    slot: Arc<Mutex<Option<tokio::sync::watch::Receiver<()>>>>,
}
impl Sleeper for Late {
    fn sleep(&self, _: Duration) {}
}
impl Drop for Late {
    fn drop(&mut self) {
        *self.inner.rx.lock().unwrap() = self.slot.lock().unwrap().take();
    }
}

/// The order the whole guarantee rests on, pinned from inside the drop: by the time a field
/// declared after `mutex` (the sleeper) is dropped, the `Index` is closed (the file reopens) and
/// the closed signal has **not** fired yet; it fires only after. A sender moved before `mutex`
/// would fail the first half, an `Index` moved after the sender the second.
#[test]
fn between_the_index_and_the_closed_sender_the_file_is_closed_and_the_signal_not_yet_sent() {
    let dir = tempfile::tempdir().unwrap();
    let index = open_index(dir.path());
    let path = dir.path().join("state/index.db");
    let out = Arc::new(Mutex::new(None));
    let rx_slot = Arc::new(Mutex::new(None));
    let late = Late {
        inner: Probe {
            path,
            rx: Mutex::new(None),
            out: Arc::clone(&out),
        },
        slot: Arc::clone(&rx_slot),
    };
    let clock: Arc<dyn MonotonicClock> = Arc::new(FakeClock::default());
    let sleeper: Arc<dyn Sleeper> = Arc::new(late);
    let cell = IndexCell::new(index, clock, sleeper);
    let after = cell.closed();
    *rx_slot.lock().unwrap() = Some(cell.closed());
    drop(cell);
    let seen = out.lock().unwrap().expect("the probe ran");
    assert_eq!(
        seen,
        Seen {
            reopenable: true,
            signalled: false
        },
        "inside the drop of a field after `mutex`"
    );
    assert!(
        after.has_changed().is_err(),
        "signalled once the cell is gone"
    );
}

/// The test hook is declared before `mutex`: inside its drop the `Index` is still open (the
/// file does not reopen) and the signal has not fired. Pins the other half of the order the
/// `ticket_601` drop-hook tests rely on.
#[test]
fn inside_the_drop_hook_the_index_is_still_open_and_the_signal_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    let index = open_index(dir.path());
    let path = dir.path().join("state/index.db");
    let out = Arc::new(Mutex::new(None));
    let clock: Arc<dyn MonotonicClock> = Arc::new(FakeClock::default());
    let sleeper: Arc<dyn Sleeper> = Arc::new(SpinSleeper);
    let mut cell = IndexCell::new(index, clock, sleeper);
    let rx = cell.closed();
    cell.set_drop_hook(Box::new(ProbeHook {
        _probe: Probe {
            path: path.clone(),
            rx: Mutex::new(Some(rx)),
            out: Arc::clone(&out),
        },
    }));
    drop(cell);
    let seen = out.lock().unwrap().expect("the probe ran");
    assert_eq!(
        seen,
        Seen {
            reopenable: false,
            signalled: false
        }
    );
    assert!(Index::open(&path).is_ok(), "reopenable after the drop");
}

/// The stop can reach `close` exactly at (or past) its deadline (`drain_until` answers the
/// deadline itself). An index nobody else holds must still close then: the bound limits a
/// wait, it does not refuse a close that needs none.
#[tokio::test(start_paused = true)]
async fn close_at_a_bound_already_passed_still_closes_an_index_nobody_else_holds() {
    for late in [
        Duration::ZERO,
        Duration::from_millis(1),
        Duration::from_secs(5),
    ] {
        let Fixture {
            _dir: dir,
            index,
            background,
            ..
        } = Fixture::new(spin);
        drop(background);
        let until = tokio::time::Instant::now();
        tokio::time::advance(late).await;
        assert!(close(index, until).await, "{late:?} late: not closed");
        assert!(
            Index::open(&dir.path().join("state/index.db")).is_ok(),
            "{late:?} late: not reopenable"
        );
    }
}

/// Past the bound with a holder: `false` at once, no virtual time spent waiting.
#[tokio::test(start_paused = true)]
async fn close_past_the_bound_with_a_holder_answers_false_without_waiting() {
    let Fixture {
        _dir: dir,
        index,
        background,
        ..
    } = Fixture::new(spin);
    let until = tokio::time::Instant::now();
    tokio::time::advance(Duration::from_millis(10)).await;
    let before = tokio::time::Instant::now();
    assert!(!close(index, until).await);
    assert_eq!(
        tokio::time::Instant::now(),
        before,
        "close waited past its bound"
    );
    drop(background);
    assert!(Index::open(&dir.path().join("state/index.db")).is_ok());
}

/// A holder that outlives a missed `close` (the stop answered `IndexBusyAtShutdown`) still gets
/// answers, not a panic or a hang: the request entries refuse (`Failed`, the semaphores are
/// closed), the background lock still works, and when it goes the file reopens.
#[tokio::test(start_paused = true)]
async fn a_holder_left_after_a_missed_close_is_refused_cleanly_and_the_file_reopens_when_it_goes() {
    let Fixture {
        _dir: dir,
        index,
        background,
        ..
    } = Fixture::new(spin);
    let held = index.clone();
    let until = tokio::time::Instant::now() + Duration::from_millis(50);
    assert!(!close(index, until).await);
    let answered = tokio::time::timeout(Duration::from_secs(10), held.read(|_| ())).await;
    assert!(
        matches!(answered, Ok(Err(RequestError::Failed))),
        "{answered:?}"
    );
    let lookup = held.clone();
    let row = tokio::task::spawn_blocking(move || lookup.get(SegmentId::new(1)))
        .await
        .unwrap();
    assert!(
        matches!(row, Err(wardenlens_storage::LookupError::Failed)),
        "{row:?}"
    );
    // The recorders' path has no permits: still usable (it is joined before `close` anyway).
    drop(background.cell.lock_background());
    drop(held);
    drop(background);
    assert!(Index::open(&dir.path().join("state/index.db")).is_ok());
}
