//! Adversary round 2 (#420): the lock step after the last backoff sleep, the queued blocking
//! permit (dropped on timeout, FIFO), the pre-auth reserve under cancellation, and the busy
//! timeout on the blocking path. Real time is only a hang guard; the lock deadline runs on the
//! fake clock.

use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

use wardenlens_index::BUSY_TIMEOUT;

use super::*;

/// A thread that holds the index lock (background handle) until told to let go; `release` blocks
/// until the guard is really dropped, so the next `try_lock` is free.
struct Holder {
    go: Mutex<Option<mpsc::Sender<()>>>,
    done: Mutex<mpsc::Receiver<()>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Holder {
    fn hold(background: &BackgroundIndex) -> Arc<Self> {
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
        held_rx.recv_timeout(HANG).expect("hang guard: holder");
        Arc::new(Self {
            go: Mutex::new(Some(go_tx)),
            done: Mutex::new(done_rx),
            thread: Mutex::new(Some(thread)),
        })
    }

    fn release(&self) {
        if let Some(tx) = self.go.lock().unwrap().take() {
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
        if let Some(t) = self.thread.lock().unwrap().take() {
            t.join().unwrap();
        }
    }
}

/// Moves the fake clock by what it sleeps, except that the sleep which crosses `threshold` lands
/// at `land` (a `thread::sleep` that overshoots under load), and fires `at_cross` once there.
struct OvershootSleeper {
    clock: Arc<FakeClock>,
    threshold: Duration,
    land: Duration,
    at_cross: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    count: AtomicUsize,
}

impl Sleeper for OvershootSleeper {
    fn sleep(&self, d: Duration) {
        assert!(
            self.count.fetch_add(1, Ordering::SeqCst) < 10_000,
            "the wait does not progress"
        );
        self.clock.advance(d);
        if self.clock.now() >= self.threshold {
            if let Some(f) = self.at_cross.lock().unwrap().take() {
                self.clock.set(self.land);
                f();
            }
        }
    }
}

type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

fn overshoot_fixture(threshold: Duration, land: Duration) -> (Fixture, Hook) {
    let hook: Hook = Arc::new(Mutex::new(None));
    let h = Arc::clone(&hook);
    let fx = Fixture::new(move |clock| {
        Arc::new(HookedSleeper {
            inner: OvershootSleeper {
                clock: Arc::clone(clock),
                threshold,
                land,
                at_cross: Mutex::new(None),
                count: AtomicUsize::new(0),
            },
            hook: h,
        })
    });
    (fx, hook)
}

/// The overshoot sleeper with its crossing action installed after the fixture is built.
struct HookedSleeper {
    inner: OvershootSleeper,
    hook: Hook,
}

impl Sleeper for HookedSleeper {
    fn sleep(&self, d: Duration) {
        if let Some(f) = self.hook.lock().unwrap().take() {
            *self.inner.at_cross.lock().unwrap() = Some(f);
        }
        self.inner.sleep(d);
    }
}

// ---- the lock step after the last backoff sleep (ADR 0009 section 5.2 / section 7 rule 1) ----

/// `wait_until`'s own contract: "a clock exactly at the deadline is a timeout". The read's lock is
/// held; it comes free during the last (cut) sleep, which ends exactly at the 2 s deadline. The
/// try after that sleep runs before the clock is read, so the work runs at `now == deadline`.
#[tokio::test]
async fn r2_a_lock_freed_by_the_last_sleep_is_not_taken_at_the_deadline() {
    let (fx, hook) = overshoot_fixture(Duration::from_secs(2), Duration::from_secs(2));
    let holder = Holder::hold(&fx.background);
    let h = Arc::clone(&holder);
    *hook.lock().unwrap() = Some(Box::new(move || h.release()));
    let ran = Arc::new(AtomicBool::new(false));
    let (index, flag) = (fx.index.clone(), Arc::clone(&ran));
    let r = tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || {
            let deadline = index.cell.read_deadline();
            index
                .cell
                .read_blocking_until(deadline, move |_| flag.store(true, Ordering::SeqCst))
        }),
    )
    .await
    .expect("hang guard")
    .unwrap();
    holder.join();
    assert!(
        !ran.load(Ordering::SeqCst),
        "the work ran with the clock at its deadline (2 s): {r:?}"
    );
    assert_eq!(r.err(), Some(RequestError::Unavailable));
}

