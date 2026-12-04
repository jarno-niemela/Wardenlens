//! Round-2 adversary tests for the event WebSocket (#300, ADR 0007 section 9), over the public API only:
//! `router` + `with_event_socket`, served by `axum::serve` over in-memory pipes with a paused
//! clock, and a hand-written RFC 6455 client. Synthetic data only.
#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]
mod common;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::future::Future;
use std::io;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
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

// ---- fake ports -----------------------------------------------------------------------------

#[derive(Default)]
struct Tokens(Mutex<HashMap<String, TokenRecord>>);

impl TokenStore for Tokens {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let out = self.0.lock().unwrap().get(id.as_str()).cloned();
        std::future::ready(Ok(out))
    }
}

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
struct Dir(Arc<Mutex<Vec<String>>>, Arc<AtomicBool>);

impl Dir {
    fn set(&self, ids: &[String]) {
        *self.0.lock().unwrap() = ids.to_vec();
    }
}

impl CameraDirectory for Dir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        if self.1.load(Ordering::SeqCst) {
            return std::future::ready(Err(DirectoryError));
        }
        let out = self.0.lock().unwrap().iter().map(|id| camera(id)).collect();
        std::future::ready(Ok(out))
    }
    fn get(
        &self,
        _id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

#[derive(Clone, Default)]
struct Link(Arc<Mutex<HashMap<String, LinkStatus>>>, Arc<AtomicBool>);

impl Link {
    fn set(&self, id: &str, state: LinkState, since: i64) {
        self.0.lock().unwrap().insert(
            id.to_owned(),
            LinkStatus {
                state,
                since: Timestamp::from_unix_millis(since),
                last_failure: None,
                attempts: 0,
            },
        );
    }
}

impl CameraStatus for Link {
    fn status(&self, id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        let out = self.0.lock().unwrap().get(id.as_str()).copied();
        let hang = self.1.load(Ordering::SeqCst);
        async move {
            if hang {
                std::future::pending::<()>().await;
            }
            out
        }
    }
}

fn storage(free: u64) -> StorageSnapshot {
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
    s.hot = TierStatus::new(min, volume(free), 1, None, None);
    s.archive = TierStatus::new(min, volume(900), 0, None, None);
    s.archive_condition = ArchiveCondition::Available;
    s.last_tick = Some(Timestamp::from_unix_millis(1));
    s
}

/// A storage port whose answer can be changed, or made to hang.
#[derive(Clone)]
struct Stor {
    snap: Arc<Mutex<StorageSnapshot>>,
    hang: Arc<AtomicBool>,
}

impl Stor {
    fn set_free(&self, free: u64) {
        *self.snap.lock().unwrap() = storage(free);
    }
}

impl StorageStatus for Stor {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        let snap = *self.snap.lock().unwrap();
        let hang = self.hang.load(Ordering::SeqCst);
        async move {
            if hang {
                std::future::pending::<()>().await;
            }
            Ok(snap)
        }
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }
}

// ---- the server -----------------------------------------------------------------------------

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
    dir: Dir,
    link: Link,
    stor: Stor,
    bearers: Vec<String>,
}

struct Opts {
    max: usize,
    per: usize,
    tokens: usize,
    cameras: Vec<String>,
    feed: Option<usize>,
}

fn opts(max: usize, per: usize, tokens: usize, cameras: &[&str]) -> Opts {
    Opts {
        max,
        per,
        tokens,
        cameras: cameras.iter().map(|s| (*s).to_owned()).collect(),
        feed: None,
    }
}

