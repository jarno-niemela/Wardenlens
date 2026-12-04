//! Adversary tests for the event socket's credential re-validation (#490, ADR 0007 section 9 and
//! its #390 amendment), over the public API only: `router` + `with_event_socket`, served by
//! `axum::serve` over in-memory pipes with a paused clock, a hand-written RFC 6455 client, and a
//! scripted token store. Synthetic data only. No real clock: every instant is tokio's paused
//! time, and threads are coordinated with a `watch` channel.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]
mod common;

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::future::Future;
use std::io;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use wardenlens_api::token::Token;
use wardenlens_api::{EventSocketSettings, ShutdownTrigger, shutdown_channel, with_event_socket};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, DisplayName, Host, LinkState,
    LinkStatus, ModelRef, RtspPath, StreamSet,
};
use wardenlens_core::storage::{
    ArchiveCondition, MemorySegmentFiles, MinFreePercent, StorageSnapshot, StorageStatus,
    StorageStatusError, TierStatus, VolumeSpace, VolumeStatus,
};
use wardenlens_core::time::{Clock, Timestamp};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

const HOUR: Duration = Duration::from_secs(3600);
const S: Duration = Duration::from_secs(1);

// ---- a scripted token store ---------------------------------------------------------------------

/// What one lookup does.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// Answers from the records (valid unless revoked there).
    Records,
    /// Answers "revoked".
    Revoked,
    /// The store failed.
    Fail,
    /// The store's own deadline passed (`503` on the request path).
    Busy,
    /// Never answers until released.
    Hang,
    /// Waits this long (virtual), then does `Records`.
    Delay(Duration),
    /// Waits this long (virtual), then answers "revoked".
    DelayRevoked(Duration),
    /// The lookup panics.
    Panic,
}

struct Inner {
    records: Mutex<HashMap<String, TokenRecord>>,
    /// Consumed one per lookup; when empty, `default` is used.
    plan: Mutex<VecDeque<Step>>,
    default: Mutex<Step>,
    calls: AtomicUsize,
    outstanding: AtomicUsize,
    peak: AtomicUsize,
    release: watch::Sender<bool>,
}

#[derive(Clone)]
struct Store(Arc<Inner>);

impl Store {
    fn new() -> Self {
        let (release, _) = watch::channel(false);
        Self(Arc::new(Inner {
            records: Mutex::new(HashMap::new()),
            plan: Mutex::new(VecDeque::new()),
            default: Mutex::new(Step::Records),
            calls: AtomicUsize::new(0),
            outstanding: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            release,
        }))
    }
    fn plan(&self, steps: &[Step]) {
        self.0.plan.lock().unwrap().extend(steps.iter().copied());
    }
    fn set_default(&self, step: Step) {
        *self.0.default.lock().unwrap() = step;
    }
    fn calls(&self) -> usize {
        self.0.calls.load(Ordering::SeqCst)
    }
    fn outstanding(&self) -> usize {
        self.0.outstanding.load(Ordering::SeqCst)
    }
    fn peak(&self) -> usize {
        self.0.peak.load(Ordering::SeqCst)
    }
    fn release_all(&self) {
        let _ = self.0.release.send(true);
    }
    fn revoke(&self, id: &str) {
        self.0.records.lock().unwrap().get_mut(id).unwrap().revoked = true;
    }
}

/// Counts a lookup as outstanding for exactly as long as its future exists.
struct Outstanding(Arc<Inner>);

impl Outstanding {
    fn new(inner: &Arc<Inner>) -> Self {
        let now = inner.outstanding.fetch_add(1, Ordering::SeqCst) + 1;
        inner.peak.fetch_max(now, Ordering::SeqCst);
        Self(Arc::clone(inner))
    }
}

impl Drop for Outstanding {
    fn drop(&mut self) {
        self.0.outstanding.fetch_sub(1, Ordering::SeqCst);
    }
}

