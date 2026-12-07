//! Adversary tests for the live WebSocket's credential re-validation (#522, ADR 0008 section 6)
//! over the public API only: `router` + `with_live` (the production wiring of the checker and
//! `LookupStart`), served by `axum::serve` over in-memory pipes on tokio's paused clock, with a
//! hand-written RFC 6455 client that answers pings. The token store is scripted per lookup.
//! Synthetic data only.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wardenlens_api::token::Token;
use wardenlens_api::{LiveSettings, ShutdownSignal, with_live};
use wardenlens_core::live::{LiveFragment, LiveItem, LiveLimits};
use wardenlens_core::storage::MemorySegmentFiles;
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

use super::common;
use super::support::{Dir, Hub, INIT, NoStatus, NoStorage, limits};

const WS: &str = "/api/v1/cameras/cam-a/live/ws";
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const OP_TEXT: u8 = 1;
const OP_BIN: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;
const HOUR: Duration = Duration::from_secs(3600);
const S: Duration = Duration::from_secs(1);

// ---- a scripted token store ---------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Step {
    /// Answers from the records.
    Records,
    Fail,
    Busy,
    Panic,
}

#[derive(Default)]
struct Inner {
    records: Mutex<HashMap<String, TokenRecord>>,
    plan: Mutex<HashMap<String, VecDeque<Step>>>,
    calls: Mutex<HashMap<String, Vec<Instant>>>,
    total: AtomicUsize,
}

#[derive(Clone, Default)]
struct Store(Arc<Inner>);

impl Store {
    fn add(&self) -> (String, String) {
        let token = Token::generate().unwrap();
        let id = token.id().as_str().to_owned();
        self.0.records.lock().unwrap().insert(
            id.clone(),
            TokenRecord {
                digest: token.secret().digest(),
                revoked: false,
                role: Role::Viewer,
            },
        );
        (id, format!("Bearer {}", token.expose()))
    }
    fn plan(&self, id: &str, steps: &[Step]) {
        self.0
            .plan
            .lock()
            .unwrap()
            .entry(id.to_owned())
            .or_default()
            .extend(steps.iter().copied());
    }
    fn revoke(&self, id: &str) {
        self.0.records.lock().unwrap().get_mut(id).unwrap().revoked = true;
    }
    fn calls(&self, id: &str) -> Vec<Instant> {
        self.0
            .calls
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default()
    }
}

impl TokenStore for Store {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let inner = Arc::clone(&self.0);
        let id = id.as_str().to_owned();
        inner.total.fetch_add(1, Ordering::SeqCst);
        inner
            .calls
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_default()
            .push(Instant::now());
        let step = inner
            .plan
            .lock()
            .unwrap()
            .get_mut(&id)
            .and_then(VecDeque::pop_front)
            .unwrap_or(Step::Records);
        async move {
            match step {
                Step::Records => Ok(inner.records.lock().unwrap().get(&id).cloned()),
                Step::Fail => Err(TokenStoreError::Failed),
                Step::Busy => Err(TokenStoreError::Unavailable),
                Step::Panic => panic!("synthetic lookup panic"),
            }
        }
    }
}

// ---- the server ---------------------------------------------------------------------------------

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

struct Served {
    store: Store,
    hub: Hub,
    pipes: mpsc::UnboundedSender<DuplexStream>,
}

fn served(limits: LiveLimits) -> Served {
    let store = Store::default();
    let app = wardenlens_api::router(
        Arc::new(store.clone()),
        Dir {
            delay: Duration::ZERO,
        },
        NoStatus,
        NoStorage,
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    let hub = Hub::default();
    let settings = LiveSettings::new(hub.clone(), limits, ShutdownSignal::never());
    let app: Router = with_live(app, settings);
    let (pipes, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        axum::serve(Pipes(rx), app).await.unwrap();
    });
    Served { store, hub, pipes }
}

// ---- a hand-written client ----------------------------------------------------------------------

fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![0x80 | opcode];
    let len = payload.len();
    assert!(len < 126);
    f.push(0x80 | u8::try_from(len).unwrap());
    let mask = [0x12, 0x34, 0x56, 0x78];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

struct Client {
    io: DuplexStream,
    buf: Vec<u8>,
}

