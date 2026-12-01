//! Adversary round 3 (#420): every path that could start work at or after its deadline -- the
//! blocking read with a passed deadline, a pre-auth or write permit that comes after the fake
//! clock passed the lock deadline, and a write whose lock frees on the cut sleep that lands
//! exactly on its deadline. Real time is only a hang guard; deadlines run on the fake clock.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use super::*;

/// Holds the index lock on a thread of its own; `release` returns once the guard is dropped.
struct Held {
    go: Mutex<Option<mpsc::Sender<()>>>,
    done: Mutex<mpsc::Receiver<()>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Held {
    fn on(background: &BackgroundIndex) -> Arc<Self> {
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let (held_tx, held_rx) = mpsc::channel::<()>();
        let bg = background.clone();
        let thread = std::thread::spawn(move || {
            let g = bg.lock_background();
            held_tx.send(()).unwrap();
            let _ = go_rx.recv_timeout(HANG);
            drop(g);
            let _ = done_tx.send(());
        });
        held_rx.recv_timeout(HANG).expect("hang guard: held");
        Arc::new(Self {
            go: Mutex::new(Some(go_tx)),
            done: Mutex::new(done_rx),
            thread: Mutex::new(Some(thread)),
        })
    }

    fn release(&self) {
        let tx = self.go.lock().unwrap().take();
        if let Some(tx) = tx {
            tx.send(()).unwrap();
            self.done
                .lock()
                .unwrap()
                .recv_timeout(HANG)
                .expect("hang guard: release");
        }
    }

    fn join(&self) {
        self.release();
        let t = self.thread.lock().unwrap().take();
        if let Some(t) = t {
            t.join().unwrap();
        }
    }
}

const TWO_S: Duration = Duration::from_secs(2);

/// `read_blocking_until` with a deadline already reached, a free permit and a free lock: the
/// first permit poll succeeds at once, so only the check in `locked` stands between it and the
/// work. It must not run, and every permit comes back.
#[tokio::test]
async fn r3_a_blocking_read_whose_deadline_has_passed_does_not_run_even_when_all_is_free() {
    let fx = Fixture::new(spin);
    for late in [Duration::ZERO, Duration::from_nanos(1), TWO_S] {
        let deadline = fx.index.cell.read_deadline();
        fx.clock.set(deadline.saturating_add(late));
        let ran = Arc::new(AtomicBool::new(false));
        let (index, flag) = (fx.index.clone(), Arc::clone(&ran));
        let r = tokio::time::timeout(
            HANG,
            tokio::task::spawn_blocking(move || {
                index
                    .cell
                    .read_blocking_until(deadline, move |_| flag.store(true, Ordering::SeqCst))
            }),
        )
        .await
        .expect("hang guard")
        .unwrap();
        assert!(
            !ran.load(Ordering::SeqCst),
            "ran {late:?} past its deadline"
        );
        assert_eq!(r.err(), Some(RequestError::Unavailable));
        assert_eq!(fx.free_permits(), ADR_PERMITS);
        assert_eq!(fx.outstanding(), 0);
    }
}

/// Takes every main permit, starts `start`, waits until it is queued (its pre-auth permit, if
/// any, is held), moves the fake clock to `at`, then frees the permits well inside the tokio
/// permit wait. The closure gets its permit after its lock deadline on the injected clock.
async fn permit_after_the_fake_deadline<T: Send + 'static>(
    fx: &Fixture,
    at: Duration,
    queued: impl Fn(&Fixture) -> bool,
    start: impl FnOnce(SharedIndex, Arc<AtomicBool>) -> JoinHandle<Result<T, RequestError>>,
) -> (bool, Result<T, RequestError>) {
    let main = fx
        .index
        .cell
        .permits()
        .try_acquire_many_owned(u32::try_from(ADR_PERMITS).unwrap())
        .unwrap();
    let ran = Arc::new(AtomicBool::new(false));
    let task = start(fx.index.clone(), Arc::clone(&ran));
    until("queued", || queued(fx)).await;
    // Let the waiter reach its semaphore queue before the permits come back.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    fx.clock.set(at);
    drop(main);
    let r = tokio::time::timeout(HANG, task)
        .await
        .expect("hang guard")
        .unwrap();
    (ran.load(Ordering::SeqCst), r)
}