impl TokenStore for Store {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let inner = Arc::clone(&self.0);
        let id = id.as_str().to_owned();
        inner.calls.fetch_add(1, Ordering::SeqCst);
        let step = inner
            .plan
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| *inner.default.lock().unwrap());
        let guard = Outstanding::new(&inner);
        let mut release = inner.release.subscribe();
        async move {
            let _guard = guard;
            let records = |inner: &Inner| Ok(inner.records.lock().unwrap().get(&id).cloned());
            let revoked = |inner: &Inner| {
                Ok(inner
                    .records
                    .lock()
                    .unwrap()
                    .get(&id)
                    .cloned()
                    .map(|mut r| {
                        r.revoked = true;
                        r
                    }))
            };
            match step {
                Step::Records => records(&inner),
                Step::Revoked => revoked(&inner),
                Step::Fail => Err(TokenStoreError::Failed),
                Step::Busy => Err(TokenStoreError::Unavailable),
                Step::Hang => {
                    let _ = release.wait_for(|r| *r).await;
                    records(&inner)
                }
                Step::Delay(d) => {
                    tokio::time::sleep(d).await;
                    records(&inner)
                }
                Step::DelayRevoked(d) => {
                    tokio::time::sleep(d).await;
                    revoked(&inner)
                }
                Step::Panic => panic!("synthetic lookup panic"),
            }
        }
    }
}

// ---- other fake ports -------------------------------------------------------------------------

fn camera(id: &str) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new("/main").unwrap(), None),
    )
}

#[derive(Clone, Default)]
struct Dir(Arc<Vec<String>>);

impl CameraDirectory for Dir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(self.0.iter().map(|id| camera(id)).collect()))
    }
    fn get(
        &self,
        _id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

#[derive(Clone, Default)]
struct Link;

impl CameraStatus for Link {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(Some(LinkStatus {
            state: LinkState::Streaming,
            since: Timestamp::from_unix_millis(1_700_000_000_000),
            last_failure: None,
            attempts: 0,
        }))
    }
}

#[derive(Clone)]
struct Stor;

impl StorageStatus for Stor {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        let min = MinFreePercent::new(25).unwrap();
        let volume = |free| {
            Some(VolumeStatus::new(
                VolumeSpace {
                    capacity_bytes: 1000,
                    free_bytes: free,
                },
                min,
            ))
        };
        let mut s = StorageSnapshot::initial();
        s.hot = TierStatus::new(min, volume(600), 1, None, None);
        s.archive = TierStatus::new(min, volume(900), 0, None, None);
        s.archive_condition = ArchiveCondition::Available;
        s.last_tick = Some(Timestamp::from_unix_millis(1));
        std::future::ready(Ok(s))
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

// ---- the server -------------------------------------------------------------------------------

struct Pipes(mpsc::UnboundedReceiver<DuplexStream>);

impl axum::serve::Listener for Pipes {
    type Io = DuplexStream;
    type Addr = ();

