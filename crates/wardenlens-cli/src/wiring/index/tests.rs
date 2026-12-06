//! Tests of the request-path index closures (#410): the timed lock, the 16 lookup permits, the
//! `503` at the deadline, and a grep for a bare lock outside the two sanctioned places.
//!
//! Time is injected: the lock's clock is a fake one the test moves, and a closure that waits for
//! the lock spins on tiny real sleeps that do not move it (so how long a test takes never decides
//! an assertion). Real time appears only as hang guards.

#![expect(
    clippy::arithmetic_side_effects,
    reason = "tests: small bounded synthetic values"
)]
#![expect(
    clippy::await_holding_lock,
    reason = "the tests hold the index lock across awaits on purpose, on a current-thread runtime, to wedge it"
)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use wardenlens_api::token::Token;
use wardenlens_core::storage::{OpenedSegment, SegmentFiles, SegmentId, SegmentOpenError};
use wardenlens_core::time::UnixMs;
use wardenlens_core::token_store::{NewToken, TokenId, TokenName, TokenRecord};
use wardenlens_ingest::CancelToken;

use super::*;
use crate::wiring::status::{Directory, Links};
use crate::wiring::{ConnectionStats, HttpLimits};

/// A hang guard: no test waits on a condition for longer than this in real time.
const HANG: Duration = Duration::from_secs(30);
/// ADR 0007 section 9: written out, so changing the production constant fails the tests.
const ADR_PERMITS: usize = 16;
/// #420: permits reserved for authenticated reads, and so what an unauthenticated flood can hold.
const ADR_AUTH_RESERVE: usize = 4;
const ADR_PREAUTH_PERMITS: usize = ADR_PERMITS - ADR_AUTH_RESERVE;

/// Closures started and not yet returned, and the most there have been at once (ADR 0007 W1).
#[derive(Debug, Default)]
pub(super) struct Gauge {
    current: AtomicUsize,
    peak: AtomicUsize,
    /// Closures ever started.
    total: AtomicUsize,
}

pub(super) struct Entered(Arc<Gauge>);

impl Gauge {
    pub(super) fn enter(self: &Arc<Self>) -> Entered {
        let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        self.total.fetch_add(1, Ordering::SeqCst);
        Entered(Arc::clone(self))
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        self.0.current.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A clock the test moves.
#[derive(Debug, Default)]
struct FakeClock(AtomicU64);

impl FakeClock {
    fn advance(&self, d: Duration) {
        self.0
            .fetch_add(u64::try_from(d.as_nanos()).unwrap(), Ordering::SeqCst);
    }

    fn set(&self, d: Duration) {
        self.0
            .store(u64::try_from(d.as_nanos()).unwrap(), Ordering::SeqCst);
    }
}

impl MonotonicClock for FakeClock {
    fn now(&self) -> Duration {
        Duration::from_nanos(self.0.load(Ordering::SeqCst))
    }
}

/// Sleeping moves the fake clock by exactly the requested time and is recorded.
struct StepSleeper {
    clock: Arc<FakeClock>,
    log: Mutex<Vec<Duration>>,
    /// Called with the clock after each step (to release a lock at a given fake time).
    after: Box<dyn Fn(Duration) + Send + Sync>,
}

impl StepSleeper {
    fn new(clock: &Arc<FakeClock>) -> Self {
        Self::with(clock, |_| {})
    }

    fn with(clock: &Arc<FakeClock>, after: impl Fn(Duration) + Send + Sync + 'static) -> Self {
        Self {
            clock: Arc::clone(clock),
            log: Mutex::new(Vec::new()),
            after: Box::new(after),
        }
    }

    fn steps(&self) -> Vec<Duration> {
        self.log.lock().unwrap().clone()
    }
}

impl Sleeper for StepSleeper {
    fn sleep(&self, d: Duration) {
        let mut log = self.log.lock().unwrap();
        // A loop that makes no progress (a zero sleep, or no end) fails instead of hanging.
        assert!(
            !d.is_zero() && log.len() < 10_000,
            "the wait does not progress"
        );
        log.push(d);
        drop(log);
        self.clock.advance(d);
        (self.after)(self.clock.now());
    }
}

/// A closure waiting for the lock yields the thread for a moment and does not move the clock.
struct SpinSleeper;

impl Sleeper for SpinSleeper {
    fn sleep(&self, _: Duration) {
        std::thread::sleep(Duration::from_micros(100));
    }
}

/// Test-only delegate, so the tests can wedge the index; the mutex itself stays private to `cell`.
impl SharedIndex {
    fn lock_background(&self) -> std::sync::MutexGuard<'_, Index> {
        self.cell.lock_background()
    }
}

/// The same for a test that holds the lock through the background handle.
impl BackgroundIndex {
    pub(in crate::wiring) fn lock_background(&self) -> std::sync::MutexGuard<'_, Index> {
        self.cell.lock_background()
    }
}

const MS: Duration = Duration::from_millis(1);

// ---- the timed lock (ADR 0009 section 5.2; e) ----

#[test]
fn a_free_lock_is_taken_without_sleeping() {
    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    let m = Mutex::new(7);
    // Even past the deadline: the deadline bounds the wait, not the take.
    clock.set(Duration::from_secs(9));
    let g = lock_until(&m, Duration::from_secs(2), clock.as_ref(), &sleeper).unwrap();
    assert_eq!(*g, 7);
    assert_eq!(sleeper.steps(), []);
}

#[test]
fn a_held_lock_times_out_after_the_exact_sleep_sequence() {
    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    let m = Mutex::new(0);
    let _held = m.lock().unwrap();
    let deadline = Duration::from_secs(2);
    let r = lock_until(&m, deadline, clock.as_ref(), &sleeper);
    assert!(r.is_err());
    let steps = sleeper.steps();
    let head: Vec<_> = steps.iter().take(6).copied().collect();
    assert_eq!(head, [MS, 2 * MS, 4 * MS, 8 * MS, 10 * MS, 10 * MS]);
    assert!(steps[5..].iter().rev().skip(1).all(|s| *s == 10 * MS));
    // The sleeps sum to the deadline exactly: the last one is cut to the time left.
    assert_eq!(steps.iter().sum::<Duration>(), deadline);
    assert!(*steps.last().unwrap() <= 10 * MS);
    assert_eq!(clock.now(), deadline);
}

#[test]
fn the_last_sleep_is_cut_to_the_time_left() {
    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    let m = Mutex::new(0);
    let _held = m.lock().unwrap();
    // 1 + 2 + 4 = 7 ms, then 3 ms left of the 8 ms step.
    let r = lock_until(&m, 10 * MS, clock.as_ref(), &sleeper);
    assert!(r.is_err());
    assert_eq!(sleeper.steps(), [MS, 2 * MS, 4 * MS, 3 * MS]);
}