fn rig(o: &Opts) -> Rig {
    let registry = Tokens::default();
    let mut bearers = Vec::new();
    for _ in 0..o.tokens {
        let token = Token::generate().unwrap();
        registry.0.lock().unwrap().insert(
            token.id().as_str().to_owned(),
            TokenRecord {
                digest: token.secret().digest(),
                revoked: false,
                role: Role::Viewer,
            },
        );
        bearers.push(format!("Bearer {}", token.expose()));
    }
    let dir = Dir::default();
    let link = Link::default();
    dir.set(&o.cameras);
    for id in &o.cameras {
        link.set(id, LinkState::Streaming, 1_700_000_000_000);
    }
    let stor = Stor {
        snap: Arc::new(Mutex::new(storage(600))),
        hang: Arc::new(AtomicBool::new(false)),
    };
    let router = wardenlens_api::router(
        Arc::new(registry),
        dir.clone(),
        link.clone(),
        stor.clone(),
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    let (trigger, signal) = shutdown_channel();
    let mut settings = EventSocketSettings::new(o.max, o.per, signal, Arc::new(FixedClock));
    if let Some(cap) = o.feed {
        settings = settings.with_feed_capacity(cap);
    }
    let router = with_event_socket(router, settings);
    let (feed, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        axum::serve(Pipes(rx), router).await.unwrap();
    });
    Rig {
        feed,
        trigger,
        dir,
        link,
        stor,
        bearers,
    }
}

// ---- a hand-written WebSocket client --------------------------------------------------------

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const OP_CONT: u8 = 0;
const OP_TEXT: u8 = 1;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

#[derive(Debug)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

struct Client {
    io: DuplexStream,
    buf: Vec<u8>,
}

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

impl Client {
    /// Sends an upgrade request on a new pipe; does not read the reply.
    async fn send_request(rig: &Rig, pipe: usize, bearer: Option<&str>) -> Self {
        let (mut io, server) = tokio::io::duplex(pipe);
        rig.feed.send(server).unwrap();
        let mut req = format!(
            "GET /api/v1/events/ws HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n"
        );
        if let Some(b) = bearer {
            let _ = write!(req, "Authorization: {b}\r\n");
        }
        req.push_str("\r\n");
        io.write_all(req.as_bytes()).await.unwrap();
        Self {
            io,
            buf: Vec::new(),
        }
    }

    async fn request(rig: &Rig, pipe: usize, bearer: Option<&str>) -> (Self, Reply) {
        let mut c = Self::send_request(rig, pipe, bearer).await;
        let r = c.read_head().await;
        (c, r)
    }

    async fn read_head(&mut self) -> Reply {
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                let text = String::from_utf8(head).unwrap();
                let mut lines = text.split("\r\n");
                let status = lines
                    .next()
                    .unwrap()
                    .split(' ')
                    .nth(1)
                    .unwrap()
                    .parse()
                    .unwrap();
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(": "))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect();
                let mut reply = Reply {
                    status,
                    headers,
                    body: String::new(),
                };
                if status != 101 {
                    let len: usize = reply
                        .header("content-length")
                        .map_or(0, |v| v.parse().unwrap());
                    while self.buf.len() < len {
                        assert!(self.fill().await, "body cut short");
                    }
                    reply.body = String::from_utf8(self.buf.drain(..len).collect()).unwrap();
                }
                return reply;
            }
            assert!(self.fill().await, "the server closed before a reply head");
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

    async fn open(rig: &Rig, bearer: &str) -> Self {
        let (c, reply) = Self::request(rig, 64 * 1024, Some(bearer)).await;
        assert_eq!(reply.status, 101, "{reply:?}");
        c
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

    async fn json(&mut self) -> Value {
        match self.frame().await {
            Some((OP_TEXT, p)) => serde_json::from_slice(&p).unwrap(),
            other => panic!("expected a text frame, got {other:?}"),
        }
    }

    async fn send(&mut self, bytes: &[u8]) {
        let _ = self.io.write_all(bytes).await;
    }

    /// Reads frames for up to `within`, answering pings; returns the close code if the server
    /// sent a close frame, `Some(0)` when the stream ended without one, `None` if it is open.
    async fn close_within(&mut self, within: Duration) -> Option<u16> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            match tokio::time::timeout_at(deadline, self.frame()).await {
                Err(_) => return None,
                Ok(None) => return Some(0),
                Ok(Some((OP_CLOSE, p))) => return Some(u16::from_be_bytes([p[0], p[1]])),
                Ok(Some((OP_PING, p))) => self.send(&frame(true, OP_PONG, &p)).await,
                Ok(Some(_)) => {}
            }
        }
    }
}