    async fn accept(&mut self) -> (DuplexStream, ()) {
        match self.0.recv().await {
            Some(s) => (s, ()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    feed: mpsc::UnboundedSender<DuplexStream>,
    trigger: ShutdownTrigger,
    store: Store,
    bearers: Vec<String>,
    ids: Vec<String>,
}

fn rig(max: usize, per: usize, tokens: usize) -> Rig {
    let store = Store::new();
    let mut bearers = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..tokens {
        let token = Token::generate().unwrap();
        store.0.records.lock().unwrap().insert(
            token.id().as_str().to_owned(),
            TokenRecord {
                digest: token.secret().digest(),
                revoked: false,
                role: Role::Viewer,
            },
        );
        bearers.push(format!("Bearer {}", token.expose()));
        ids.push(token.id().as_str().to_owned());
    }
    let router = wardenlens_api::router(
        Arc::new(store.clone()),
        Dir(Arc::new(vec!["cam-a".to_owned()])),
        Link,
        Stor,
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    let (trigger, signal) = shutdown_channel();
    let settings = EventSocketSettings::new(max, per, signal, Arc::new(FixedClock));
    let router = with_event_socket(router, settings);
    let (feed, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        axum::serve(Pipes(rx), router).await.unwrap();
    });
    Rig {
        feed,
        trigger,
        store,
        bearers,
        ids,
    }
}

// ---- a hand-written WebSocket client ----------------------------------------------------------

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

fn frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![(u8::from(fin) << 7) | opcode];
    let len = payload.len();
    assert!(len < 126);
    f.push(0x80 | u8::try_from(len).unwrap());
    let mask = [0x12, 0x34, 0x56, 0x78];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

fn parse(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    let b0 = *buf.first()?;
    let b1 = *buf.get(1)?;
    let (len, head) = match b1 & 0x7f {
        126 => (
            usize::from(u16::from_be_bytes([*buf.get(2)?, *buf.get(3)?])),
            4,
        ),
        127 => return None,
        n => (usize::from(n), 2),
    };
    let payload = buf.get(head..head + len)?.to_vec();
    Some((b0 & 0x0f, payload, head + len))
}

struct Client {
    io: DuplexStream,
    buf: Vec<u8>,
}

/// How a watched socket ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// A close frame with this code, at this virtual instant.
    Closed(u16, Instant),
    /// The stream ended without a close frame.
    Dropped,
    /// Still open at the deadline.
    Open,
}

impl Client {
    /// Opens a socket; returns it with the instant the request was sent.
    async fn open(rig: &Rig, bearer: &str) -> (Self, Instant) {
        let (mut io, server) = tokio::io::duplex(64 * 1024);
        let sent = Instant::now();
        rig.feed.send(server).unwrap();
        let mut req = format!(
            "GET /api/v1/events/ws HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n"
        );
        let _ = write!(req, "Authorization: {bearer}\r\n");
        req.push_str("\r\n");
        io.write_all(req.as_bytes()).await.unwrap();
        let mut c = Self {
            io,
            buf: Vec::new(),
        };
        loop {
            if let Some(end) = c.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = c.buf.drain(..end + 4).collect();
                let text = String::from_utf8(head).unwrap();
                assert!(text.starts_with("HTTP/1.1 101"), "{text}");
                return (c, sent);
            }
            assert!(c.fill().await, "the server closed before a reply head");
        }
    }

    async fn fill(&mut self) -> bool {
        let mut chunk = [0_u8; 4096];
        match tokio::time::timeout(HOUR, self.io.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => {
                self.buf.extend_from_slice(&chunk[..n]);
                true
            }
            Ok(_) => false,
            Err(elapsed) => panic!("the server sent nothing for an hour: {elapsed}"),
        }
    }

    async fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            if let Some((op, payload, used)) = parse(&self.buf) {
                self.buf.drain(..used);
                return Some((op, payload));
            }
            if !self.fill().await {
                return None;
            }
        }
    }

    /// Reads frames until `deadline`, answering pings.
    async fn watch_until(&mut self, deadline: Instant) -> End {
        loop {
            match tokio::time::timeout_at(deadline, self.frame()).await {
                Err(_) => return End::Open,
                Ok(None) => return End::Dropped,
                Ok(Some((OP_CLOSE, p))) => {
                    return End::Closed(u16::from_be_bytes([p[0], p[1]]), Instant::now());
                }
                Ok(Some((OP_PING, p))) => {
                    let _ = self.io.write_all(&frame(true, OP_PONG, &p)).await;
                }
                Ok(Some(_)) => {}
            }
        }
    }
}

/// Opens one socket of a 1-token rig and gives the instant `L` (the upgrade's lookup started).
async fn one() -> (Rig, Client, Instant) {
    let r = rig(8, 4, 1);
    let (c, l) = Client::open(&r, &r.bearers[0]).await;
    assert_eq!(r.store.calls(), 1, "the upgrade's own lookup");
    (r, c, l)
}

