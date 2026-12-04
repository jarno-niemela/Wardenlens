//! Adversary tests for the event WebSocket (#300, ADR 0007 section 9), over the public API only:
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

use std::collections::{BTreeMap, HashMap};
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
use wardenlens_core::connection::FailureKind;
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
struct Dir(Arc<Mutex<Vec<String>>>);

impl Dir {
    fn set(&self, ids: &[String]) {
        *self.0.lock().unwrap() = ids.to_vec();
    }
}

impl CameraDirectory for Dir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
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
struct Link(Arc<Mutex<HashMap<String, LinkStatus>>>);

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
    fn unset(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }
}

impl CameraStatus for Link {
    fn status(&self, id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(self.0.lock().unwrap().get(id.as_str()).copied())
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

impl Client {
    /// Like `close_within` but never answers a ping: the peer is not alive.
    async fn close_unanswered_within(&mut self, within: Duration) -> Option<u16> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            match tokio::time::timeout_at(deadline, self.frame()).await {
                Err(_) => return None,
                Ok(None) => return Some(0),
                Ok(Some((OP_CLOSE, p))) => return Some(u16::from_be_bytes([p[0], p[1]])),
                Ok(Some(_)) => {}
            }
        }
    }
}

// ---- liveness -------------------------------------------------------------------------------

/// "No Pong within 10 s closes the socket": a pong the peer sent 7 s after the ping (3 s before
/// the deadline) must keep the socket open, even if the server happened to be busy writing a
/// change to a slow-reading peer while the pong arrived. The loop checks its ping timer before it
/// reads inbound frames (`biased`), so a pong that is waiting in the socket when the deadline
/// passes is never seen and the socket is closed `1001` "no pong".
#[tokio::test(start_paused = true)]
async fn a_pong_sent_within_the_window_keeps_the_socket_even_if_read_late() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    // A pipe smaller than one camera_health message: a send blocks until the client reads.
    let (mut c, reply) = Client::request(&r, 64, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101);
    assert_eq!(c.json().await["type"], "hello");
    assert_eq!(c.json().await["type"], "camera_health");
    assert_eq!(c.json().await["type"], "storage_alert");
    let t0 = tokio::time::Instant::now();
    // The ping at 20 s.
    assert_eq!(c.frame().await.map(|f| f.0), Some(OP_PING));
    assert_eq!(t0.elapsed(), Duration::from_secs(20));
    // A change at 25.2 s: the poller (1 s ticks) sends it at about 26 s and the send blocks.
    tokio::time::sleep_until(t0 + Duration::from_millis(25_200)).await;
    r.link.set("cam-a", LinkState::Backoff, 2);
    // The pong at 27 s: 7 s after the ping, well within the 10 s window.
    tokio::time::sleep_until(t0 + Duration::from_secs(27)).await;
    c.send(&frame(true, OP_PONG, b"")).await;
    // The client reads again at 30.5 s (the send has been pending 4.5 s, under the 5 s timeout).
    tokio::time::sleep_until(t0 + Duration::from_millis(30_500)).await;
    let v = c.json().await;
    assert_eq!(v["state"], "backoff");
    // The socket must still be open: the next thing is the ping at about 50 s, not a close.
    let next = tokio::time::timeout(Duration::from_secs(25), c.frame()).await;
    match next {
        Ok(Some((OP_PING, _))) => {}
        other => panic!(
            "a pong sent 7 s after the ping did not keep the socket: {other:?} at {:?}",
            t0.elapsed()
        ),
    }
}

// ---- inbound frames -------------------------------------------------------------------------

/// REWRITTEN in round 2 (was `an_unfinished_fragmented_text_message_closes_1008`). The library
/// does not hand the server the first fragment of a data message, only the finished message, so an
/// unfinished fragment (at most 125 bytes) is held, not closed on. ADR 0007 section 9 records this
/// as a bounded residual: the held fragment ends with the socket, which the pong rule ends when the
/// peer stops answering pings. While it answers, the socket stays open.
#[tokio::test(start_paused = true)]
async fn an_unfinished_fragmented_text_message_is_held_until_the_pong_rule_ends_the_socket() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    let mut c = Client::open(&r, &r.bearers[0]).await;
    for _ in 0..3 {
        c.json().await;
    }
    c.send(&frame(false, OP_TEXT, b"a")).await;
    // A peer that keeps answering pings keeps the socket (and the 125 bytes at most).
    assert_eq!(c.close_within(Duration::from_secs(120)).await, None);
    // One that stops answering is closed by the pong rule, not by the fragment.
    assert_eq!(
        c.close_unanswered_within(Duration::from_secs(60)).await,
        Some(1001)
    );
}