/// The r1 major in the lock loop instead of the permit wait: a write's lock deadline is 2 s; its
/// last backoff sleep overshoots (a loaded host) to 2.4 s, and the lock came free meanwhile. The
/// write must not start its statement at 2.4 s (with the 0.5 s busy timeout it ends near 2.9 s,
/// past D = 2.5 s) -- the doc of `write` promises "a statement starts only before start + 2 s".
#[tokio::test]
async fn r2_a_write_whose_last_lock_sleep_overshoots_the_deadline_does_not_run() {
    let (fx, hook) = overshoot_fixture(Duration::from_millis(1990), Duration::from_millis(2400));
    let holder = Holder::hold(&fx.background);
    let h = Arc::clone(&holder);
    *hook.lock().unwrap() = Some(Box::new(move || h.release()));
    let ran = Arc::new(AtomicBool::new(false));
    let (index, flag) = (fx.index.clone(), Arc::clone(&ran));
    let r = tokio::time::timeout(
        HANG,
        index.write(move |_| flag.store(true, Ordering::SeqCst)),
    )
    .await
    .expect("hang guard");
    holder.join();
    assert!(
        !ran.load(Ordering::SeqCst),
        "the write started its statement at 2.4 s, past its 2 s lock deadline: {r:?}"
    );
    assert_eq!(r.err(), Some(RequestError::Unavailable));
}

/// The same for a download's lookup: a lock freed by an overshooting last sleep (2.4 s) is not
/// taken; the lookup answers `Unavailable` (503) at its deadline.
#[tokio::test]
async fn r2_a_lookup_whose_last_lock_sleep_overshoots_the_deadline_is_unavailable() {
    let (fx, hook) = overshoot_fixture(Duration::from_millis(1990), Duration::from_millis(2400));
    let holder = Holder::hold(&fx.background);
    let h = Arc::clone(&holder);
    *hook.lock().unwrap() = Some(Box::new(move || h.release()));
    let index = fx.index.clone();
    let r = tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || {
            wardenlens_storage::SegmentLookup::get(&index, SegmentId::new(1))
        }),
    )
    .await
    .expect("hang guard")
    .unwrap();
    holder.join();
    assert_eq!(r, Err(wardenlens_storage::LookupError::Unavailable));
}

// ---- the queued blocking permit ----

/// A blocking lookup that times out waiting for a permit drops its queued `acquire_owned`; a permit
/// freed during its last sleep (assigned to its queue node) is given back, not leaked.
#[tokio::test]
async fn r2_a_timed_out_blocking_wait_gives_back_a_permit_assigned_at_the_deadline() {
    let held: Arc<Mutex<Vec<tokio::sync::OwnedSemaphorePermit>>> = Arc::default();
    let (fx, hook) = overshoot_fixture(Duration::from_secs(2), Duration::from_secs(2));
    {
        let mut h = held.lock().unwrap();
        for _ in 0..ADR_PERMITS {
            h.push(fx.index.cell.permits().try_acquire_owned().unwrap());
        }
    }
    let rel = Arc::clone(&held);
    *hook.lock().unwrap() = Some(Box::new(move || {
        rel.lock().unwrap().pop();
    }));
    let ran = Arc::new(AtomicBool::new(false));
    let (index, flag) = (fx.index.clone(), Arc::clone(&ran));
    let r = tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || {
            let deadline = index.cell.read_deadline();
            index
                .cell
                .read_blocking_until(deadline, move |_| flag.store(true, Ordering::SeqCst))
        }),
    )
    .await
    .expect("hang guard")
    .unwrap();
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    assert!(!ran.load(Ordering::SeqCst));
    held.lock().unwrap().clear();
    assert_eq!(fx.free_permits(), ADR_PERMITS, "a permit was lost");
    assert_eq!(fx.outstanding(), 0);
}

/// Pure timeout: nothing frees up; afterwards all 16 come back and a fresh read is served.
#[tokio::test]
async fn r2_a_blocking_wait_that_times_out_leaves_no_queued_waiter() {
    let (fx, _hook) = overshoot_fixture(Duration::from_secs(99), Duration::from_secs(99));
    let held: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let index = fx.index.clone();
    let r = tokio::time::timeout(
        HANG,
        tokio::task::spawn_blocking(move || {
            let deadline = index.cell.read_deadline();
            index.cell.read_blocking_until(deadline, |_| ())
        }),
    )
    .await
    .expect("hang guard")
    .unwrap();
    assert_eq!(r.err(), Some(RequestError::Unavailable));
    drop(held);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    let again = tokio::time::timeout(HANG, fx.index.read(|_| 1)).await;
    assert_eq!(again.expect("hang guard"), Ok(1));
}

/// Signals once when the blocking wait first sleeps (its acquire is queued), then spins.
struct SignalSleeper {
    first: Mutex<Option<mpsc::Sender<()>>>,
}