/// Lets every task run to its next await point without moving the clock much.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

// ---- the 1011 window (W1) -------------------------------------------------------------------

/// A store that never answers: the first period waits 5 s and fails, the next two are skipped
/// (the lookup is still out) and fail, so `1011` lands at `L + 90 s` exactly, and no second lookup
/// was ever started for this socket.
#[tokio::test(start_paused = true)]
async fn adv490_a_hung_lookup_is_never_doubled_and_1011_lands_at_l_plus_90() {
    let (r, mut c, l) = one().await;
    r.store.set_default(Step::Hang);
    let end = c.watch_until(l + 200 * S).await;
    assert_eq!(end, End::Closed(1011, l + 90 * S));
    assert_eq!(r.store.calls(), 2, "one re-validation lookup only");
    assert_eq!(
        r.store.outstanding(),
        1,
        "the abandoned lookup is not cancelled"
    );
    // The socket is gone; nothing more is looked up for it, however long we wait.
    tokio::time::sleep(600 * S).await;
    assert_eq!(r.store.calls(), 2);
    r.store.release_all();
    settle().await;
    assert_eq!(
        r.store.outstanding(),
        0,
        "the lookup returned once released"
    );
}

/// Two fast failures and a third attempt that times out: `1011` at `L + 95 s`, the top of the
/// window.
#[tokio::test(start_paused = true)]
async fn adv490_fail_fail_then_a_timing_out_third_attempt_lands_at_l_plus_95() {
    let (r, mut c, l) = one().await;
    r.store.plan(&[Step::Fail, Step::Busy, Step::Hang]);
    let end = c.watch_until(l + 200 * S).await;
    assert_eq!(end, End::Closed(1011, l + 95 * S));
    r.store.release_all();
}

/// The ADR's `L` is the start of the upgrade's own lookup, but the ticks count from the end of the
/// upgrade. An upgrade lookup that takes 1.9 s (inside its 2 s deadline) moves every tick by
/// 1.9 s: with two failed periods and a timing-out third, the close must still land by
/// `L + 95 s` (W1).
#[tokio::test(start_paused = true)]
async fn adv490_a_slow_upgrade_lookup_does_not_push_1011_past_l_plus_95() {
    let r = rig(8, 4, 1);
    r.store.plan(&[
        Step::Delay(Duration::from_millis(1900)),
        Step::Fail,
        Step::Fail,
        Step::Hang,
    ]);
    let (mut c, l) = Client::open(&r, &r.bearers[0]).await;
    let end = c.watch_until(l + 200 * S).await;
    let End::Closed(code, at) = end else {
        panic!("{end:?}")
    };
    assert_eq!(code, 1011);
    assert!(
        at >= l + 90 * S && at <= l + 95 * S,
        "1011 landed at L + {:?}, outside L + 90 s to L + 95 s",
        at - l
    );
    r.store.release_all();
}

/// A lookup that answers just inside the 5 s wait is a success, period after period.
#[tokio::test(start_paused = true)]
async fn adv490_an_answer_just_inside_the_wait_is_a_success() {
    let (r, mut c, l) = one().await;
    r.store
        .set_default(Step::Delay(Duration::from_millis(4999)));
    assert_eq!(c.watch_until(l + 400 * S).await, End::Open);
}

/// A lookup that answers "valid" 1 s after its wait was abandoned is not an answer: the late
/// success does not reset the count, so three such periods close `1011` at `L + 95 s`.
#[tokio::test(start_paused = true)]
async fn adv490_a_late_success_after_the_timeout_does_not_reset_the_count() {
    let (r, mut c, l) = one().await;
    r.store.set_default(Step::Delay(6 * S));
    let end = c.watch_until(l + 200 * S).await;
    assert_eq!(end, End::Closed(1011, l + 95 * S));
    assert_eq!(r.store.calls(), 4, "upgrade plus one lookup per period");
}