#[test]
fn a_clock_exactly_at_the_deadline_is_a_timeout_and_one_tick_before_is_another_try() {
    let m = Mutex::new(0);
    let _held = m.lock().unwrap();
    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    clock.set(Duration::from_secs(2));
    let r = lock_until(&m, Duration::from_secs(2), clock.as_ref(), &sleeper);
    assert_eq!(r.err(), Some(LockTimeout));
    assert_eq!(sleeper.steps(), [], "no sleep at the deadline");

    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    clock.set(Duration::from_secs(2) - Duration::from_nanos(1));
    let r = lock_until(&m, Duration::from_secs(2), clock.as_ref(), &sleeper);
    assert_eq!(r.err(), Some(LockTimeout));
    assert_eq!(
        sleeper.steps(),
        [Duration::from_nanos(1)],
        "one more try after a sleep cut to one nanosecond"
    );
}

#[test]
fn a_lock_released_at_1_9_s_of_fake_time_is_taken() {
    let clock = Arc::new(FakeClock::default());
    let m = Arc::new(Mutex::new(5));
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
    let holder = {
        let m = Arc::clone(&m);
        std::thread::spawn(move || {
            let g = m.lock().unwrap();
            held_tx.send(()).unwrap();
            rx.recv().unwrap();
            drop(g);
        })
    };
    held_rx.recv().unwrap();
    let released = Arc::new(Mutex::new(false));
    let sleeper = {
        let tx = tx.clone();
        let m2 = Arc::clone(&m);
        let released = Arc::clone(&released);
        StepSleeper::with(&clock, move |now| {
            let mut done = released.lock().unwrap();
            if !*done && now >= Duration::from_millis(1900) {
                *done = true;
                tx.send(()).unwrap();
                // Wait until the holder has really let go, so the next try is free.
                while m2.try_lock().is_err() {
                    std::thread::sleep(Duration::from_micros(50));
                }
            }
        })
    };
    let g = lock_until(&m, Duration::from_secs(2), clock.as_ref(), &sleeper).unwrap();
    assert_eq!(*g, 5);
    drop(g);
    holder.join().unwrap();
}

#[test]
fn a_poisoned_lock_is_recovered_and_the_step_proceeds() {
    let m = Arc::new(Mutex::new(3));
    let m2 = Arc::clone(&m);
    let _ = std::thread::spawn(move || {
        let _g = m2.lock().unwrap();
        panic!("poison the lock on purpose");
    })
    .join();
    assert!(m.is_poisoned());
    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    let g = lock_until(&m, Duration::from_secs(2), clock.as_ref(), &sleeper).unwrap();
    assert_eq!(*g, 3);
}

#[test]
fn the_deadline_is_not_extended_by_retries() {
    // A deadline already behind a late-starting closure leaves it no budget (#418).
    let clock = Arc::new(FakeClock::default());
    let sleeper = StepSleeper::new(&clock);
    let m = Mutex::new(0);
    let _held = m.lock().unwrap();
    clock.set(Duration::from_secs(5));
    let r = lock_until(&m, Duration::from_secs(2), clock.as_ref(), &sleeper);
    assert_eq!(r.err(), Some(LockTimeout));
    assert_eq!(sleeper.steps(), []);
}

// ---- the request-path helper ----

fn open_index(dir: &Path) -> Index {
    let state = dir.join("state");
    fs::create_dir_all(&state).unwrap();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    Index::open(&state.join("index.db")).unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    clock: Arc<FakeClock>,
    index: SharedIndex,
    background: BackgroundIndex,
    token: Token,
}

impl Fixture {
    fn new(sleeper: impl FnOnce(&Arc<FakeClock>) -> Arc<dyn Sleeper>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut raw = open_index(dir.path());
        let token = Token::generate().unwrap();
        raw.insert_token(&NewToken {
            id: *token.id(),
            digest: token.secret().digest(),
            name: TokenName::new("test").unwrap(),
            created_at: UnixMs::new(1_700_000_000_000).unwrap(),
            role: wardenlens_core::user::Role::Viewer,
        })
        .unwrap();
        let clock = Arc::new(FakeClock::default());
        let sleeper = sleeper(&clock);
        let own = Arc::clone(&clock);
        let shared_clock: Arc<dyn MonotonicClock> = own;
        let (index, background) = with_timing(raw, shared_clock, sleeper);
        Self {
            _dir: dir,
            clock,
            index,
            background,
            token,
        }
    }

    fn outstanding(&self) -> usize {
        self.index.cell.outstanding().current.load(Ordering::SeqCst)
    }

    fn peak(&self) -> usize {
        self.index.cell.outstanding().peak.load(Ordering::SeqCst)
    }

    fn free_permits(&self) -> usize {
        self.index.cell.permits().available_permits()
    }
}

fn spin(_: &Arc<FakeClock>) -> Arc<dyn Sleeper> {
    Arc::new(SpinSleeper)
}

async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    tokio::time::timeout(HANG, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("hang guard: {what}"));
}

fn camera() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

async fn list_once(index: &SharedIndex) -> Result<SegmentPage, SegmentListError> {
    SegmentLister::list(
        index,
        &camera(),
        Timestamp::from_unix_millis(i64::MIN),
        Timestamp::from_unix_millis(i64::MAX),
        10,
        None,
    )
    .await
}

/// (a) The lock is held; 300 requests each close at once: at most 16 closures, 0 after release.
#[tokio::test]
async fn a_held_lock_and_300_closed_requests_leave_at_most_16_closures() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let mut requests: Vec<JoinHandle<_>> = Vec::new();
    for i in 0..300 {
        let index = fx.index.clone();
        // Half the traffic is the recordings listing, half the token lookup.
        let id = *fx.token.id();
        requests.push(tokio::spawn(async move {
            if i % 2 == 0 {
                drop(list_once(&index).await);
            } else {
                drop(TokenStore::find(&index, &id).await);
            }
        }));
    }
    until("16 closures wait for the lock", || {
        fx.outstanding() == ADR_PERMITS
    })
    .await;
    // Close every request at once: the futures are dropped, the closures are not.
    for r in &requests {
        r.abort();
    }
    for r in requests {
        let _ = r.await;
    }
    assert_eq!(
        fx.outstanding(),
        ADR_PERMITS,
        "closures outlive their requests"
    );
    assert_eq!(
        fx.free_permits(),
        0,
        "permits are released in the closure, not on drop"
    );
    assert_eq!(fx.peak(), ADR_PERMITS, "never more than the 16 permits");
    // The deadline passes (the fake clock moves); the closures give up and the count falls to 0.
    fx.clock.advance(Duration::from_secs(3));
    until("the closures end", || fx.outstanding() == 0).await;
    until("the permits return", || fx.free_permits() == ADR_PERMITS).await;
    drop(held);
    assert!(
        list_once(&fx.index).await.is_ok(),
        "the index serves again after the wedge"
    );
    assert_eq!(fx.peak(), ADR_PERMITS);
}

