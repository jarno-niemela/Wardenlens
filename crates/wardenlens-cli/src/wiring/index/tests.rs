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

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use wardenlens_api::token::Token;
use wardenlens_core::storage::{OpenedSegment, SegmentFiles, SegmentId, SegmentOpenError};
use wardenlens_core::time::UnixMs;
use wardenlens_core::token_store::{NewToken, TokenId, TokenName, TokenRecord};
use wardenlens_ingest::CancelToken;

use super::timed::LockTimeout;
use super::*;
use crate::wiring::status::{Directory, Links};
use crate::wiring::{ConnectionStats, HttpLimits};

/// A hang guard: no test waits on a condition for longer than this in real time.
const HANG: Duration = Duration::from_secs(30);
/// ADR 0007 section 9: written out, so changing the production constant fails the tests.
const ADR_PERMITS: usize = 16;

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
        })
        .unwrap();
        let clock = Arc::new(FakeClock::default());
        let sleeper = sleeper(&clock);
        let own = Arc::clone(&clock);
        let shared_clock: Arc<dyn MonotonicClock> = own;
        let index = SharedIndex::with_timing(raw, shared_clock, sleeper);
        Self {
            _dir: dir,
            clock,
            index,
            token,
        }
    }

    fn outstanding(&self) -> usize {
        self.index
            .lookups
            .outstanding
            .current
            .load(Ordering::SeqCst)
    }

    fn peak(&self) -> usize {
        self.index.lookups.outstanding.peak.load(Ordering::SeqCst)
    }

    fn free_permits(&self) -> usize {
        self.index.lookups.permits.available_permits()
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
        let before = fx.index.lookups.outstanding.total.load(Ordering::SeqCst);
        until("the request reaches its closure or the permit wait", || {
            fx.index.lookups.outstanding.total.load(Ordering::SeqCst) > before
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
            Arc::clone(&fx.index.lookups.permits)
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
            Arc::clone(&fx.index.lookups.permits)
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
    /// `GET path` with the bearer token: the status line's code and the lower-cased head.
    async fn get(&self, path: &str, token: &str) -> (u16, String) {
        let mut s = TcpStream::connect(self.addr).await.unwrap();
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        tokio::time::timeout(HANG, s.read_to_end(&mut buf))
            .await
            .expect("hang guard: the route did not answer")
            .unwrap();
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

// ---- (SEC-10) no bare lock outside the helper and the background callers ----

fn wiring_sources(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                wiring_sources(&path, out);
            }
        } else if Path::new(&name).extension().is_some_and(|e| e == "rs")
            && name != "tests.rs"
            && !name.starts_with("tests_")
        {
            out.push((
                path.display().to_string(),
                fs::read_to_string(&path).unwrap(),
            ));
        }
    }
}

/// The source without comment lines and without any white space.
fn code_only(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .flat_map(|l| l.chars().filter(|c| !c.is_whitespace()))
        .collect()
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
    ] {
        assert!(
            !code.contains(needle),
            "{path}: `{needle}` is banned in wiring/"
        );
    }
    assert!(
        home || !code.contains("try_lock"),
        "{path}: `try_lock` outside the timed-lock module"
    );
    assert!(
        home || index_rs || !code.contains("lock_until("),
        "{path}: `lock_until(` outside the timed-lock module and the helper"
    );
}

/// The rules for `wiring/index.rs` itself, by structure rather than by position.
fn check_index_source(path: &str, text: &str) {
    // Whitespace-free code, so a call split over lines (`idx\n.lock()`) is still seen.
    let code = code_only(text);
    check_banned(path, &code, false, true);
    let blocks = impl_blocks(&code);
    // The bare background lock appears in `impl SegmentIndex for SharedIndex` and in its own
    // definition, nowhere else, in whatever order the impls stand.
    let mut elsewhere = code.clone();
    let mut background_impls = 0;
    for (header, body) in &blocks {
        if *header == "implSegmentIndexforSharedIndex" {
            background_impls += 1;
            elsewhere = elsewhere.replace(body, "");
        }
    }
    assert_eq!(background_impls, 1, "{path}: the background impl");
    assert_eq!(
        elsewhere.matches("lock_background").count(),
        1,
        "{path}: `lock_background` outside the background impl, other than its definition"
    );
    assert_eq!(elsewhere.matches("fnlock_background(").count(), 1, "{path}");
    // Every request-path port impl goes through the helper, wherever it sits.
    let mut ports = 0;
    for (header, body) in &blocks {
        if header.starts_with("implTokenStore") || header.starts_with("implSegmentLister") {
            ports += 1;
            assert!(
                body.contains(".read("),
                "{path}: `{header}` does not use the helper"
            );
            assert!(
                !body.contains("lock_background"),
                "{path}: `{header}` takes the bare lock"
            );
            assert!(
                !body.contains(".index"),
                "{path}: `{header}` touches the mutex"
            );
        }
    }
    assert_eq!(ports, 2, "{path}: the port impls were found");
    // `.lock()`: exactly once, the bare background lock itself, whatever the receiver.
    assert_eq!(
        code.matches(".lock()").count(),
        1,
        "{path}: a second `.lock()`"
    );
    let at = code.find(".lock()").unwrap();
    assert!(
        code[..at].ends_with("self.index"),
        "{path}: the one `.lock()` is not on self.index"
    );
    assert!(
        code[..at]
            .rfind("fnlock_background(")
            .is_some_and(|f| at - f < 80),
        "{path}: the one `.lock()` is not inside lock_background"
    );
    // The one blocking closure and the one timed lock are the helper's.
    assert_eq!(
        code.matches("spawn_blocking").count(),
        1,
        "{path}: spawn_blocking"
    );
    assert_eq!(code.matches("lock_until(").count(), 1, "{path}: lock_until");
    let read = code.find("asyncfnread<").expect("the helper `read`");
    let open = read + code[read..].find('{').unwrap();
    let helper = &code[open..block_end(&code, open)];
    assert!(
        helper.contains("spawn_blocking(") && helper.contains("lock_until("),
        "{path}: the blocking closure and the timed lock are not inside `read`"
    );
}

#[test]
fn a_bare_lock_on_the_shared_index_appears_only_in_the_sanctioned_places() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/wiring");
    let mut files = Vec::new();
    wiring_sources(&root, &mut files);
    assert!(files.len() > 5, "the scan found the sources");
    let mut seen_index = false;
    for (path, text) in &files {
        let is_index = path.ends_with("wiring/index.rs");
        // The bare lock is `lock_background`; its callers are the SegmentIndex impl only.
        if is_index {
            seen_index = true;
            check_index_source(path, text);
        } else {
            let code = code_only(text);
            assert!(
                !code.contains("lock_background"),
                "{path} calls the background lock"
            );
            check_banned(path, &code, path.ends_with("index/timed.rs"), false);
            for (at, _) in code.match_indices(".lock()") {
                let receiver = code[..at]
                    .chars()
                    .rev()
                    .take(40)
                    .collect::<String>()
                    .to_lowercase();
                assert!(
                    !receiver.contains("xedni"),
                    "{path}: a lock on something named index: {}",
                    &code[at.saturating_sub(40)..at + 7]
                );
            }
        }
    }
    assert!(seen_index);
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "the adversary's regression test is kept byte for byte"
)]
mod adversary_410;

mod adversary_410_r2;