/// A late "revoked" (after the timeout) is not an answer either; the socket ends `1011`, and the
/// next period's fresh lookup is what may still see the revoke.
#[tokio::test(start_paused = true)]
async fn adv490_a_late_revoke_then_a_fast_revoke_is_4401_at_the_next_period() {
    let (r, mut c, l) = one().await;
    r.store.plan(&[Step::DelayRevoked(6 * S), Step::Revoked]);
    let end = c.watch_until(l + 200 * S).await;
    assert_eq!(end, End::Closed(4401, l + 60 * S));
}

// ---- the count reset and 4401 versus 1011 ------------------------------------------------------

/// F, F, success, F, F: never three in a row, so the socket stays open; the sixth failure in
/// `F, F, S, F, F, F` closes `1011` at the sixth tick.
#[tokio::test(start_paused = true)]
async fn adv490_a_success_resets_the_count_and_the_next_run_of_three_closes() {
    let (r, mut c, l) = one().await;
    r.store.plan(&[
        Step::Fail,
        Step::Fail,
        Step::Records,
        Step::Fail,
        Step::Fail,
    ]);
    assert_eq!(c.watch_until(l + 170 * S).await, End::Open);
    r.store.plan(&[Step::Fail]);
    assert_eq!(
        c.watch_until(l + 400 * S).await,
        End::Closed(1011, l + 180 * S)
    );
}

/// Two failed periods and a definite revoke at the third: `4401`, not `1011`.
#[tokio::test(start_paused = true)]
async fn adv490_a_revoke_at_the_third_period_is_4401_not_1011() {
    let (r, mut c, l) = one().await;
    r.store.plan(&[Step::Fail, Step::Hang, Step::Revoked]);
    // Period 2's lookup hangs until released at L + 70 (after its wait was abandoned), so the
    // third period starts a fresh lookup that answers "revoked".
    let release = {
        let store = r.store.clone();
        async move {
            tokio::time::sleep_until(l + 70 * S).await;
            store.release_all();
        }
    };
    let (end, ()) = tokio::join!(c.watch_until(l + 200 * S), release);
    assert_eq!(end, End::Closed(4401, l + 90 * S));
}

/// A revoke while the previous period's lookup is still out (skipped period) is only seen once a
/// lookup runs again; here the store never answers, so the socket ends `1011` at `L + 90`, never
/// `4401` (a timeout is not an answer).
#[tokio::test(start_paused = true)]
async fn adv490_a_revoke_behind_a_hung_lookup_is_1011() {
    let (r, mut c, l) = one().await;
    r.store.set_default(Step::Hang);
    r.store.revoke(&r.ids[0]);
    assert_eq!(
        c.watch_until(l + 200 * S).await,
        End::Closed(1011, l + 90 * S)
    );
    r.store.release_all();
}

/// A panicking lookup is a failed period, not a crash and not a revoke.
#[tokio::test(start_paused = true)]
async fn adv490_a_panicking_lookup_is_a_failed_period() {
    let (r, mut c, l) = one().await;
    r.store.set_default(Step::Panic);
    assert_eq!(
        c.watch_until(l + 200 * S).await,
        End::Closed(1011, l + 90 * S)
    );
    // The server still serves: a fresh socket opens once the store is healthy again.
    r.store.set_default(Step::Records);
    let (_c2, _) = Client::open(&r, &r.bearers[0]).await;
}

// ---- odd open offsets -----------------------------------------------------------------------