/// (b) No lock is held from outside, but each closure holds it longer than the arrivals are
/// apart: requests arrive five times as fast as the lock is served, and the count stays <= 16.
#[tokio::test]
async fn arrivals_faster_than_the_lock_hold_leave_at_most_16_closures() {
    let fx = Fixture::new(spin);
    // The work of each closure holds the lock until the test lets one hold end.
    let ends = Arc::new((Mutex::new(0_usize), std::sync::Condvar::new()));
    for i in 0..300_usize {
        let index = fx.index.clone();
        let task_ends = Arc::clone(&ends);
        let request = tokio::spawn(async move {
            let _ = index
                .read(move |_| {
                    let (m, cv) = &*task_ends;
                    let mut n = m.lock().unwrap();
                    while *n == 0 {
                        let (g, t) = cv.wait_timeout(n, HANG).unwrap();
                        assert!(!t.timed_out(), "hang guard");
                        n = g;
                    }
                    *n -= 1;
                })
                .await;
        });
        // The request arrives: its closure starts, or all 16 permits are taken and it waits.
        let before = fx.index.cell.outstanding().total.load(Ordering::SeqCst);
        until("the request reaches its closure or the permit wait", || {
            fx.index.cell.outstanding().total.load(Ordering::SeqCst) > before
                || fx.free_permits() == 0
        })
        .await;
        // Then it closes at once.
        request.abort();
        // One hold ends for every fifth arrival: arrivals outrun the service five to one.
        if i % 5 == 0 {
            let (m, cv) = &*ends;
            *m.lock().unwrap() += 1;
            cv.notify_all();
        }
        assert!(
            fx.outstanding() <= ADR_PERMITS,
            "arrival {i}: {}",
            fx.outstanding()
        );
    }
    assert!(fx.peak() <= ADR_PERMITS);
    assert!(
        fx.peak() > 1,
        "the closures did pile up behind the lock (peak {})",
        fx.peak()
    );
    // Let everything finish: every remaining hold ends.
    {
        let (m, cv) = &*ends;
        *m.lock().unwrap() += 1000;
        cv.notify_all();
    }
    until("the closures end", || fx.outstanding() == 0).await;
    until("the permits return", || fx.free_permits() == ADR_PERMITS).await;
}

/// (c) A healthy request that waits briefly behind a held lock still succeeds.
#[tokio::test]
async fn a_request_that_waits_briefly_behind_a_held_lock_succeeds() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let index = fx.index.clone();
    let request = tokio::spawn(async move { list_once(&index).await });
    until("the closure waits for the lock", || fx.outstanding() == 1).await;
    // 126 ms of fake time (the longest normal lock hold of ADR 0007 M5), then the lock is free.
    fx.clock.advance(Duration::from_millis(126));
    assert_eq!(fx.outstanding(), 1, "no early 503 while the lock is held");
    drop(held);
    let page = tokio::time::timeout(HANG, request).await.unwrap().unwrap();
    assert!(page.is_ok(), "{page:?}");
}

/// A request whose lock stays held answers `Unavailable` once the clock reaches the deadline.
#[tokio::test]
async fn the_helper_answers_unavailable_at_the_deadline_and_not_before() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let index = fx.index.clone();
    let request = tokio::spawn(async move { list_once(&index).await });
    until("the closure waits", || fx.outstanding() == 1).await;
    fx.clock.advance(Duration::from_millis(1999));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        fx.outstanding(),
        1,
        "one millisecond before the deadline it still waits"
    );
    fx.clock.advance(MS);
    let r = tokio::time::timeout(HANG, request).await.unwrap().unwrap();
    assert_eq!(r.err(), Some(SegmentListError::Unavailable));
    drop(held);
}

/// A permit wait that uses the whole deadline answers `Unavailable` (paused tokio time).
#[tokio::test(start_paused = true)]
async fn no_permit_within_the_deadline_is_unavailable() {
    let fx = Fixture::new(spin);
    let permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| {
            Arc::clone(&fx.index.cell.permits())
                .try_acquire_owned()
                .unwrap()
        })
        .collect();
    let r = list_once(&fx.index).await;
    assert_eq!(r.err(), Some(SegmentListError::Unavailable));
    assert_eq!(fx.peak(), 0, "no closure was started without a permit");
    drop(permits);
    // The deadline is not consumed by an earlier wait: a free permit serves at once.
    assert!(list_once(&fx.index).await.is_ok());
}

/// A request that waits for a permit and gets one late has no fresh lock budget (#418).
#[tokio::test]
async fn a_late_closure_gets_no_fresh_lock_budget() {
    let fx = Fixture::new(spin);
    let held = fx.index.lock_background();
    let mut permits: Vec<_> = (0..ADR_PERMITS)
        .map(|_| {
            Arc::clone(&fx.index.cell.permits())
                .try_acquire_owned()
                .unwrap()
        })
        .collect();
    let index = fx.index.clone();
    let request = tokio::spawn(async move { list_once(&index).await });
    // The request starts (its deadline is taken) and waits for a permit.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fx.outstanding(), 0, "no permit, no closure");
    // The lock clock has meanwhile moved past the request's deadline; a permit frees up.
    fx.clock.advance(Duration::from_secs(3));
    drop(permits.pop());
    let r = tokio::time::timeout(HANG, request)
        .await
        .expect("hang guard: the late closure waited for the lock")
        .unwrap();
    assert_eq!(r.err(), Some(SegmentListError::Unavailable));
    drop(held);
}

// ---- (d) the routes answer 503 at the deadline ----

struct NoFiles;

impl SegmentFiles for NoFiles {
    type Handle = std::io::Cursor<Vec<u8>>;

    fn open_segment(&self, _: SegmentId) -> Result<OpenedSegment<Self::Handle>, SegmentOpenError> {
        Err(SegmentOpenError::NotFound)
    }
}

/// A token store that never touches the index, so a route's own index closure is what is tested.
struct FixedStore(TokenId, TokenRecord);

impl TokenStore for FixedStore {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        std::future::ready(Ok((*id == self.0).then(|| self.1.clone())))
    }
}

struct Served {
    addr: std::net::SocketAddr,
    stop: CancelToken,
    task: JoinHandle<()>,
}

async fn serve(router: axum::Router) -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = CancelToken::new();
    let task = tokio::spawn(crate::wiring::http::serve(
        listener,
        router,
        HttpLimits::default(),
        ConnectionStats::default(),
        stop.clone(),
    ));
    Served { addr, stop, task }
}

impl Served {
    /// `GET path` with the bearer token: the status line's code and the lower-cased head. The
    /// request runs on a plain thread with kernel socket timeouts, so a regression that blocks
    /// the runtime's workers still fails after `HANG` of real time instead of hanging the gate.
    async fn get(&self, path: &str, token: &str) -> (u16, String) {
        use std::io::{Read, Write};
        let addr = self.addr;
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let run = || -> std::io::Result<Vec<u8>> {
                let mut s = std::net::TcpStream::connect_timeout(&addr, HANG)?;
                s.set_read_timeout(Some(HANG))?;
                s.set_write_timeout(Some(HANG))?;
                s.write_all(req.as_bytes())?;
                let mut buf = Vec::new();
                s.read_to_end(&mut buf)?;
                Ok(buf)
            };
            let _ = tx.send(run());
        });
        let buf = rx
            .await
            .expect("the watchdog thread ended")
            .expect("hang guard: the route did not answer");
        let text = String::from_utf8_lossy(&buf).to_lowercase();
        let status = text.split(' ').nth(1).unwrap().parse().unwrap();
        (status, text)
    }

    async fn stop(self) {
        self.stop.cancel();
        let _ = tokio::time::timeout(HANG, self.task).await;
    }
}