impl Client {
    /// Upgrades over a pipe of `pipe` bytes; returns the client and the status.
    async fn open(s: &Served, bearer: &str, pipe: usize) -> (Self, u16) {
        let (mut io, server) = tokio::io::duplex(pipe);
        s.pipes.send(server).unwrap();
        let req = format!(
            "GET {WS} HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\nAuthorization: {bearer}\r\nSec-WebSocket-Protocol: wardenlens.v1\r\n\r\n"
        );
        io.write_all(req.as_bytes()).await.unwrap();
        let mut c = Self {
            io,
            buf: Vec::new(),
        };
        loop {
            if let Some(end) = c.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = c.buf.drain(..end + 4).collect();
                let head = String::from_utf8(head).unwrap();
                let status = head.split(' ').nth(1).unwrap().parse().unwrap();
                return (c, status);
            }
            assert!(c.fill().await, "closed before a reply head");
        }
    }

    async fn fill(&mut self) -> bool {
        let mut chunk = vec![0_u8; 64 * 1024];
        match tokio::time::timeout(HOUR, self.io.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => {
                self.buf.extend_from_slice(&chunk[..n]);
                true
            }
            Ok(_) => false,
            Err(elapsed) => panic!("the server sent nothing for an hour: {elapsed}"),
        }
    }

    fn parse(&self) -> Option<(u8, Vec<u8>, usize)> {
        let b0 = *self.buf.first()?;
        let b1 = *self.buf.get(1)?;
        let (len, head) = match b1 & 0x7f {
            126 => (
                usize::from(u16::from_be_bytes([*self.buf.get(2)?, *self.buf.get(3)?])),
                4,
            ),
            127 => {
                let mut b = [0u8; 8];
                b.copy_from_slice(self.buf.get(2..10)?);
                (usize::try_from(u64::from_be_bytes(b)).unwrap(), 10)
            }
            n => (usize::from(n), 2),
        };
        let payload = self.buf.get(head..head + len)?.to_vec();
        Some((b0 & 0x0f, payload, head + len))
    }

    /// The next server frame that is not a ping (each ping is answered); `None` at EOF.
    async fn data(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            if let Some((op, payload, used)) = self.parse() {
                self.buf.drain(..used);
                if op == OP_PING {
                    let _ = self.io.write_all(&frame(OP_PONG, &payload)).await;
                    continue;
                }
                return Some((op, payload));
            }
            if !self.fill().await {
                return None;
            }
        }
    }

    async fn started(&mut self) {
        let Some((OP_TEXT, t)) = self.data().await else {
            panic!("expected init")
        };
        let v: Value = serde_json::from_slice(&t).unwrap();
        assert_eq!(v["type"], "init");
        assert_eq!(self.data().await, Some((OP_BIN, INIT.to_vec())));
    }

    /// Expects `end` `auth` then `4401`, and answers the close.
    async fn revoked(&mut self) {
        let got = self.data().await;
        let Some((OP_TEXT, t)) = got else {
            panic!("expected the end message, got {got:?}")
        };
        let v: Value = serde_json::from_slice(&t).unwrap();
        assert_eq!(v["reason"], "auth", "{v}");
        let got = self.data().await;
        let Some((OP_CLOSE, p)) = got else {
            panic!("expected the close, got {got:?}")
        };
        assert_eq!(u16::from_be_bytes([p[0], p[1]]), 4401);
        let _ = self.io.write_all(&frame(OP_CLOSE, &p[..2])).await;
    }

    /// Reads for `d`, answering pings; returns the data frames that arrived meanwhile.
    async fn idle(&mut self, d: Duration) -> Vec<(u8, Vec<u8>)> {
        let until = Instant::now() + d;
        let mut got = Vec::new();
        while let Ok(f) = tokio::time::timeout_at(until, self.data()).await {
            match f {
                Some(f) => got.push(f),
                None => break,
            }
        }
        got
    }

    async fn close_code(&mut self) -> Option<u16> {
        match self.data().await {
            Some((OP_CLOSE, p)) => {
                let _ = self.io.write_all(&frame(OP_CLOSE, &p[..2])).await;
                Some(u16::from_be_bytes([p[0], p[1]]))
            }
            None => None,
            other => panic!("expected a close, got {other:?}"),
        }
    }
}

async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

fn big(seq: u64, len: usize) -> LiveItem {
    LiveItem::Fragment(LiveFragment::new(
        seq,
        seq * 3000,
        3000,
        true,
        Bytes::from(vec![7u8; len]),
    ))
}