/// REWRITTEN in round 2, same residual, a non-final binary fragment.
#[tokio::test(start_paused = true)]
async fn an_unfinished_fragmented_binary_message_is_held_until_the_pong_rule_ends_the_socket() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    let mut c = Client::open(&r, &r.bearers[0]).await;
    for _ in 0..3 {
        c.json().await;
    }
    c.send(&frame(false, 2, &[0; 10])).await;
    assert_eq!(c.close_within(Duration::from_secs(120)).await, None);
    assert_eq!(
        c.close_unanswered_within(Duration::from_secs(60)).await,
        Some(1001)
    );
}

/// REWRITTEN in round 2 (was `a_text_frame_with_invalid_utf8_gets_a_close_frame`). Deviation 8,
/// ruled by the controller and recorded in ADR 0007 section 9: the library refuses invalid UTF-8
/// itself and sends no close frame, so the socket is dropped without one and its slot comes back.
#[tokio::test(start_paused = true)]
async fn a_text_frame_with_invalid_utf8_is_dropped_without_a_close_frame_and_frees_its_slot() {
    let r = rig(&opts(1, 1, 1, &["cam-a"]));
    let mut c = Client::open(&r, &r.bearers[0]).await;
    for _ in 0..3 {
        c.json().await;
    }
    c.send(&frame(true, OP_TEXT, &[0xff, 0xfe])).await;
    assert_eq!(
        c.close_within(Duration::from_secs(5)).await,
        Some(0),
        "a close frame answered invalid UTF-8"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    // The one slot is free again.
    let again = Client::open(&r, &r.bearers[0]).await;
    drop(again);
}

/// Fragments that are complete within the ceiling close 1008 (control row).
#[tokio::test(start_paused = true)]
async fn a_finished_fragmented_message_closes_1008() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    let mut c = Client::open(&r, &r.bearers[0]).await;
    for _ in 0..3 {
        c.json().await;
    }
    c.send(&frame(false, OP_TEXT, b"a")).await;
    c.send(&frame(true, OP_PING, b"p")).await;
    assert_eq!(c.frame().await, Some((OP_PONG, b"p".to_vec())));
    c.send(&frame(true, OP_CONT, b"b")).await;
    assert_eq!(c.close_within(Duration::from_secs(5)).await, Some(1008));
}

// ---- caps and slots -------------------------------------------------------------------------

/// Concurrent upgrades at the cap: all requests are on the wire before any reply is read. Exactly
/// `max` get `101`; the rest `503` with `Retry-After: 5` and a JSON error body; after the open
/// ones close, the same number can open again (no slot leaked by the refusals).
#[tokio::test(start_paused = true)]
async fn concurrent_upgrades_at_the_cap_open_exactly_max_and_refusals_leak_nothing() {
    let r = rig(&opts(4, 4, 7, &["cam-a"]));
    let mut pending = Vec::new();
    for b in &r.bearers {
        pending.push(Client::send_request(&r, 64 * 1024, Some(b)).await);
    }
    let mut open = Vec::new();
    let mut refused = 0;
    for mut c in pending {
        let reply = c.read_head().await;
        match reply.status {
            101 => open.push(c),
            503 => {
                refused += 1;
                assert_eq!(reply.header("retry-after"), Some("5"), "{reply:?}");
                let body: Value = serde_json::from_str(&reply.body).unwrap();
                assert!(body["error"].is_string(), "{reply:?}");
            }
            s => panic!("unexpected {s}: {reply:?}"),
        }
    }
    assert_eq!((open.len(), refused), (4, 3));
    // Close them all from the client side.
    for c in &mut open {
        c.send(&frame(true, OP_CLOSE, &1000_u16.to_be_bytes()))
            .await;
        while c.frame().await.is_some() {}
    }
    drop(open);
    tokio::time::sleep(Duration::from_secs(3)).await;
    for b in &r.bearers[..4] {
        let (_c, reply) = Client::request(&r, 64 * 1024, Some(b)).await;
        assert_eq!(reply.status, 101, "a slot leaked: {reply:?}");
    }
}

/// The per-principal cap is checked before the global one: with the principal at its share and
/// the service full, that principal gets `429`, another gets `503`.
#[tokio::test(start_paused = true)]
async fn per_principal_refusal_comes_before_the_global_one() {
    let r = rig(&opts(2, 2, 2, &[]));
    let _a = Client::open(&r, &r.bearers[0]).await;
    let _b = Client::open(&r, &r.bearers[0]).await;
    let (_c, reply) = Client::request(&r, 4096, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 429, "{reply:?}");
    assert_eq!(reply.header("retry-after"), Some("5"));
    let (_d, reply) = Client::request(&r, 4096, Some(&r.bearers[1])).await;
    assert_eq!(reply.status, 503, "{reply:?}");
    assert_eq!(reply.header("retry-after"), Some("5"));
}

