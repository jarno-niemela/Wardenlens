//! #601 round 1 adversary: `close` answers `true` on `strong_count() == 0`, but an `Arc`'s strong
//! count reaches zero **before** its value is dropped (`Arc::drop` decrements, then `drop_slow`
//! runs `drop_in_place`). The cell's `Index` closes its connection (a WAL checkpoint) and only
//! then removes the registry entry, so a holder dropping on another thread can still be inside
//! that drop when `close` answers: the file is not reopenable yet (`AlreadyOpenInProcess`).
//!
//! The timing-based test of the carried file (`close_true_means_the_file_is_reopenable_even_when_
//! the_last_holder_is_another_thread`: 40 rounds on disk, ~180 s) is deleted on the controller's
//! instruction; the deterministic test below, and `ticket_601`'s drop-hook test, replace it.

use std::sync::Mutex;
use std::sync::mpsc;

use super::*;

/// A sleeper whose drop (the cell's own drop, it is the cell's last field but one, and the closed signal after it) says it has
/// begun and then waits for the test: the cell is then provably "being dropped".
struct DropGate {
    entered: Mutex<Option<mpsc::Sender<()>>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Sleeper for DropGate {
    fn sleep(&self, _: Duration) {
        std::thread::sleep(Duration::from_micros(100));
    }
}

impl Drop for DropGate {
    fn drop(&mut self) {
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        let _ = self.release.lock().unwrap().recv();
    }
}

/// Deterministic form of the race: the last handle is dropped on another thread and the cell's
/// drop is held mid-way. `close` must not answer `true` (its doc: "the cell, and so the `Index`
/// and its descriptors, has been dropped") while that drop has not finished. It does: it reads
/// `strong_count() == 0`, which `Arc::drop` makes true before `drop_in_place` runs. Paused
/// tokio time: the 10 s wait is virtual and moves by itself (the holder is a plain thread).
#[tokio::test(start_paused = true)]
async fn close_does_not_answer_true_while_the_last_holder_is_still_dropping_the_cell() {
    let dir = tempfile::tempdir().unwrap();
    let (entered_tx, entered) = mpsc::channel::<()>();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let gate: Arc<dyn Sleeper> = Arc::new(DropGate {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
    });
    let clock: Arc<dyn MonotonicClock> = Arc::new(FakeClock::default());
    let (index, background) = with_timing(open_index(dir.path()), clock, gate);
    let weak = Arc::downgrade(&background.cell);
    let (go, wait) = mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        wait.recv().unwrap();
        drop(background);
    });
    let mut closing = tokio::spawn(close(index, tokio::time::Instant::now() + HANG));
    // `close` has dropped its own handle: the holder's is the last.
    until("close dropped its handle", || weak.strong_count() == 1).await;
    go.send(()).unwrap();
    // The holder is inside the cell's drop now (its strong count is already zero).
    entered.recv().unwrap();
    let answered = tokio::time::timeout(Duration::from_secs(10), &mut closing).await;
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    assert!(
        !matches!(answered, Ok(Ok(true))),
        "close answered true while the last holder was still dropping the cell"
    );
    closing.abort();
}