struct NoStorage;

impl wardenlens_core::storage::StorageStatus for NoStorage {
    fn snapshot(
        &self,
    ) -> impl Future<
        Output = Result<
            wardenlens_core::storage::StorageSnapshot,
            wardenlens_core::storage::StorageStatusError,
        >,
    > + Send {
        std::future::ready(Err(wardenlens_core::storage::StorageStatusError))
    }
}

#[tokio::test]
async fn the_recordings_route_answers_503_at_the_deadline_with_retry_after() {
    let step = |c: &Arc<FakeClock>| -> Arc<dyn Sleeper> { Arc::new(StepSleeper::new(c)) };
    let fx = Fixture::new(step);
    let record = fx.index.read({
        let id = *fx.token.id();
        move |i| i.find_token(&id)
    });
    let record = tokio::time::timeout(HANG, record)
        .await
        .expect("hang guard: the healthy lookup did not answer")
        .unwrap()
        .unwrap()
        .unwrap();
    let router = wardenlens_api::router(
        Arc::new(FixedStore(*fx.token.id(), record)),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        NoFiles,
    );
    let served = serve(router).await;
    let secret = fx.token.expose();
    // Healthy first: the route answers from the index.
    let (status, _) = served.get("/api/v1/recordings?camera=cam-a", &secret).await;
    assert_eq!(status, 200);
    // Then the lock is held: the fake clock runs to the deadline by itself (each sleep moves it),
    // and the route answers 503 with `Retry-After: 5`, not a hang and not a 500.
    let held = fx.index.lock_background();
    let (status, response) = served.get("/api/v1/recordings?camera=cam-a", &secret).await;
    assert_eq!(status, 503, "{response}");
    assert!(response.contains("retry-after: 5"), "{response}");
    assert!(
        response.contains(r#"{"error":"unavailable"}"#),
        "{response}"
    );
    drop(held);
    served.stop().await;
    assert_eq!(fx.outstanding(), 0);
}

#[tokio::test]
async fn the_authentication_lookup_answers_503_at_the_deadline_with_retry_after() {
    let step = |c: &Arc<FakeClock>| -> Arc<dyn Sleeper> { Arc::new(StepSleeper::new(c)) };
    let fx = Fixture::new(step);
    let router = wardenlens_api::router(
        Arc::new(fx.index.clone()),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        NoFiles,
    );
    let served = serve(router).await;
    let secret = fx.token.expose();
    let (status, _) = served.get("/api/v1/recordings?camera=cam-a", &secret).await;
    assert_eq!(status, 200);
    let held = fx.index.lock_background();
    let (status, response) = served.get("/api/v1/recordings?camera=cam-a", &secret).await;
    assert_eq!(status, 503, "{response}");
    assert!(response.contains("retry-after: 5"), "{response}");
    drop(held);
    served.stop().await;
}

/// ADR 0007 section 9 (#490): the event socket's upgrade authenticates through the one layer, so
/// its credential lookup takes the same 16 lookup permits as every REST route and has the same 2 s
/// deadline: against a wedged index it answers `503` with `Retry-After: 5` (never `401`, never a
/// hang), the permit it took goes back when the blocking closure returns (not when the request is
/// given up: `ticket_490::a_lookup_given_up_on_keeps_its_permit_until_its_closure_returns`), and the
/// outstanding count falls to 0. Healthy, the same request reaches the handler
/// (`400`: the request carries no upgrade headers).
#[tokio::test]
async fn the_event_socket_upgrade_lookup_shares_the_permits_and_answers_503_at_the_deadline() {
    let step = |c: &Arc<FakeClock>| -> Arc<dyn Sleeper> { Arc::new(StepSleeper::new(c)) };
    let fx = Fixture::new(step);
    let router = wardenlens_api::router(
        Arc::new(fx.index.clone()),
        Directory::new(Vec::new()),
        Links::default(),
        NoStorage,
        fx.index.clone(),
        NoFiles,
    );
    let served = serve(router).await;
    let secret = fx.token.expose();
    let (status, _) = served.get("/api/v1/events/ws", &secret).await;
    assert_eq!(status, 400, "a healthy lookup reaches the handler");
    assert_eq!(fx.free_permits(), super::cell::LOOKUP_PERMITS);
    let held = fx.index.lock_background();
    let (status, response) = served.get("/api/v1/events/ws", &secret).await;
    assert_eq!(status, 503, "{response}");
    assert!(response.contains("retry-after: 5"), "{response}");
    assert!(
        response.contains(r#"{"error":"unavailable"}"#),
        "{response}"
    );
    assert!(
        fx.peak() >= 1,
        "the lookup did not run on the shared closure helper"
    );
    drop(held);
    served.stop().await;
    assert_eq!(fx.outstanding(), 0);
    assert_eq!(
        fx.free_permits(),
        super::cell::LOOKUP_PERMITS,
        "the permit did not come back"
    );
}

// ---- (SEC-10) no bare lock outside the helper and the background callers ----

fn wiring_sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                wiring_sources(&path, out);
            }
        } else if Path::new(&name).extension().is_some_and(|e| e == "rs") && name != "tests.rs" {
            out.push((
                path.display().to_string(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

/// True when the `r` at `at` begins a token: nothing identifier-like before it, or only the `b` or
/// `c` of `br"..."` / `cr"..."` that itself begins one.
fn token_start(c: &[char], at: usize) -> bool {
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    match at.checked_sub(1).map(|p| c[p]) {
        None => true,
        Some('b' | 'c') => at == 1 || !ident(c[at - 2]),
        Some(p) => !ident(p),
    }
}

/// For a raw string that starts with the `r` at `at` (`r"`, `r#"`, `r##"`, ...): the index just
/// past its closing quote and hashes; `None` when this `r` does not open a raw string (a raw
/// identifier `r#try`, a plain identifier). An unterminated raw string ends at the end of text.
fn raw_string_end(c: &[char], at: usize) -> Option<usize> {
    let mut j = at + 1;
    while c.get(j) == Some(&'#') {
        j += 1;
    }
    let hashes = j - at - 1;
    if c.get(j) != Some(&'"') {
        return None;
    }
    j += 1;
    while j < c.len() {
        if c[j] == '"'
            && c[j + 1..]
                .iter()
                .take(hashes)
                .filter(|h| **h == '#')
                .count()
                == hashes
        {
            return Some(j + 1 + hashes);
        }
        j += 1;
    }
    Some(c.len())
}

/// The source without comments (line, and nested block comments) and without any white space.
/// String and character literals are reduced to `""` and `''`, so a `//`, a brace or a banned word
/// inside one is neither a comment nor code.
fn code_only(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match (c[i], c.get(i + 1).copied()) {
            ('/', Some('/')) => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            ('/', Some('*')) => {
                let mut depth = 0_usize;
                while i < c.len() {
                    match (c[i], c.get(i + 1).copied()) {
                        ('/', Some('*')) => {
                            depth += 1;
                            i += 2;
                        }
                        ('*', Some('/')) => {
                            depth -= 1;
                            i += 2;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => i += 1,
                    }
                }
            }
            // A raw string (`r"\"`, `r#"..."#`, `br"..."`): no escapes, ends at `"` and as many `#`
            // as it opened with. Only where `r` starts a token, so `for` or `bar` do not count.
            ('r', Some('"' | '#')) if raw_string_end(&c, i).is_some() && token_start(&c, i) => {
                out.push_str("\"\"");
                i = raw_string_end(&c, i).unwrap_or(c.len());
            }
            ('"', _) => {
                // The contents are dropped (a brace or a banned word in a string is not code).
                out.push_str("\"\"");
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            // A character literal (`'"'`, `'\\''`); a lifetime has no closing quote after one char.
            // An escaped character literal: `'\n'`, `'\''`, `'\"'`, `'\u{1F600}'`.
            ('\'', Some('\\')) => {
                let mut j = i + 3;
                while j < c.len() && c[j] != '\'' {
                    j += 1;
                }
                out.push_str("''");
                i = j + 1;
            }
            ('\'', Some(n)) if n != '\\' && c.get(i + 2) == Some(&'\'') => {
                out.push_str("''");
                i += 3;
            }
            (ch, _) => {
                if !ch.is_whitespace() {
                    out.push(ch);
                }
                i += 1;
            }
        }
    }
    out
}

/// The index just past the `}` that closes the `{` at `open` (code without white space).
fn block_end(code: &str, open: usize) -> usize {
    let mut depth = 0_usize;
    for (i, c) in code.bytes().enumerate().skip(open) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces");
}

/// Every item-level `impl` block of `code` as (header, body), by brace matching.
fn impl_blocks(code: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    for (at, _) in code.match_indices("impl") {
        // An item starts after a `}`, `;`, `]` or at the top; `-> impl Trait` does not.
        let item = at == 0 || matches!(code.as_bytes()[at - 1], b'}' | b';' | b']');
        let Some(open) = code[at..].find('{').map(|o| o + at) else {
            continue;
        };
        if item {
            out.push((&code[at..open], &code[open..block_end(code, open)]));
        }
    }
    out
}

/// What no `wiring/` source may contain, whoever it is (`code` is without white space). `home`
/// is the timed-lock module, which defines `lock_until` and `try_lock`.
fn check_banned(path: &str, code: &str, home: bool, index_rs: bool) {
    for needle in [
        "Mutex::lock",
        "::lock(",
        "block_in_place",
        "spawn_blocking::",
        "spawn_blocking as",
        // `include!` pulls another file into this scope, where it is scanned only as a plain file
        // (it would see `cell`'s private fields if it sits in `cell`).
        "include!",
        // The type that reads rows through the background handle's bare lock: `Storage::open`
        // builds it, and an alias of `Storage` would hide that call, not this name.
        "StorageFiles",
        // A macro defined in one module and expanded in another can write a helper that no scan of
        // the expansion site sees; none exists in `wiring/`, so none may be added (#509).
        "macro_rules!",
        // A raw identifier (`r#read`) is a definition the name matches below would not see.
        "r#",
        // A module file chosen by path would put a source outside the scan.
        "#[path",
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` is banned in wiring/"
        );
    }
    check_test_mods(path, code);
    assert!(
        home || !code.contains("try_lock"),
        "{path}: `try_lock` outside the timed-lock module"
    );
    assert!(
        home || index_rs || !code.contains("lock_until("),
        "{path}: `lock_until(` outside the timed-lock module and the helper"
    );
}

/// `code` without the body of every `impl SegmentIndex for BackgroundIndex` block (the one home
/// of the background lock's callers).
fn without_background_impls(code: &str) -> String {
    let mut rest = code.to_owned();
    for (header, body) in impl_blocks(code) {
        if header == "implSegmentIndexforBackgroundIndex" {
            rest = rest.replace(body, "");
        }
    }
    rest
}

/// The methods of an impl `body` (code without white space) at its top level, as (name, text from
/// `fn` to the closing brace), by brace matching: a nested `fn` is part of its method's text,
/// never a method of its own, so it cannot stand in for one.
fn top_level_methods(body: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut i = 1; // past the impl's `{`
    while i < body.len() {
        if body[i..].starts_with("fn") {
            let name_end = body[i..].find(['(', '<']).map_or(body.len(), |o| o + i);
            let open = body[i..].find('{').map_or(body.len(), |o| o + i);
            let end = block_end(body, open);
            out.push((&body[i + 2..name_end], &body[i..end]));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// The expected source of each pinned method (the pass list, #509). Each is the one form the
/// real file has, compared as `code_only` text, so white space and comments do not matter but
/// every token does. A change to `index.rs` that is meant must change these too, on review.
const PIN_FIND: &str =
    "fn find(&self, id: &TokenId) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read_preauth(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }";
const PIN_FIND_AUTHENTICATED: &str = "fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> Result<Option<TokenRecord>, TokenStoreError> {
        let id = *id;
        self.read(move |index| index.find_token(&id))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => TokenStoreError::Unavailable,
                RequestError::Failed => TokenStoreError::Failed,
            })?
            .map_err(|_| TokenStoreError::Failed)
    }";
const PIN_LIST: &str = "fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> Result<SegmentPage, SegmentListError> {
        let camera = camera.clone();
        let cursor = cursor.cloned();
        let result = self
            .read(move |index| index.list(&camera, from, to, limit, cursor.as_ref()))
            .await
            .map_err(|e| match e {
                RequestError::Unavailable => SegmentListError::Unavailable,
                RequestError::Failed => SegmentListError::Failed,
            })?;
        result.map_err(|e| match e {
            IndexError::InvalidCursor(_) => SegmentListError::InvalidCursor,
            _ => SegmentListError::Failed,
        })
    }";
const PIN_READ: &str = "fn read<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.cell.read(Caller::Authenticated, work).await
    }";
const PIN_READ_PREAUTH: &str = "fn read_preauth<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> R + Send + 'static,
    {
        self.cell.read(Caller::PreAuth, work).await
    }";
const PIN_WRITE: &str = "fn write<R, F>(&self, work: F) -> Result<R, RequestError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> R + Send + 'static,
    {
        self.cell.write(work).await
    }";
const PIN_STRUCT: &str = "#[derive(Clone)]
pub(crate) struct SharedIndex {
    cell: Arc<IndexCell>,
}";
const PIN_WITH_TIMING: &str = "fn with_timing(
    index: Index,
    clock: Arc<dyn MonotonicClock>,
    sleeper: Arc<dyn Sleeper>,
) -> (SharedIndex, BackgroundIndex) {
    let cell = Arc::new(IndexCell::new(index, clock, sleeper));
    (
        SharedIndex {
            cell: Arc::clone(&cell),
        },
        BackgroundIndex { cell },
    )
}";
const PIN_USE_TOKEN: &str =
    "use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};";
const PIN_USE_STORAGE: &str = "use wardenlens_core::storage::{
    IndexedSegment, SegmentCursor, SegmentId, SegmentIndex, SegmentListError, SegmentLister,
    SegmentPage, StoredSegment, Tier, TierTotals,
};";
/// The cfg attributes `index.rs` has (and the only ones it may have).
const PIN_CFGS: [&str; 2] = [
    "#[cfg(test)]modtests;",
    "#[cfg(test)]useself::cell::{LockTimeout,lock_until};",
];
/// Every `impl .. SharedIndex` header of `index.rs`, and of its child `auth.rs`.
const INDEX_IMPLS: [&str; 5] = [
    "implstd::fmt::DebugforSharedIndex",
    "implSegmentLookupforSharedIndex",
    "implSegmentListerforSharedIndex",
    "implTokenStoreforSharedIndex",
    "implSharedIndex",
];
const AUTH_IMPLS: [&str; 4] = [
    "implSharedIndex",
    "implUserStoreforSharedIndex",
    "implUserAdminforSharedIndex",
    "implSessionStoreforSharedIndex",
];
const PIN_USE_CELL: &str =
    "use self::cell::{Caller, IndexCell, MonotonicClock, RealClock, Sleeper, ThreadSleeper};";

/// The pass list for a port impl (#490, #509). `body` (code without white space) must hold exactly
/// the pinned methods, each in its one expected form: `find` on the pre-auth share, the
/// re-validation and the listing on the authenticated one. A swap, a mix, a respelling of a call
/// (`Self::read(self, ..)`, `<Caller>::PreAuth`, a wrapper, an alias, a macro) or any extra item
/// is refused, whatever the spelling, because only the one form passes.
fn check_port_methods(path: &str, header: &str, body: &str) {
    let pins: &[(&str, &str)] = if header == "implTokenStoreforSharedIndex" {
        &[
            ("find", PIN_FIND),
            ("find_authenticated", PIN_FIND_AUTHENTICATED),
        ]
    } else {
        &[("list", PIN_LIST)]
    };
    let methods = top_level_methods(body);
    for (name, pin) in pins {
        let mut found = methods.iter().filter(|(n, _)| n == name);
        let (_, text) = found
            .next()
            .unwrap_or_else(|| panic!("{path}: `{header}` has no `{name}`"));
        assert!(
            found.next().is_none(),
            "{path}: `{header}` has `{name}` twice"
        );
        assert_eq!(
            *text,
            code_only(pin),
            "{path}: `{name}` is not its pinned form"
        );
    }
    let mut expected = String::new();
    for (_, pin) in pins {
        expected.push_str("async");
        expected.push_str(&code_only(pin));
    }
    assert_eq!(
        body,
        format!("{{{expected}}}"),
        "{path}: `{header}` holds more than its pinned methods"
    );
    assert!(
        !body.contains("lock_background"),
        "{path}: `{header}` takes the bare lock"
    );
}

/// True when `header` has `word` as a whole word directly followed by `for` (`implTokenStorefor..`,
/// `impl<T>TokenStorefor..`), not `TokenStoreError`.
fn names_port(header: &str, word: &str) -> bool {
    header.match_indices(word).any(|(i, _)| {
        header[i + word.len()..].starts_with("for")
            && (header[..i].ends_with("impl")
                || !header[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

/// Every `impl` header of `code` that implements a port trait, as (position, header, body),
/// wherever it sits: after any character, in a nested module, path-qualified, behind an attribute.
fn port_impls(code: &str) -> Vec<(usize, &str, &str)> {
    let mut out = Vec::new();
    for (at, _) in code.match_indices("impl") {
        let Some(open) = code[at..].find('{').map(|o| o + at) else {
            continue;
        };
        let header = &code[at..open];
        if names_port(header, "TokenStore") || names_port(header, "SegmentLister") {
            out.push((at, header, &code[open..block_end(code, open)]));
        }
    }
    out
}

/// Every `impl` header of `code` that names `SharedIndex` at all (any trait, any spelling), as
/// (position, header, body).
fn shared_index_impls(code: &str) -> Vec<(usize, &str, &str)> {
    let mut out = Vec::new();
    for (at, _) in code.match_indices("impl") {
        let Some(open) = code[at..].find('{').map(|o| o + at) else {
            continue;
        };
        let header = &code[at..open];
        if header.contains("SharedIndex") {
            out.push((at, header, &code[open..block_end(code, open)]));
        }
    }
    out
}

/// Every impl naming `SharedIndex` in `code` is one of `allowed`, once each, at the top level.
fn check_shared_index_impls(path: &str, code: &str, allowed: &[&str]) {
    let found = shared_index_impls(code);
    for (_, header, _) in &found {
        assert!(
            allowed.contains(header),
            "{path}: `{header}` is not an allowed impl for `SharedIndex`"
        );
    }
    for header in allowed {
        let n = found.iter().filter(|(_, h, _)| h == header).count();
        assert_eq!(n, 1, "{path}: `{header}` count");
    }
    for (at, header, _) in &found {
        assert!(
            depth_at(code, *at) == 0,
            "{path}: `{header}` is nested (cfg)"
        );
    }
}

/// `mod tests;` is skipped by the scan (it is test code), so every one must be test-only.
fn check_test_mods(path: &str, code: &str) {
    for (at, _) in code.match_indices("modtests;") {
        let before = &code[..at];
        // Past a visibility: `pub` or `pub(in crate::wiring)`.
        let before = if before.ends_with(')') {
            before.rfind("pub(").map_or(before, |p| &before[..p])
        } else {
            before.strip_suffix("pub").unwrap_or(before)
        };
        assert!(
            before.ends_with("#[cfg(test)]"),
            "{path}: `mod tests;` without `#[cfg(test)]` (the scan skips it)"
        );
    }
}

/// The rules for a source outside `wiring/` (`code` is [`code_only`] of it): it may not implement
/// anything for `SharedIndex` or a port, nor rename the handle, nor hide a `mod tests;`.
fn check_cli_source(path: &str, code: &str) {
    assert!(
        shared_index_impls(code).is_empty() && port_impls(code).is_empty(),
        "{path}: an impl for `SharedIndex` or a port outside wiring/"
    );
    assert!(!code.contains("SharedIndexas"), "{path}: `SharedIndexas`");
    assert!(!code.contains("#[path"), "{path}: `#[path`");
    check_test_mods(path, code);
}

/// Every source of the CLI outside `wiring/`, test modules aside (`mod tests;` is gated above).
fn cli_sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" && name != "wiring" {
                cli_sources(&path, out);
            }
        } else if Path::new(&name).extension().is_some_and(|e| e == "rs") && name != "tests.rs" {
            out.push((
                path.display().to_string(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

/// The brace depth at byte `at` of `code`.
fn depth_at(code: &str, at: usize) -> i64 {
    code[..at].bytes().fold(0_i64, |d, b| {
        d + i64::from(b == b'{') - i64::from(b == b'}')
    })
}

/// The start of every definition `fn NAME` followed by `<` or `(` (`code` without white space).
fn fn_defs<'a>(code: &'a str, name: &str) -> Vec<&'a str> {
    let key = format!("fn{name}");
    code.match_indices(&key)
        .filter(|(at, _)| code[at + key.len()..].starts_with(['<', '(']))
        .filter_map(|(at, _)| {
            let open = code[at..].find('{')? + at;
            Some(&code[at..block_end(code, open)])
        })
        .collect()
}

/// The structure of `index.rs` that decides which permit share a request takes, as pass lists
/// (#509). Threat model: the scan guards against ACCIDENTAL regressions of the #420 kind (a
/// lookup moved onto the wrong share) and against a single-file edit a reviewer could miss.
/// A deliberate multi-file evasion (a decoy trait, a production-only alias or helper, a macro
/// defined in another module) is caught because it must change the pinned structure in a visible
/// way, and every such change is refused here:
///
/// - each port method, the three inherent helpers (`read`, `read_preauth`, `write`), the whole
///   inherent `impl SharedIndex`, `with_timing`, `struct SharedIndex` and the two `use` lines that
///   import the port traits are pinned to their exact `code_only` text;
/// - every `impl .. SharedIndex` (whatever the trait is called) is in the allowed set, once each,
///   at the top level; `type` aliases and inline modules are refused; `Caller` is named 3 times;
/// - the only `cfg` in the file are the two it has today; `macro_rules!`, raw identifiers (`r#`)
///   and `#[path` are refused in every `wiring/` source, `Caller`, `IndexCell` and the port trait
///   renames (`as`) in every other one, and no other source implements anything for `SharedIndex`
///   except the allowed set of `auth.rs` (`check_other_source`, `cli_sources_do_not_impl_shared`).
///
/// Out of scope, stated: macros from other crates; `cfg_attr(path = ..)` on `mod index` in
/// `wiring/mod.rs` or any edit that makes `index.rs` not the file scanned; a build script or
/// proc macro; the share `auth.rs`'s own helpers pick (behavioural tests, and `auth.rs` may
/// contain no `cfg`); `cfg(test)`-only code in other crates.
fn check_ports(path: &str, code: &str) {
    assert!(
        PIN_CFGS.iter().all(|c| code.matches(c).count() == 1) && code.matches("cfg").count() == 2,
        "{path}: a `cfg` other than the two `index.rs` has"
    );
    check_shared_index_impls(path, code, &INDEX_IMPLS);
    check_structure(path, code);
    check_use_lines(path, code);
    let ports = port_impls(code);
    for (at, header, _) in &ports {
        assert!(
            !code[..*at].ends_with([']', ')']),
            "{path}: `{header}` is behind an attribute (cfg)"
        );
    }
    for (name, header) in [
        ("TokenStore", "implTokenStoreforSharedIndex"),
        ("SegmentLister", "implSegmentListerforSharedIndex"),
    ] {
        let named: Vec<_> = ports.iter().filter(|(_, h, _)| h.contains(name)).collect();
        assert!(
            named.iter().all(|(_, h, _)| *h == header),
            "{path}: a `{name}` impl other than `{header}`"
        );
        assert_eq!(named.len(), 1, "{path}: `{header}` count");
    }
    for (header, body) in ports.iter().map(|(_, h, b)| (h, b)) {
        check_port_methods(path, header, body);
    }
    assert_eq!(
        code.matches("Caller").count(),
        3,
        "{path}: `Caller` is named only by its import and the two helpers"
    );
    for (name, pin) in [("read", PIN_READ), ("read_preauth", PIN_READ_PREAUTH)] {
        let defs = fn_defs(code, name);
        assert_eq!(defs.len(), 1, "{path}: `{name}` is defined once");
        assert_eq!(
            defs[0],
            code_only(pin),
            "{path}: `{name}` is not its pinned form"
        );
    }
}

/// `struct SharedIndex`, the inherent impl and `with_timing` as pinned; no `type` alias at the top
/// level and no inline module.
fn check_structure(path: &str, code: &str) {
    let pin_struct = code_only(PIN_STRUCT);
    assert_eq!(
        code.matches("structSharedIndex").count(),
        1,
        "{path}: `struct SharedIndex` count"
    );
    assert_eq!(
        code.matches(pin_struct.as_str()).count(),
        1,
        "{path}: `struct SharedIndex` is not its pinned form"
    );
    let inherent: Vec<_> = shared_index_impls(code)
        .into_iter()
        .filter(|(_, h, _)| *h == "implSharedIndex")
        .collect();
    let mut expected = String::from("{");
    for pin in [PIN_READ, PIN_READ_PREAUTH, PIN_WRITE] {
        expected.push_str("pub(crate)async");
        expected.push_str(&code_only(pin));
    }
    expected.push('}');
    assert_eq!(
        inherent.first().map(|(_, _, b)| *b),
        Some(expected.as_str()),
        "{path}: `impl SharedIndex` is not its pinned form"
    );
    let with_timing = fn_defs(code, "with_timing");
    assert_eq!(
        with_timing.first().copied(),
        Some(code_only(PIN_WITH_TIMING).as_str()),
        "{path}: `with_timing` is not its pinned form"
    );
    assert_eq!(with_timing.len(), 1, "{path}: `with_timing` count");
    for (at, _) in code.match_indices("type") {
        let item = at == 0 || code[..at].ends_with([';', '}', ']']);
        let named = code[at + 4..].starts_with(|c: char| c.is_alphabetic() || c == '_');
        assert!(
            !(item && named && depth_at(code, at) == 0),
            "{path}: a `type` alias"
        );
    }
    for (at, _) in code.match_indices("mod") {
        let item = at == 0 || code[..at].ends_with([';', '{', '}', ']', ')']);
        let rest = &code[at + 3..];
        if item && rest.starts_with(|c: char| c.is_alphabetic() || c == '_') {
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_'));
            assert!(
                end.is_some_and(|e| rest[e..].starts_with(';')),
                "{path}: an inline module"
            );
        }
    }
}

/// Every `use` that names a port trait is one of the two pinned lines (no `as`, no other path).
fn check_use_lines(path: &str, code: &str) {
    let pins = [code_only(PIN_USE_TOKEN), code_only(PIN_USE_STORAGE)];
    assert!(
        !code.contains("TokenStoreas") && !code.contains("SegmentListeras"),
        "{path}: a port trait renamed with `as`"
    );
    assert!(
        !code.contains("SharedIndexas") && !code.contains("IndexCellas"),
        "{path}: `SharedIndex` or `IndexCell` renamed with `as`"
    );
    for pin in &pins {
        assert_eq!(
            code.matches(pin.as_str()).count(),
            1,
            "{path}: `{pin}` count"
        );
    }
    assert_eq!(
        code.matches(code_only(PIN_USE_CELL).as_str()).count(),
        1,
        "{path}: the `cell` import"
    );
    for (at, _) in code.match_indices("use") {
        let item = at == 0
            || code[..at].ends_with([';', '{', '}', ']', ')'])
            || code[..at].ends_with("pub");
        let stmt = code[at..].find(';').map_or(code.len(), |e| e + at + 1);
        let stmt = &code[at..stmt];
        let names = stmt.contains("TokenStore") || stmt.contains("SegmentLister");
        assert!(
            !(item && names) || pins.iter().any(|p| p == stmt),
            "{path}: a `use` of a port trait other than the pinned lines"
        );
    }
}

/// The rules for `wiring/index.rs`: the mutex is private to `cell`, so what is left to check is
/// that nothing here names it, and that the port impls use the helper wherever they sit.
fn check_index_source(path: &str, text: &str) {
    assert!(text.is_ascii(), "{path}: the source is not ASCII");
    let code = code_only(text);
    check_banned(path, &code, false, false);
    assert_eq!(
        without_background_impls(&code)
            .matches("lock_background")
            .count(),
        0,
        "{path}: `lock_background` outside `impl SegmentIndex for BackgroundIndex`"
    );
    for needle in [".lock()", "spawn_blocking", "lock_until(", "Mutex<Index>"] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` belongs in cell.rs"
        );
    }
    let blocks = impl_blocks(&code);
    assert_eq!(
        blocks
            .iter()
            .filter(|(h, _)| *h == "implSegmentIndexforBackgroundIndex")
            .count(),
        1,
        "{path}: the background impl"
    );
    // The request-path handle is not a `SegmentIndex` (the compile-time test pins it too).
    assert!(
        !code.contains("SegmentIndexforSharedIndex"),
        "{path}: `SharedIndex` implements `SegmentIndex`"
    );
    check_ports(path, &code);
}

/// The rules for `wiring/index/cell.rs`, the one home of the mutex: no child modules (a child
/// could read its private fields), and each of the lock, the `try_lock` of the timed wait and the
/// blocking closure exactly once, at its sanctioned site.
fn check_cell_source(path: &str, text: &str) {
    let code = code_only(text);
    check_banned(path, &code, true, true);
    for (at, _) in code.match_indices("mod") {
        let item = at == 0
            || code[..at].ends_with([';', '{', '}', ']', ')'])
            || code[..at].ends_with("pub");
        let named = code[at + 3..].starts_with(|c: char| c.is_alphabetic() || c == '_');
        assert!(!(item && named), "{path}: cell declares a module");
    }
    let inside = |needle: &str, home: &str| {
        assert_eq!(code.matches(needle).count(), 1, "{path}: `{needle}` count");
        let at = code.find(needle).unwrap();
        let start = code.find(home).unwrap_or_else(|| panic!("{path}: {home}"));
        let open = start + code[start..].find('{').unwrap();
        assert!(
            (open..block_end(&code, open)).contains(&at),
            "{path}: `{needle}` is not inside `{home}`"
        );
    };
    inside(".lock(", "fnlock_background(");
    inside("try_lock", "fnlock_until<");
    inside("spawn_blocking", "asyncfnrun<");
    inside("lock_until(", "fnlocked<");
    inside(".with_busy_timeout(", "fnlocked<");
    assert_eq!(code.matches("fnlock_background(").count(), 1, "{path}");
    // Only the definition names it: no other fn of the cell may call the bare lock.
    assert!(
        !code.contains(".lock_background") && !code.contains("::lock_background"),
        "{path}: a call of `lock_background` inside the cell"
    );
}

/// True when `code` (without white space) has a statement other than a `use` that ends with the
/// type name `Storage` (a `type Opener = ...Storage;` alias).
fn storage_type_alias(code: &str) -> bool {
    code.match_indices("Storage;").any(|(at, _)| {
        let word_start =
            at == 0 || !code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
        let stmt = code[..at].rfind([';', '{', '}']).map_or(0, |i| i + 1);
        let head = &code[stmt..at];
        word_start && !head.starts_with("use") && !head.starts_with("pubuse")
    })
}

/// `auth.rs` implements the auth ports for `SharedIndex` (its allowed set); no other source
/// implements anything for it.
fn check_shared_index_impls_elsewhere(path: &str, code: &str) {
    if path.ends_with("index/auth.rs") {
        check_shared_index_impls(path, code, &AUTH_IMPLS);
    } else {
        assert!(
            shared_index_impls(code).is_empty(),
            "{path}: an impl for `SharedIndex` outside index.rs and auth.rs"
        );
    }
}

/// The rules for every other wiring source (`code` is [`code_only`] of it).
fn check_other_source(path: &str, code: &str) {
    assert!(
        !code.contains("lock_background"),
        "{path} calls the background lock"
    );
    check_banned(path, code, false, false);
    assert!(
        port_impls(code).is_empty(),
        "{path}: a port impl (`TokenStore`, `SegmentLister`) outside wiring/index.rs"
    );
    check_shared_index_impls_elsewhere(path, code);
    for needle in [
        "Caller",
        "IndexCell",
        "TokenStoreas",
        "SegmentListeras",
        "SharedIndexas",
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` outside index.rs and cell.rs"
        );
    }
    assert!(
        !path.ends_with("index/auth.rs") || !code.contains("cfg"),
        "{path}: `cfg` in auth.rs (its helpers pick the share)"
    );
    // `Storage::open` and `open_with` build a `StorageFiles` that reads rows through the
    // background handle's bare lock; the service uses `open_on`, which requires a lookup.
    // These are `test-support`-only in `wardenlens-storage`, so the type system keeps them out of a
    // production build; the text scan is the backstop, including the spellings that hide the call.
    for needle in [
        "Storage::open(",
        "Storage::open_with(",
        "::open::<",
        "::open_with::<",
        "Storageas",
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}`: a request-path `StorageFiles` without a lookup"
        );
    }
    assert!(!storage_type_alias(code), "{path}: an alias of `Storage`");
    // The background handle is named only where it is built and handed to the recorders and the
    // storage loop (`wiring/mod.rs`).
    assert!(
        path.ends_with("wiring/mod.rs") || !code.contains("BackgroundIndex"),
        "{path} names `BackgroundIndex`"
    );
}

#[test]
fn no_source_outside_wiring_implements_for_the_shared_index() {
    let mut files = Vec::new();
    cli_sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    assert!(files.len() > 10, "the scan found the sources");
    for (path, text) in &files {
        check_cli_source(path, &code_only(text));
    }
}

#[test]
fn a_bare_lock_on_the_shared_index_appears_only_in_the_sanctioned_places() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring");
    let mut files = Vec::new();
    wiring_sources(&root, &mut files);
    assert!(files.len() > 5, "the scan found the sources");
    let (mut seen_index, mut seen_cell) = (false, false);
    for (path, text) in &files {
        let code = code_only(text);
        if path.ends_with("wiring/index.rs") {
            seen_index = true;
            check_index_source(path, text);
        } else if path.ends_with("wiring/index/cell.rs") {
            seen_cell = true;
            check_cell_source(path, text);
        } else {
            check_other_source(path, &code);
        }
        // The mutex type is named only where it lives.
        if !path.ends_with("wiring/index/cell.rs") {
            assert!(
                !code.contains("Mutex<Index>"),
                "{path}: `Mutex<Index>` outside cell.rs"
            );
        }
    }
    assert!(seen_cell);
    assert!(seen_index);
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "the adversary's regression test is kept byte for byte"
)]
mod adversary_410;

mod adversary_410_r2;

mod adversary_410_r4;

mod ticket_420;

mod ticket_446;

mod adversary_446;

mod ticket_447;

mod adversary_420;

#[expect(
    clippy::collapsible_if,
    reason = "the adversary's regression test is kept byte for byte"
)]
mod adversary_420_r2;

mod adversary_420_r3;

mod adversary_490;

mod ticket_490;

mod adversary_490_r2;

mod adversary_490_r3;

mod ticket_509;

mod adversary_509_r1;

mod adversary_509_r2;