/// The ticks are per socket, from the socket's own open: a socket opened at an odd offset is
/// revoked 30 s after its own open, not on a global grid.
#[tokio::test(start_paused = true)]
async fn adv490_ticks_are_relative_to_each_sockets_own_open() {
    let r = rig(8, 4, 2);
    let (mut a, la) = Client::open(&r, &r.bearers[0]).await;
    tokio::time::sleep(Duration::from_millis(7_300)).await;
    let (mut b, lb) = Client::open(&r, &r.bearers[1]).await;
    r.store.revoke(&r.ids[0]);
    r.store.revoke(&r.ids[1]);
    let (ea, eb) = tokio::join!(a.watch_until(la + 100 * S), b.watch_until(lb + 100 * S));
    assert_eq!(ea, End::Closed(4401, la + 30 * S));
    assert_eq!(eb, End::Closed(4401, lb + 30 * S));
}

// ---- the socket ends during a lookup --------------------------------------------------------

/// The client goes away while a lookup hangs: the re-validation stops (no new lookups however
/// long we wait), and the one abandoned lookup returns once released.
#[tokio::test(start_paused = true)]
async fn adv490_a_client_gone_during_a_lookup_stops_the_revalidation() {
    let (r, c, l) = one().await;
    r.store.set_default(Step::Hang);
    tokio::time::sleep_until(l + 31 * S).await;
    assert_eq!(r.store.calls(), 2);
    drop(c);
    tokio::time::sleep(600 * S).await;
    assert_eq!(
        r.store.calls(),
        2,
        "a lookup started for a socket that is gone"
    );
    assert_eq!(r.store.outstanding(), 1);
    r.store.release_all();
    settle().await;
    assert_eq!(r.store.outstanding(), 0);
}

/// Shutdown while a lookup hangs: `1001`, not `1011` or `4401`, and no more lookups.
#[tokio::test(start_paused = true)]
async fn adv490_shutdown_during_a_hung_lookup_is_1001() {
    let (r, mut c, l) = one().await;
    r.store.set_default(Step::Hang);
    assert_eq!(c.watch_until(l + 62 * S).await, End::Open);
    r.trigger.fire();
    let end = c.watch_until(l + 200 * S).await;
    assert!(matches!(end, End::Closed(1001, _)), "{end:?}");
    tokio::time::sleep(600 * S).await;
    assert_eq!(r.store.calls(), 2);
    r.store.release_all();
}

// ---- W1 with many sockets -------------------------------------------------------------------

/// 16 sockets opened at staggered odd offsets, then the store stalls: each closes `1011` inside
/// its own `L + 90` to `L + 95 s`, the outstanding lookups never exceed one per socket (16 here,
/// the store also sees no upgrade during the stall), nothing more is looked up after the closes,
/// and the count falls to 0 when the stall is released.
#[tokio::test(start_paused = true)]
async fn adv490_w1_sixteen_staggered_sockets_each_close_in_their_own_window() {
    let r = Arc::new(rig(16, 4, 4));
    let mut opened = Vec::new();
    for i in 0..16 {
        let (c, l) = Client::open(&r, &r.bearers[i % 4]).await;
        opened.push((c, l));
        tokio::time::sleep(Duration::from_millis(1_700)).await;
    }
    assert_eq!(r.store.calls(), 16);
    r.store.set_default(Step::Hang);
    let mut tasks = Vec::new();
    for (mut c, l) in opened {
        tasks.push(tokio::spawn(async move {
            (c.watch_until(l + 300 * S).await, l)
        }));
    }
    for t in tasks {
        let (end, l) = t.await.unwrap();
        let End::Closed(code, at) = end else {
            panic!("{end:?}")
        };
        assert_eq!(code, 1011);
        assert!(at >= l + 90 * S && at <= l + 95 * S, "at L + {:?}", at - l);
    }
    assert!(r.store.peak() <= 16, "peak {}", r.store.peak());
    let calls = r.store.calls();
    assert!(calls <= 32, "calls {calls}");
    tokio::time::sleep(600 * S).await;
    assert_eq!(r.store.calls(), calls, "lookups after every socket closed");
    r.store.release_all();
    settle().await;
    assert_eq!(r.store.outstanding(), 0);
}