fn one_stream() -> LiveLimits {
    limits(|l| {
        l.idle_media_secs = 300;
        l.max_streams = 1;
        l.max_streams_per_principal = 1;
        l.remote_streams = 1;
        l.remote_streams_per_principal = 1;
    })
}

// ---- the attacks --------------------------------------------------------------------------------

/// Production wiring: a token revoked in the store mid-stream is `end` `auth` + `4401` at the
/// first period after the revoke (L + 30 s), and the only global slot is free again: another
/// principal can open a stream at once.
#[tokio::test(start_paused = true)]
async fn adv522_a_revoke_in_the_store_ends_the_socket_and_frees_the_only_slot() {
    let s = served(one_stream());
    let (a, bearer_a) = s.store.add();
    let (_b, bearer_b) = s.store.add();
    let t0 = Instant::now();
    let (mut c, status) = Client::open(&s, &bearer_a, 1 << 20).await;
    assert_eq!(status, 101);
    c.started().await;
    // Another principal is refused while the only slot is held.
    let (_c2, st) = Client::open(&s, &bearer_b, 1 << 20).await;
    assert_ne!(st, 101, "a second stream past max_streams = 1");
    assert_eq!(c.idle(Duration::from_secs(10)).await.len(), 0);
    s.store.revoke(&a);
    c.revoked().await;
    assert_eq!(Instant::now().duration_since(t0), Duration::from_secs(30));
    settle().await;
    assert_eq!(s.hub.open(), 0, "subscription held after the revoke");
    let (mut c3, st) = Client::open(&s, &bearer_b, 1 << 20).await;
    assert_eq!(st, 101, "the freed slot is not reusable");
    c3.started().await;
}

/// Revoking one principal ends only its socket: a second socket of another token keeps
/// streaming, and keeps getting fragments, well past several periods.
#[tokio::test(start_paused = true)]
async fn adv522_a_revoke_ends_only_the_revoked_credentials_socket() {
    let s = served(limits(|l| l.idle_media_secs = 300));
    let (a, bearer_a) = s.store.add();
    let (_b, bearer_b) = s.store.add();
    let (mut ca, st) = Client::open(&s, &bearer_a, 1 << 20).await;
    assert_eq!(st, 101);
    ca.started().await;
    let (mut cb, st) = Client::open(&s, &bearer_b, 1 << 20).await;
    assert_eq!(st, 101);
    cb.started().await;
    s.store.revoke(&a);
    let ((), during) = tokio::join!(ca.revoked(), cb.idle(Duration::from_secs(35)));
    assert_eq!(during.len(), 0, "{during:?}");
    // Socket b: alive for 5 more periods, a fragment each 20 s.
    for seq in 1..=8u64 {
        assert_eq!(cb.idle(Duration::from_secs(20)).await.len(), 0);
        s.hub.fragment(1, seq);
        let got = cb.data().await;
        assert!(
            matches!(&got, Some((OP_BIN, _))),
            "fragment {seq} on b: {got:?}"
        );
    }
    settle().await;
    assert_eq!(s.hub.open(), 1);
}

/// Minimality over time: ten minutes of a valid credential is exactly one lookup per period,
/// at L + 30 k s, beside the upgrade's own: never doubled, never drifting.
#[tokio::test(start_paused = true)]
async fn adv522_ten_minutes_valid_is_one_lookup_per_period_without_drift() {
    let s = served(limits(|l| l.idle_media_secs = 300));
    let (a, bearer) = s.store.add();
    let (mut c, st) = Client::open(&s, &bearer, 1 << 20).await;
    assert_eq!(st, 101);
    c.started().await;
    let calls = s.store.calls(&a);
    assert_eq!(calls.len(), 1, "the upgrade's own lookup");
    let l = calls[0];
    // Keep reading (answering pings) for 600 s.
    let stop = l + Duration::from_secs(600) + S;
    let mut seq = 0;
    while Instant::now() < stop {
        assert_eq!(c.idle(Duration::from_secs(7)).await.len(), 0);
        seq += 1;
        s.hub.fragment(0, seq);
        let got = c.data().await;
        assert!(matches!(&got, Some((OP_BIN, _))), "{got:?}");
    }
    let calls = s.store.calls(&a);
    let offsets: Vec<u64> = calls
        .iter()
        .map(|t| t.duration_since(l).as_secs())
        .collect();
    let want: Vec<u64> = (0..=20).map(|k| k * 30).collect();
    assert_eq!(offsets, want);
}