/// A client that sends the upgrade and disappears before reading the `101`: its slot comes back.
#[tokio::test(start_paused = true)]
async fn a_client_gone_before_the_101_leaks_no_slot() {
    let r = rig(&opts(1, 1, 1, &["cam-a"]));
    let c = Client::send_request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    drop(c);
    tokio::time::sleep(Duration::from_secs(10)).await;
    let (_c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101, "{reply:?}");
}

/// A client that goes while the server is still in the connect sequence (a storage port that
/// hangs, so the connect poll waits its 2 s): its slot comes back.
#[tokio::test(start_paused = true)]
async fn a_client_gone_during_the_connect_sequence_leaks_no_slot() {
    let r = rig(&opts(1, 1, 1, &["cam-a"]));
    r.stor.hang.store(true, Ordering::SeqCst);
    let (c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101);
    drop(c);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let (_c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101, "{reply:?}");
}

// ---- shutdown -------------------------------------------------------------------------------

/// Shutdown while a socket is still in its connect sequence (the storage port hangs, so the
/// connect poll is waiting): the socket still ends with `1001`, and within the 5 s grace.
#[tokio::test(start_paused = true)]
async fn shutdown_during_the_connect_sequence_still_closes_1001() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    r.stor.hang.store(true, Ordering::SeqCst);
    let (mut c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    assert_eq!(reply.status, 101);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let fired = tokio::time::Instant::now();
    r.trigger.fire();
    let mut code = None;
    while let Some((op, p)) = c.frame().await {
        if op == OP_CLOSE {
            code = Some(u16::from_be_bytes([p[0], p[1]]));
            break;
        }
    }
    assert_eq!(code, Some(1001));
    assert!(
        fired.elapsed() < Duration::from_secs(5),
        "{:?}",
        fired.elapsed()
    );
}

/// A trigger fired before the upgrade arrives: the socket still opens and is closed `1001` at
/// once (sticky signal), never left running.
#[tokio::test(start_paused = true)]
async fn an_upgrade_after_shutdown_is_closed_1001() {
    let r = rig(&opts(4, 4, 1, &["cam-a"]));
    r.trigger.fire();
    let (mut c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0])).await;
    if reply.status == 101 {
        assert_eq!(c.close_within(Duration::from_secs(5)).await, Some(1001));
    }
}

// ---- the stream as a client sees it: a multi-tick oracle ------------------------------------

/// What a client knows: camera to (`state`, `error_kind`), and the storage thresholds.
#[derive(Debug, Default, Clone, PartialEq)]
struct View {
    cameras: BTreeMap<String, (String, Option<String>)>,
    hot_below: Option<Value>,
    archive_state: Option<Value>,
}

impl View {
    fn apply(&mut self, v: &Value) {
        match v["type"].as_str().unwrap() {
            "camera_health" => {
                let id = v["camera"].as_str().unwrap().to_owned();
                let state = v["state"].as_str().unwrap().to_owned();
                if state == "removed" {
                    self.cameras.remove(&id);
                } else {
                    let kind = v
                        .get("error_kind")
                        .and_then(|k| k.as_str())
                        .map(str::to_owned);
                    self.cameras.insert(id, (state, kind));
                }
            }
            "storage_alert" => {
                self.hot_below = Some(v["hot"]["below_floor"].clone());
                self.archive_state = Some(v["archive"]["state"].clone());
            }
            other => panic!("unexpected {other}"),
        }
    }
}

/// Reads everything the server has for the client now (answering pings) into `view`. (Round 2:
/// the seq checks are gone with the field; consistency is the view equalling a fresh snapshot.)
async fn drain(c: &mut Client, view: &mut View) {
    loop {
        match tokio::time::timeout(Duration::from_millis(300), c.frame()).await {
            Err(_) => return,
            Ok(None) => panic!("the socket ended"),
            Ok(Some((OP_PING, p))) => c.send(&frame(true, OP_PONG, &p)).await,
            Ok(Some((OP_TEXT, p))) => {
                let v: Value = serde_json::from_slice(&p).unwrap();
                assert_eq!(v["v"], 1);
                assert_eq!(v["snapshot"], false, "{v}");
                assert!(v.get("seq").is_none(), "a sequence number: {v}");
                view.apply(&v);
            }
            Ok(Some(other)) => panic!("unexpected frame {other:?}"),
        }
    }
}