// ---- helpers ----------------------------------------------------------------------------------

/// Reads the connect sequence: `hello` and the snapshot (ends with `storage_alert`).
async fn connected(c: &mut Client) -> Vec<Value> {
    let hello = c.json().await;
    assert_eq!(hello["type"], "hello", "{hello}");
    let mut out = Vec::new();
    loop {
        let v = c.json().await;
        assert_eq!(v["snapshot"], true, "{v}");
        let done = v["type"] == "storage_alert";
        out.push(v);
        if done {
            return out;
        }
    }
}

/// The next text message within `within`, answering pings; `None` if nothing arrived.
async fn next_json(c: &mut Client, within: Duration) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        match tokio::time::timeout_at(deadline, c.frame()).await {
            Err(_) | Ok(None) => return None,
            Ok(Some((OP_PING, p))) => c.send(&frame(true, OP_PONG, &p)).await,
            Ok(Some((OP_TEXT, p))) => return Some(serde_json::from_slice(&p).unwrap()),
            Ok(Some(other)) => panic!("unexpected frame {other:?}"),
        }
    }
}

async fn close_from_client(c: &mut Client) {
    c.send(&frame(true, OP_CLOSE, &1000_u16.to_be_bytes()))
        .await;
    while c.frame().await.is_some() {}
}

// ---- poller lifecycle -------------------------------------------------------------------------

/// The poller stops when the last socket leaves; the next socket must restart it, or that socket
/// gets its snapshot and then never another change.
#[tokio::test(start_paused = true)]
async fn after_every_socket_left_a_new_socket_still_gets_live_changes() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    for round in 0..3_i64 {
        let mut c = Client::open(&r, &r.bearers[0]).await;
        connected(&mut c).await;
        let state = if round % 2 == 0 {
            LinkState::Backoff
        } else {
            LinkState::Streaming
        };
        r.link.set("cam-a", state, 10 + round);
        let v = next_json(&mut c, Duration::from_secs(5))
            .await
            .unwrap_or_else(|| panic!("round {round}: no live change after a reconnect"));
        assert_eq!(v["type"], "camera_health", "{v}");
        assert_eq!(v["snapshot"], false, "{v}");
        close_from_client(&mut c).await;
        drop(c);
        // Long enough for the poller to see nobody subscribed and stop.
        tokio::time::sleep(Duration::from_secs(5)).await;
        // A change while nobody listens; the next socket's snapshot must show it.
        r.link.set("cam-a", LinkState::Connecting, 100 + round);
        let mut c = Client::open(&r, &r.bearers[0]).await;
        let snap = connected(&mut c).await;
        assert_eq!(snap[0]["state"], "connecting", "round {round}: {snap:?}");
        close_from_client(&mut c).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// A camera port that hangs must not silence `storage_alert` (each port has its own bound).
#[tokio::test(start_paused = true)]
async fn a_hung_camera_status_does_not_silence_live_storage_alerts() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    let mut c = Client::open(&r, &r.bearers[0]).await;
    connected(&mut c).await;
    r.link.1.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    r.stor.set_free(100);
    let v = next_json(&mut c, Duration::from_secs(10))
        .await
        .expect("no storage_alert while the camera port hangs");
    assert_eq!(v["type"], "storage_alert", "{v}");
    assert_eq!(v["hot"]["below_floor"], true, "{v}");
    // And a new socket still connects (within the connect bound) with the last camera state.
    let mut d = Client::open(&r, &r.bearers[0]).await;
    let snap = tokio::time::timeout(Duration::from_secs(10), connected(&mut d))
        .await
        .expect("the connect sequence never finished while the camera port hangs");
    assert_eq!(snap[0]["camera"], "cam-a", "{snap:?}");
    assert_eq!(snap[1]["hot"]["below_floor"], true, "{snap:?}");
}