/// A revoke while the peer is not reading (a fragment larger than the pipe is stuck in its
/// send): the socket is dropped and everything released within `live.write_timeout_secs` of
/// that send, never later.
#[tokio::test(start_paused = true)]
async fn adv522_a_revoke_during_a_stuck_send_is_dropped_within_the_write_timeout() {
    for wt in [1u32, 5, 30] {
        let s = served(limits(|l| {
            l.idle_media_secs = 300;
            l.write_timeout_secs = wt;
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }));
        let (a, bearer) = s.store.add();
        let (_b, bearer_b) = s.store.add();
        let (mut c, st) = Client::open(&s, &bearer, 4096).await;
        assert_eq!(st, 101);
        c.started().await;
        // At 28 s the peer stops reading; a fragment that cannot fit the pipe is sent.
        tokio::time::sleep(Duration::from_secs(28)).await;
        s.store.revoke(&a);
        let sent = Instant::now();
        s.hub.push(0, big(1, 64 * 1024));
        let limit = Duration::from_secs(u64::from(wt));
        let deadline = sent + limit + Duration::from_millis(50);
        loop {
            settle().await;
            if s.hub.open() == 0 {
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "wt {wt}: still held {:?} after the stuck send began",
                Instant::now().duration_since(sent)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // The slot too: by the bound, with the stuck peer still connected.
        tokio::time::sleep_until(deadline).await;
        settle().await;
        let (_c2, st) = Client::open(&s, &bearer_b, 1 << 20).await;
        assert_eq!(st, 101, "wt {wt}: the slot outlived the bound");
        drop(c);
    }
}

/// Production verifier: three store failures of each kind in a row (an error, the store's own
/// deadline, a lookup that panics) are three failed periods: `1011` at L + 90 s, not `4401`,
/// and the slot is released. Two failures then a success leaves the socket open.
#[tokio::test(start_paused = true)]
async fn adv522_store_errors_busy_and_panics_count_as_failed_periods_through_the_router() {
    for (name, plan, closes) in [
        ("fail", vec![Step::Fail; 3], true),
        ("busy", vec![Step::Busy; 3], true),
        ("panic", vec![Step::Panic; 3], true),
        ("mixed", vec![Step::Busy, Step::Panic, Step::Fail], true),
        (
            "recover",
            vec![Step::Fail, Step::Busy, Step::Records],
            false,
        ),
    ] {
        let s = served(limits(|l| l.idle_media_secs = 300));
        let (a, bearer) = s.store.add();
        let (mut c, st) = Client::open(&s, &bearer, 1 << 20).await;
        assert_eq!(st, 101, "{name}");
        c.started().await;
        let l = s.store.calls(&a)[0];
        s.store.plan(&a, &plan);
        if closes {
            assert_eq!(c.close_code().await, Some(1011), "{name}");
            let at = Instant::now().duration_since(l);
            assert!(
                at >= Duration::from_secs(90) && at <= Duration::from_secs(95),
                "{name}: closed at {at:?}"
            );
            settle().await;
            assert_eq!(s.hub.open(), 0, "{name}: subscription held");
        } else {
            // Until L + 200 s, a fragment every 25 s arrives and nothing closes.
            for seq in 1..=8u64 {
                assert_eq!(c.idle(Duration::from_secs(25)).await.len(), 0, "{name}");
                s.hub.fragment(0, seq);
                let got = c.data().await;
                assert!(matches!(&got, Some((OP_BIN, _))), "{name} {seq}: {got:?}");
            }
        }
    }
}

/// A revoke right after the upgrade is found at the first period, L + 30 s from the upgrade's
/// own lookup in the production layer.
#[tokio::test(start_paused = true)]
async fn adv522_the_first_period_counts_from_the_lookup_start_through_the_router() {
    let s = served(limits(|l| l.idle_media_secs = 300));
    let (a, bearer) = s.store.add();
    // Revoked right after the upgrade: the end lands at the upgrade's own lookup + 30 s.
    let (mut c, st) = Client::open(&s, &bearer, 1 << 20).await;
    assert_eq!(st, 101);
    c.started().await;
    let l = s.store.calls(&a)[0];
    s.store.revoke(&a);
    c.revoked().await;
    assert_eq!(Instant::now().duration_since(l), Duration::from_secs(30));
}
