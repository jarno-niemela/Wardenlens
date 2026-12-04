//! Adversary round 2 (#490): the re-validation reads through `find_authenticated` (the
//! authenticated share), the upgrade and every request through `find` (the pre-auth share), and
//! no unauthenticated path reaches `find_authenticated`. Public API only, paused clock, in-memory
//! pipes, synthetic tokens.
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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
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

// ---- a store whose two shares are told apart ---------------------------------------------------

#[derive(Default)]
struct Inner {
    records: Mutex<HashMap<String, TokenRecord>>,
    /// `find` (the pre-auth share) answers `Unavailable` once this is set: a pre-auth flood.
    preauth_starved: AtomicBool,
    /// `find_authenticated` answers "revoked" once this is set.
    revoked: AtomicBool,
    finds: AtomicUsize,
    authenticated_finds: AtomicUsize,
}

#[derive(Clone, Default)]
struct Store(Arc<Inner>);

impl Store {
    fn finds(&self) -> usize {
        self.0.finds.load(Ordering::SeqCst)
    }
    fn authenticated_finds(&self) -> usize {
        self.0.authenticated_finds.load(Ordering::SeqCst)
    }
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the adversary's regression test is kept as written"
    )]
    fn lookup(&self, id: &TokenId) -> Option<TokenRecord> {
        self.0.records.lock().unwrap().get(id.as_str()).cloned()
    }
}

impl TokenStore for Store {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        self.0.finds.fetch_add(1, Ordering::SeqCst);
        std::future::ready(if self.0.preauth_starved.load(Ordering::SeqCst) {
            Err(TokenStoreError::Unavailable)
        } else {
            Ok(self.lookup(id))
        })
    }

    fn find_authenticated(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        self.0.authenticated_finds.fetch_add(1, Ordering::SeqCst);
        let revoked = self.0.revoked.load(Ordering::SeqCst);
        std::future::ready(Ok(self.lookup(id).map(|mut r| {
            r.revoked |= revoked;
            r
        })))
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
    _trigger: ShutdownTrigger,
    store: Store,
    bearers: Vec<String>,
    _ids: Vec<String>,
}

fn rig(max: usize, per: usize, tokens: usize) -> Rig {
    let store = Store::default();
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
        _trigger: trigger,
        store,
        bearers,
        _ids: ids,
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

/// A plain request with this `Authorization` (or none); returns the status code.
async fn request(rig: &Rig, method: &str, path: &str, auth: Option<&str>, upgrade: bool) -> u16 {
    let (mut io, server) = tokio::io::duplex(64 * 1024);
    rig.feed.send(server).unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n");
    if upgrade {
        let _ = write!(
            req,
            "Upgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n"
        );
        req = req.replace("Connection: close", "Connection: Upgrade");
    }
    if let Some(a) = auth {
        let _ = write!(req, "Authorization: {a}\r\n");
    }
    req.push_str("\r\n");
    io.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    loop {
        if let Some(end) = buf.windows(2).position(|w| w == b"\r\n") {
            let line = String::from_utf8_lossy(&buf[..end]).into_owned();
            return line.split(' ').nth(1).unwrap().parse().unwrap();
        }
        let mut chunk = [0_u8; 1024];
        let n = tokio::time::timeout(HOUR, io.read(&mut chunk))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0, "closed before a status line");
        buf.extend_from_slice(&chunk[..n]);
    }
}

/// R1 end to end: the upgrade authenticates through `find` (pre-auth), and every later period
/// re-validates through `find_authenticated` only; with the pre-auth share starved for good
/// right after the upgrade (a flood holding the 12), the socket stays open for ten periods.
#[tokio::test(start_paused = true)]
async fn adv490r2_revalidation_never_uses_the_preauth_share_and_survives_its_starvation() {
    let r = rig(8, 4, 1);
    let (mut c, l) = Client::open(&r, &r.bearers[0]).await;
    assert_eq!((r.store.finds(), r.store.authenticated_finds()), (1, 0));
    r.store.0.preauth_starved.store(true, Ordering::SeqCst);
    assert_eq!(c.watch_until(l + 301 * S).await, End::Open);
    assert_eq!(
        r.store.finds(),
        1,
        "a re-validation used the pre-auth share"
    );
    assert_eq!(r.store.authenticated_finds(), 10, "one lookup per period");
    // A new upgrade is refused meanwhile: the flood does reach the pre-auth path.
    assert_eq!(
        request(&r, "GET", "/api/v1/events/ws", Some(&r.bearers[0]), true).await,
        503
    );
}

/// No request that has not authenticated reaches `find_authenticated`: unknown, malformed,
/// revoked-looking and absent credentials, on REST and on the upgrade, with and without the
/// upgrade headers, and the request path of an authenticated REST call too (it is not a
/// re-validation). Only the open socket's ticks do.
#[tokio::test(start_paused = true)]
async fn adv490r2_no_request_path_reaches_the_authenticated_lookup() {
    let r = rig(8, 4, 1);
    let unknown = Token::generate().unwrap();
    let unknown = format!("Bearer {}", unknown.expose());
    let bad_secret = {
        // A known id with a wrong secret.
        let known = &r.bearers[0];
        let mut s = known.clone();
        let last = s.pop().unwrap();
        s.push(if last == 'A' { 'B' } else { 'A' });
        s
    };
    let auths: [Option<&str>; 6] = [
        None,
        Some("Bearer "),
        Some("Bearer not-a-token"),
        Some(&unknown),
        Some(&bad_secret),
        Some("Basic dXNlcjpwYXNz"),
    ];
    for auth in auths {
        for (path, up) in [
            ("/api/v1/events/ws", true),
            ("/api/v1/events/ws", false),
            ("/api/v1/cameras", false),
            ("/api/v1/nope", false),
        ] {
            let status = request(&r, "GET", path, auth, up).await;
            assert!(matches!(status, 401 | 404), "{auth:?} {path}: {status}");
        }
    }
    // An authenticated REST call is a request-path lookup, not a re-validation.
    assert_eq!(
        request(&r, "GET", "/api/v1/cameras", Some(&r.bearers[0]), false).await,
        200
    );
    assert_eq!(r.store.authenticated_finds(), 0);
    // Only an open socket's period does.
    let (mut c, l) = Client::open(&r, &r.bearers[0]).await;
    assert_eq!(c.watch_until(l + 31 * S).await, End::Open);
    assert_eq!(r.store.authenticated_finds(), 1);
}

/// A revoke seen through the authenticated share closes `4401` at `L + 30 s`, also while the
/// pre-auth share is starved (the revoke must not wait for the flood to end).
#[tokio::test(start_paused = true)]
async fn adv490r2_a_revoke_is_4401_at_the_first_period_during_a_preauth_flood() {
    let r = rig(8, 4, 1);
    let (mut c, l) = Client::open(&r, &r.bearers[0]).await;
    r.store.0.preauth_starved.store(true, Ordering::SeqCst);
    r.store.0.revoked.store(true, Ordering::SeqCst);
    assert_eq!(
        c.watch_until(l + 200 * S).await,
        End::Closed(4401, l + 30 * S)
    );
}