/// A directory that fails now and then concludes nothing: no camera is ever pushed `removed`.
#[tokio::test(start_paused = true)]
async fn a_flaky_directory_never_reports_a_camera_removed() {
    let r = rig(&opts(4, 4, 1, &["cam-a", "cam-b"]));
    let mut c = Client::open(&r, &r.bearers[0]).await;
    connected(&mut c).await;
    for i in 0..10 {
        r.dir.1.store(i % 2 == 0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    r.dir.1.store(false, Ordering::SeqCst);
    if let Some(v) = next_json(&mut c, Duration::from_secs(3)).await {
        panic!("a message for a flaky directory: {v}");
    }
}

// ---- stuck peers and slots --------------------------------------------------------------------

/// A peer that completes the upgrade and never reads a byte: the connect sequence's send times
/// out (5 s) and the socket ends, so its slot comes back (cap 1).
#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_after_the_101_frees_its_slot() {
    let r = rig(&opts(1, 1, 1, &["cam-a", "cam-b", "cam-c"]));
    let (stuck, reply) = Client::request(&r, 64, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101);
    tokio::time::sleep(Duration::from_secs(9)).await;
    let (_c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    assert_eq!(
        reply.status, 101,
        "the stuck socket still holds the slot: {reply:?}"
    );
    drop(stuck);
}

/// Shutdown with a peer that never reads: the close frame cannot be written, so the socket is
/// dropped within the send bound and its slot comes back.
#[tokio::test(start_paused = true)]
async fn shutdown_with_a_peer_that_never_reads_frees_the_slot_within_the_send_bound() {
    let r = rig(&opts(1, 1, 1, &["cam-a", "cam-b", "cam-c"]));
    let (stuck, reply) = Client::request(&r, 64, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101);
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.trigger.fire();
    tokio::time::sleep(Duration::from_secs(6)).await;
    let (mut c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    assert_eq!(
        reply.status, 101,
        "the stuck socket outlived shutdown: {reply:?}"
    );
    assert_eq!(c.close_within(Duration::from_secs(5)).await, Some(1001));
    drop(stuck);
}

/// One stuck socket does not delay the others: a change reaches a reading socket within a poll
/// or two, not after the stuck one's 5 s send bound.
#[tokio::test(start_paused = true)]
async fn a_stuck_socket_does_not_delay_a_reading_one() {
    let r = rig(&opts(4, 4, 2, &["cam-a"]));
    let mut fast = Client::open(&r, &r.bearers[0]).await;
    connected(&mut fast).await;
    let (stuck, reply) = Client::request(&r, 64, Some(&r.bearers[1])).await;
    assert_eq!(reply.status, 101);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = tokio::time::Instant::now();
    r.link.set("cam-a", LinkState::Backoff, 5);
    let v = next_json(&mut fast, Duration::from_secs(10)).await.unwrap();
    assert_eq!(v["state"], "backoff");
    assert!(t.elapsed() <= Duration::from_secs(2), "{:?}", t.elapsed());
    drop(stuck);
}

/// The per-principal share comes back after a close, every time (no slow leak).
#[tokio::test(start_paused = true)]
async fn the_per_principal_share_comes_back_after_each_close() {
    let r = rig(&opts(4, 1, 2, &["cam-a"]));
    for _ in 0..10 {
        let mut c = Client::open(&r, &r.bearers[0]).await;
        connected(&mut c).await;
        let (_x, reply) = Client::request(&r, 4096, Some(&r.bearers[0])).await;
        assert_eq!(reply.status, 429, "{reply:?}");
        close_from_client(&mut c).await;
        drop(c);
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    // Another principal was never affected.
    let mut c = Client::open(&r, &r.bearers[1]).await;
    connected(&mut c).await;
}

// ---- inbound during the connect sequence ------------------------------------------------------

/// A data frame sent right after the upgrade, before the connect sequence finishes: the server
/// still sends the sequence and then closes 1008.
#[tokio::test(start_paused = true)]
async fn a_data_frame_during_the_connect_sequence_closes_1008() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    r.stor.hang.store(true, Ordering::SeqCst);
    let mut c = Client::open(&r, &r.bearers[0]).await;
    c.send(&frame(true, OP_TEXT, b"hi")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    r.stor.hang.store(false, Ordering::SeqCst);
    assert_eq!(c.close_within(Duration::from_secs(20)).await, Some(1008));
}

// ---- lag ---------------------------------------------------------------------------------------

/// Lag again and again (feed capacity 1): every overrun gives `resync` and a snapshot, the socket
/// stays open, and the view after the last resync equals a fresh client's.
#[tokio::test(start_paused = true)]
async fn repeated_lag_keeps_resyncing_and_never_closes() {
    let ids: Vec<String> = (0..4).map(|i| format!("cam-{i}")).collect();
    let r = rig(&Opts {
        max: 16,
        per: 16,
        tokens: 1,
        cameras: ids.clone(),
        feed: Some(1),
    });
    let mut c = Client::open(&r, &r.bearers[0]).await;
    connected(&mut c).await;
    let states = [
        LinkState::Backoff,
        LinkState::Connecting,
        LinkState::Streaming,
    ];
    let mut resyncs = 0;
    for (round, state) in states.iter().cycle().take(6).enumerate() {
        for id in &ids {
            r.link.set(id, *state, i64::try_from(round).unwrap());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut seen_state = None;
        while let Some(v) = next_json(&mut c, Duration::from_millis(500)).await {
            if v["type"] == "resync" {
                resyncs += 1;
                seen_state = None;
                continue;
            }
            if v["type"] == "camera_health" {
                seen_state = Some(v["state"].clone());
            }
        }
        let want = match state {
            LinkState::Backoff => "backoff",
            LinkState::Connecting => "connecting",
            _ => "streaming",
        };
        assert_eq!(seen_state, Some(Value::from(want)), "round {round}");
    }
    assert!(resyncs >= 6, "{resyncs} resyncs");
}

/// `hello` is the first frame, with a 16-hex epoch that is the same for every socket of the
/// router and the configured clock's time.
#[tokio::test(start_paused = true)]
async fn hello_carries_one_epoch_per_router_and_the_clock() {
    let r = rig(&opts(4, 4, 1, &[]));
    let mut epochs = Vec::new();
    for _ in 0..3 {
        let mut c = Client::open(&r, &r.bearers[0]).await;
        let h = c.json().await;
        assert_eq!(h["type"], "hello");
        assert_eq!(h["v"], 1);
        assert_eq!(h["server_time"], 1_700_000_000_000_i64);
        let e = h["epoch"].as_str().unwrap().to_owned();
        assert_eq!(e.len(), 16);
        assert!(
            e.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(h.as_object().unwrap().len(), 4, "{h}");
        epochs.push(e);
    }
    assert!(epochs.windows(2).all(|w| w[0] == w[1]), "{epochs:?}");
    let other = rig(&opts(4, 4, 1, &[]));
    let mut c = Client::open(&other, &other.bearers[0]).await;
    assert_ne!(c.json().await["epoch"].as_str().unwrap(), epochs[0]);
}

/// The fragment residual is bounded at 125 bytes (ADR 0007 section 9): fragments that never
/// finish but add up past the ceiling must still close 1009, not be held.
#[tokio::test(start_paused = true)]
async fn unfinished_fragments_past_the_ceiling_close_1009() {
    for (first, per) in [(OP_TEXT, 1_usize), (2, 60)] {
        let r = rig(&opts(4, 4, 1, &["cam-a"]));
        let mut c = Client::open(&r, &r.bearers[0]).await;
        connected(&mut c).await;
        c.send(&frame(false, first, &vec![b'a'; per])).await;
        let mut sent = per;
        while sent <= 126 {
            c.send(&frame(false, OP_CONT, &vec![b'a'; per])).await;
            sent += per;
        }
        assert_eq!(
            c.close_within(Duration::from_secs(5)).await,
            Some(1009),
            "{sent} bytes of an unfinished message (opcode {first})"
        );
    }
}