/// Connects and returns the snapshot as a view.
async fn snapshot_of(r: &Rig, bearer: &str) -> (Client, View) {
    let mut c = Client::open(r, bearer).await;
    assert_eq!(c.json().await["type"], "hello");
    let mut view = View::default();
    loop {
        let v = c.json().await;
        assert_eq!(v["snapshot"], true, "{v}");
        assert!(v.get("seq").is_none(), "a sequence number: {v}");
        let done = v["type"] == "storage_alert";
        view.apply(&v);
        if done {
            break;
        }
    }
    (c, view)
}

/// Over many ticks of camera churn (state changes, degraded kinds, unsupervised, removals and
/// re-adds) and storage floor crossings, the state a connected client builds from its snapshot
/// plus the live messages equals the snapshot a fresh client gets.
#[tokio::test(start_paused = true)]
async fn a_long_running_client_converges_on_the_fresh_snapshot() {
    let ids: Vec<String> = (0..6).map(|i| format!("cam-{i}")).collect();
    let r = rig(&Opts {
        max: 16,
        per: 16,
        tokens: 1,
        cameras: ids.clone(),
        feed: None,
    });
    let bearer = r.bearers[0].clone();
    let (mut old, mut view) = snapshot_of(&r, &bearer).await;
    let mut present: Vec<bool> = vec![true; ids.len()];
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let kinds = [
        FailureKind::Timeout,
        FailureKind::Refused,
        FailureKind::Auth,
        FailureKind::Protocol,
        FailureKind::Other,
    ];
    for tick in 0..120_i64 {
        let n = usize::try_from(next() % 4).unwrap();
        for _ in 0..n {
            let i = usize::try_from(next() % 6).unwrap();
            let id = &ids[i];
            match next() % 8 {
                0 => r.link.set(id, LinkState::Streaming, tick),
                1 => r.link.set(id, LinkState::Connecting, tick),
                2 => r.link.set(id, LinkState::Backoff, tick),
                3 | 4 => {
                    let k = kinds[usize::try_from(next() % 5).unwrap()];
                    r.link.set(id, LinkState::Degraded(k), tick);
                }
                5 => r.link.unset(id),
                _ => {
                    present[i] = !present[i];
                    let listed: Vec<String> = ids
                        .iter()
                        .zip(&present)
                        .filter(|(_, p)| **p)
                        .map(|(id, _)| id.clone())
                        .collect();
                    r.dir.set(&listed);
                }
            }
        }
        if next() % 5 == 0 {
            r.stor.set_free(if next() % 2 == 0 { 100 } else { 600 });
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
        drain(&mut old, &mut view).await;
        if tick % 20 == 19 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            drain(&mut old, &mut view).await;
            let (fresh, fresh_view) = snapshot_of(&r, &bearer).await;
            assert_eq!(view, fresh_view, "tick {tick}: the client drifted");
            drop(fresh);
        }
    }
}

/// A lagging client (feed capacity 1) that resyncs: after the resync snapshot its view equals a
/// fresh client's. (Round 2: was `..._and_seqs_continue_past_the_snapshot`; the seq expectations
/// went with the field.)
#[tokio::test(start_paused = true)]
async fn after_a_resync_the_view_matches_a_fresh_clients() {
    let ids: Vec<String> = (0..3).map(|i| format!("cam-{i}")).collect();
    let r = rig(&Opts {
        max: 16,
        per: 16,
        tokens: 1,
        cameras: ids.clone(),
        feed: Some(1),
    });
    let bearer = r.bearers[0].clone();
    let (mut c, _) = snapshot_of(&r, &bearer).await;
    // Three changes in one poll: the feed of capacity 1 overruns the client.
    for id in &ids {
        r.link.set(id, LinkState::Backoff, 5);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut kinds = Vec::new();
    let mut view = View::default();
    let mut resynced = false;
    loop {
        let Ok(Some((op, p))) = tokio::time::timeout(Duration::from_millis(300), c.frame()).await
        else {
            break;
        };
        if op == OP_PING {
            c.send(&frame(true, OP_PONG, &p)).await;
            continue;
        }
        let v: Value = serde_json::from_slice(&p).unwrap();
        kinds.push(v["type"].as_str().unwrap().to_owned());
        if v["type"] == "resync" {
            resynced = true;
            view = View::default();
            continue;
        }
        if resynced {
            view.apply(&v);
        }
    }
    assert!(resynced, "no resync: {kinds:?}");
    let (_fresh, fresh_view) = snapshot_of(&r, &bearer).await;
    assert_eq!(view, fresh_view);
}