/// A pre-auth lookup whose main permit comes when the fake clock already reads its deadline: no
/// closure work, `Unavailable`, and both of its permits (the pre-auth one and the main one) back.
#[tokio::test]
async fn r3_a_preauth_read_whose_permit_comes_at_its_deadline_does_not_run() {
    let fx = Fixture::new(spin);
    let (ran, r) = permit_after_the_fake_deadline(
        &fx,
        TWO_S,
        |fx| fx.index.cell.preauth_permits().available_permits() == ADR_PREAUTH_PERMITS - 1,
        |index, flag| {
            tokio::spawn(async move {
                index
                    .cell
                    .read(Caller::PreAuth, move |_| flag.store(true, Ordering::SeqCst))
                    .await
            })
        },
    )
    .await;
    assert!(!ran, "the pre-auth work ran at its deadline");
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    assert_eq!(
        fx.index.cell.preauth_permits().available_permits(),
        ADR_PREAUTH_PERMITS
    );
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

/// The same for a write: its permit comes when the fake clock reads 2 s (its lock deadline,
/// D - 0.5 s). It must not start its statement.
#[tokio::test]
async fn r3_a_write_whose_permit_comes_at_its_lock_deadline_does_not_run() {
    let fx = Fixture::new(spin);
    let waiting = Arc::new(AtomicBool::new(false));
    let w = Arc::clone(&waiting);
    let (ran, r) = permit_after_the_fake_deadline(
        &fx,
        TWO_S,
        move |_| w.load(Ordering::SeqCst),
        |index, flag| {
            let task = tokio::spawn(async move {
                index
                    .cell
                    .write(move |_| flag.store(true, Ordering::SeqCst))
                    .await
            });
            waiting.store(true, Ordering::SeqCst);
            task
        },
    )
    .await;
    assert!(!ran, "the write ran at its lock deadline");
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

/// A write behind a held lock: the lock frees during the cut last sleep, which lands exactly on
/// the 2 s lock deadline. `now == deadline` is a timeout (`wait_until`'s contract), so the write
/// must not run; the busy timeout is the default afterwards.
#[tokio::test]
async fn r3_a_write_whose_lock_frees_on_the_sleep_that_lands_on_the_deadline_does_not_run() {
    type Slot = Arc<Mutex<Option<Arc<Held>>>>;
    let slot: Slot = Arc::new(Mutex::new(None));
    let s = Arc::clone(&slot);
    let fx = Fixture::new(move |clock| {
        Arc::new(StepSleeper::with(clock, move |now| {
            if now >= TWO_S {
                let held = s.lock().unwrap().take();
                if let Some(h) = held {
                    h.release();
                }
            }
        }))
    });
    let held = Held::on(&fx.background);
    *slot.lock().unwrap() = Some(Arc::clone(&held));
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    let r = tokio::time::timeout(
        HANG,
        fx.index
            .cell
            .write(move |_| flag.store(true, Ordering::SeqCst)),
    )
    .await
    .expect("hang guard");
    held.join();
    assert_eq!(fx.clock.now(), TWO_S, "the wait ended at its deadline");
    assert!(!ran.load(Ordering::SeqCst), "the write ran at its deadline");
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    assert_eq!(fx.free_permits(), ADR_PERMITS);
}

// ---- the `Storage::open` / `StorageFiles` text scan (r3 claim: the name ban closes the alias) ----

/// Whether the scan of `wiring/mod.rs` (where the service builds its storage) refuses `src`.
fn refused(src: &str) -> bool {
    let code = code_only(src);
    std::panic::catch_unwind(|| {
        check_other_source("crates/wardenlens-cli/src/wiring/mod.rs", &code);
    })
    .is_err()
}

/// The control: the plain call is refused.
#[test]
fn r3_the_scan_refuses_the_plain_storage_open_call() {
    assert!(refused(
        "fn f() { let (l, files) = wardenlens_storage::Storage::open(cfg, index, usage).unwrap(); }"
    ));
}

/// `Storage::open` builds a `StorageFiles` that reads rows through the bare lock. The r3 fix bans
/// the `StorageFiles` name on the ground that "an alias of `Storage` would hide that call, not
/// this name"; but the tuple's type is inferred, so neither text appears. Each of these builds a
/// request-path `StorageFiles` and hands it on without naming it.
#[test]
fn r3_the_scan_refuses_storage_open_through_an_alias_or_a_turbofish() {
    let evasions = [
        // An alias: the r2 security minor, which the name ban was meant to close.
        "use wardenlens_storage::Storage as S;
         fn f() { let (l, files) = S::open(cfg, index, usage).unwrap(); serve(files); }",
        // A turbofish: no alias at all.
        "fn f() { let (l, files) = wardenlens_storage::Storage::open::<BackgroundIndex, U>(cfg, index, usage).unwrap(); serve(files); }",
        // `open_with` with a turbofish.
        "fn f() { let (l, files) = wardenlens_storage::Storage::open_with::<BackgroundIndex, U, F>(cfg, index, usage, |fs| fs).unwrap(); serve(files); }",
        // `Self`-free path through a type alias.
        "type Opener = wardenlens_storage::Storage;
         fn f() { let (l, files) = Opener::open(cfg, index, usage).unwrap(); serve(files); }",
    ];
    let passed: Vec<&str> = evasions.iter().copied().filter(|s| !refused(s)).collect();
    assert!(
        passed.is_empty(),
        "the wiring scan accepts a request-path `StorageFiles` built by:\n{}",
        passed.join("\n---\n")
    );
}