impl Sleeper for SignalSleeper {
    fn sleep(&self, _: Duration) {
        if let Some(tx) = self.first.lock().unwrap().take() {
            let _ = tx.send(());
        }
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// FIFO: a download that queued for a permit before an asynchronous read is served first when one
/// permit frees up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r2_a_blocking_waiter_queued_first_is_served_before_a_later_async_read() {
    let (tx, rx) = mpsc::channel::<()>();
    let fx = Fixture::new(move |_| {
        Arc::new(SignalSleeper {
            first: Mutex::new(Some(tx)),
        })
    });
    let mut held: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let order: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (index, o) = (fx.index.clone(), Arc::clone(&order));
    let download = tokio::task::spawn_blocking(move || {
        let deadline = index.cell.read_deadline();
        index
            .cell
            .read_blocking_until(deadline, move |_| o.lock().unwrap().push("download"))
    });
    tokio::task::spawn_blocking(move || rx.recv_timeout(HANG))
        .await
        .unwrap()
        .expect("hang guard: the download did not queue");
    let (index, o) = (fx.index.clone(), Arc::clone(&order));
    let read =
        tokio::spawn(async move { index.read(move |_| o.lock().unwrap().push("read")).await });
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    drop(held.pop());
    let d = tokio::time::timeout(HANG, download)
        .await
        .expect("hang guard")
        .unwrap();
    assert_eq!(d, Ok(()));
    drop(held);
    let r = tokio::time::timeout(HANG, read)
        .await
        .expect("hang guard")
        .unwrap();
    assert_eq!(r, Ok(()));
    assert_eq!(*order.lock().unwrap(), ["download", "read"]);
}

// ---- the busy timeout on the blocking path ----

/// The download's lookup runs under the 0.5 s scope and restores 5 s, also when the work panics.
#[tokio::test]
async fn r2_a_panicking_blocking_read_restores_the_busy_timeout_and_its_permit() {
    let fx = Fixture::new(spin);
    let index = fx.index.clone();
    let inside = tokio::task::spawn_blocking(move || {
        let deadline = index.cell.read_deadline();
        index
            .cell
            .read_blocking_until(deadline, |i| i.busy_timeout().unwrap())
    })
    .await
    .unwrap();
    assert_eq!(inside, Ok(Duration::from_millis(500)));
    let index = fx.index.clone();
    let panicked = tokio::task::spawn_blocking(move || {
        let deadline = index.cell.read_deadline();
        let _ = index
            .cell
            .read_blocking_until(deadline, |_| -> () { panic!("on purpose") });
    })
    .await;
    assert!(panicked.is_err());
    assert_eq!(
        fx.background.lock_background().busy_timeout().unwrap(),
        BUSY_TIMEOUT
    );
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    assert_eq!(fx.outstanding(), 0);
    let index = fx.index.clone();
    let after = tokio::task::spawn_blocking(move || {
        wardenlens_storage::SegmentLookup::get(&index, SegmentId::new(1))
    })
    .await
    .unwrap();
    assert_eq!(after, Ok(None));
}

// ---- the pre-auth reserve ----

/// Unauthenticated lookups that hold one of the 12 and wait for one of the 16 are cancelled: the
/// 12 come back, and a later unauthenticated lookup is served.
#[tokio::test]
async fn r2_cancelled_preauth_waiters_return_their_reserve_permits() {
    let fx = Fixture::new(spin);
    let held: Vec<_> = (0..ADR_PERMITS)
        .map(|_| fx.index.cell.permits().try_acquire_owned().unwrap())
        .collect();
    let mut waiters = Vec::new();
    for _ in 0..40 {
        let index = fx.index.clone();
        waiters.push(tokio::spawn(
            async move { index.read_preauth(|_| ()).await },
        ));
    }
    let pre = fx.index.cell.preauth_permits();
    until("the 12 are taken", || pre.available_permits() == 0).await;
    for w in &waiters {
        w.abort();
    }
    for w in waiters {
        let _ = w.await;
    }
    assert_eq!(pre.available_permits(), ADR_PREAUTH_PERMITS);
    drop(held);
    assert_eq!(fx.free_permits(), ADR_PERMITS);
    let r = tokio::time::timeout(HANG, fx.index.read_preauth(|_| 2)).await;
    assert_eq!(r.expect("hang guard"), Ok(2));
}

/// A pre-auth flood wedged on the lock holds 12 closures; a download's blocking lookup (an
/// authenticated caller) still gets one of the reserved 4 at once.
#[tokio::test]
async fn r2_a_preauth_flood_does_not_starve_a_download_lookup() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let mut flood = Vec::new();
    for _ in 0..200 {
        let index = fx.index.clone();
        flood.push(tokio::spawn(
            async move { index.read_preauth(|_| ()).await },
        ));
    }
    until("12 pre-auth closures", || {
        fx.outstanding() == ADR_PREAUTH_PERMITS
    })
    .await;
    assert_eq!(fx.free_permits(), ADR_AUTH_RESERVE);
    // The download thread queues and gets a permit (outstanding 13) while the lock is held.
    let index = fx.index.clone();
    let lookup = tokio::task::spawn_blocking(move || {
        wardenlens_storage::SegmentLookup::get(&index, SegmentId::new(1))
    });
    until("the download's closure", || {
        fx.outstanding() == ADR_PREAUTH_PERMITS + 1
    })
    .await;
    drop(held);
    let r = tokio::time::timeout(HANG, lookup)
        .await
        .expect("hang guard")
        .unwrap();
    assert_eq!(r, Ok(None));
    for f in flood {
        f.abort();
        let _ = f.await;
    }
}
