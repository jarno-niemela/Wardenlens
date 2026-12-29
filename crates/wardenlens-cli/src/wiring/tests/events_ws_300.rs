//! The event WebSocket (#300, ADR 0007 section 9) through the real accept loop (`http::serve`:
//! hyper's upgradeable connection, the connection guard, the graceful shutdown), the real router
//! and the real settings function, over in-memory pipes with a paused clock. The ports are fakes;
//! the client is a hand-written RFC 6455 peer (the library's client half is not a dependency).
//!
//! Synthetic data only: documentation addresses, made-up camera ids and tokens.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io;
use std::sync::Mutex;

use axum::Router;
use serde_json::{Value, json};
use tokio::io::DuplexStream;
use wardenlens_core::camera::{
    CameraDirectory, CameraStatus, DirectoryError, LinkState, LinkStatus,
};
use wardenlens_core::connection::FailureKind;
use wardenlens_core::storage::{
    MinFreePercent, SegmentCursor, SegmentFiles, SegmentId, SegmentListError, SegmentLister,
    SegmentOpenError, SegmentPage, StorageSnapshot, StorageStatus, StorageStatusError, TierStatus,
    VolumeSpace, VolumeStatus,
};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;
use wardenlens_ingest::CancelToken;

use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const MINIMAL: &str = r#"
[api]
listen = "127.0.0.1:8080"
[storage]
hot_root = "/srv/wardenlens/hot"
archive_root = "/srv/wardenlens/archive"
[recording]
[database]
path = "/srv/wardenlens/state/index.db"
[secrets]
key_file = "/srv/wardenlens/state/secrets.key"
"#;

// ---- fake ports -----------------------------------------------------------------------------

#[derive(Default)]
struct Tokens(
    Mutex<HashMap<String, TokenRecord>>,
    /// While set the store fails (the re-validation of #490 sees a failed period).
    std::sync::atomic::AtomicBool,
);

impl TokenStore for Tokens {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        if self.1.load(std::sync::atomic::Ordering::SeqCst) {
            return std::future::ready(Err(TokenStoreError::Failed));
        }
        let out = self.0.lock().unwrap().get(id.as_str()).cloned();
        std::future::ready(Ok(out))
    }
}

#[derive(Clone, Default)]
struct Dir(Arc<Mutex<Vec<String>>>);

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
}

impl CameraStatus for Link {
    fn status(&self, id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(self.0.lock().unwrap().get(id.as_str()).copied())
    }
}

#[derive(Clone)]
struct Stor(Arc<Mutex<StorageSnapshot>>);

/// A storage snapshot whose hot tier has `free` of 1000 bytes free against a 25 % floor.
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
    s.archive_condition = wardenlens_core::storage::ArchiveCondition::Available;
    s.last_tick = Some(Timestamp::from_unix_millis(1));
    s
}

impl StorageStatus for Stor {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(*self.0.lock().unwrap()))
    }
}

struct NoSegments;

impl SegmentLister for NoSegments {
    fn list(
        &self,
        _camera: &CameraId,
        _from: Timestamp,
        _to: Timestamp,
        _limit: usize,
        _cursor: Option<&SegmentCursor>,
    ) -> impl Future<Output = Result<SegmentPage, SegmentListError>> + Send {
        std::future::ready(Ok(SegmentPage::new(Vec::new(), None)))
    }
}

impl SegmentFiles for NoSegments {
    type Handle = io::Cursor<Vec<u8>>;

    fn open_segment(
        &self,
        _id: SegmentId,
    ) -> Result<wardenlens_core::storage::OpenedSegment<Self::Handle>, SegmentOpenError> {
        Err(SegmentOpenError::NotFound)
    }
}

// ---- the server -----------------------------------------------------------------------------

struct Pipes(mpsc::UnboundedReceiver<DuplexStream>);

impl Accept for Pipes {
    type Stream = DuplexStream;

    async fn accept(&mut self) -> io::Result<DuplexStream> {
        match self.0.recv().await {
            Some(s) => Ok(s),
            None => std::future::pending().await,
        }
    }
}

pub(in crate::wiring) struct Rig {
    feed: mpsc::UnboundedSender<DuplexStream>,
    /// The HTTP server's stop token (what `run` cancels first at shutdown).
    stop: CancelToken,
    task: JoinHandle<()>,
    stats: ConnectionStats,
    link: Link,
    stor: Stor,
    /// `Bearer ...` values, one principal each.
    pub(in crate::wiring) bearers: Vec<String>,
    /// The token store the router authenticates with (and re-validates against).
    registry: Arc<Tokens>,
    /// The ids of the tokens, in the order of `bearers`.
    token_ids: Vec<String>,
}

fn limits(max_connections: usize, grace: Duration) -> HttpLimits {
    HttpLimits {
        max_connections,
        header_read_timeout: HOUR * 10,
        write_stall: HOUR * 10,
        h2_idle: HOUR * 10,
        asset_deadline: HOUR * 10,
        grace,
        http2: false,
    }
}

/// How the router gets the event socket's settings.
#[derive(Clone, Copy)]
enum Wiring {
    /// Not at all: every upgrade is refused.
    Unwired,
    /// As `run` wires it, from the config.
    Run,
    /// As `run` wires it, with the feed capacity lowered (a public setting) so a lag needs a handful
    /// of changes, not 4,096.
    Feed(usize),
}

/// A server with `tokens` distinct bearer principals, the event socket wired as `run` wires it
/// from `api_keys` (extra lines of the `[api]` table), `cameras` cameras and a healthy storage
/// snapshot.
fn rig(api_keys: &str, limits: HttpLimits, tokens: usize, cameras: &[&str], wired: Wiring) -> Rig {
    rig_with(api_keys, limits, tokens, cameras, |router, config, stop| {
        let settings = event_socket_settings(config, stop);
        match wired {
            Wiring::Unwired => router,
            Wiring::Run => wardenlens_api::with_event_socket(router, settings),
            Wiring::Feed(capacity) => {
                wardenlens_api::with_event_socket(router, settings.with_feed_capacity(capacity))
            }
        }
    })
}

/// One bearer, no camera, and the events of `ports`, as `run` wires them.
pub(in crate::wiring) fn rig_of_events(ports: events::Ports) -> Rig {
    let limits = limits(8, Duration::from_secs(1));
    rig_with("", limits, 1, &[], |router, config, stop| {
        let router = wardenlens_api::with_event_socket(router, event_socket_settings(config, stop));
        with_events(router, EventSettings::new(ports))
    })
}

fn rig_with(
    api_keys: &str,
    limits: HttpLimits,
    tokens: usize,
    cameras: &[&str],
    wire: impl FnOnce(Router, &Config, &CancelToken) -> Router,
) -> Rig {
    let config = Config::from_toml_str(&MINIMAL.replacen(
        "listen = \"127.0.0.1:8080\"\n",
        &format!("listen = \"127.0.0.1:8080\"\n{api_keys}\n"),
        1,
    ))
    .unwrap();
    let registry = Arc::new(Tokens::default());
    let mut bearers = Vec::new();
    let mut token_ids = Vec::new();
    for _ in 0..tokens {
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
        token_ids.push(token.id().as_str().to_owned());
    }
    let dir = Dir::default();
    let link = Link::default();
    for id in cameras {
        dir.0.lock().unwrap().push((*id).to_owned());
        link.set(id, LinkState::Streaming, 1_700_000_000_000);
    }
    let disk = Stor(Arc::new(Mutex::new(storage(600))));
    let router: Router = wardenlens_api::router(
        Arc::clone(&registry),
        dir,
        link.clone(),
        disk.clone(),
        NoSegments,
        NoSegments,
    );
    let stop = CancelToken::new();
    let router = wire(router, &config, &stop);
    let (feed, rx) = mpsc::unbounded_channel();
    let stats = ConnectionStats::default();
    let task = tokio::spawn(http::serve(
        Pipes(rx),
        router,
        limits,
        stats.clone(),
        stop.clone(),
    ));
    Rig {
        feed,
        stop,
        task,
        stats,
        link,
        stor: disk,
        bearers,
        registry,
        token_ids,
    }
}

// ---- a hand-written WebSocket client --------------------------------------------------------

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const OP_CONT: u8 = 0;
const OP_TEXT: u8 = 1;
const OP_BIN: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;

struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

pub(in crate::wiring) struct Client {
    io: DuplexStream,
    buf: Vec<u8>,
}

/// One masked client frame.
fn frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![(u8::from(fin) << 7) | opcode];
    let len = payload.len();
    if len < 126 {
        f.push(0x80 | u8::try_from(len).unwrap());
    } else if let Ok(n) = u16::try_from(len) {
        f.push(0x80 | 0x7e);
        f.extend_from_slice(&n.to_be_bytes());
    } else {
        f.push(0x80 | 0x7f);
        f.extend_from_slice(&u64::try_from(len).unwrap().to_be_bytes());
    }
    let mask = [0x12, 0x34, 0x56, 0x78];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

impl Client {
    /// Offers a connection to the server and sends the upgrade request; reads the reply head.
    async fn request(
        rig: &Rig,
        pipe: usize,
        bearer: Option<&str>,
        extra: &[(&str, &str)],
    ) -> (Self, Reply) {
        let (mut io, server) = tokio::io::duplex(pipe);
        rig.feed.send(server).unwrap();
        let mut req = format!(
            "GET /api/v1/events/ws HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n"
        );
        if let Some(b) = bearer {
            let _ = write!(req, "Authorization: {b}\r\n");
        }
        for (k, v) in extra {
            let _ = write!(req, "{k}: {v}\r\n");
        }
        req.push_str("\r\n");
        io.write_all(req.as_bytes()).await.unwrap();
        let mut client = Self {
            io,
            buf: Vec::new(),
        };
        let reply = client.read_head().await;
        (client, reply)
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
                let headers = lines
                    .filter_map(|l| l.split_once(": "))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect();
                return Reply { status, headers };
            }
            assert!(self.fill().await, "the server closed before a reply head");
        }
    }

    /// Reads more bytes; false at end of stream.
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

    /// An upgraded socket: the request succeeded with `101`.
    pub(in crate::wiring) async fn open(rig: &Rig, bearer: &str) -> Self {
        let (client, reply) = Self::request(rig, 64 * 1024, Some(bearer), &[]).await;
        assert_eq!(reply.status, 101);
        client
    }

    /// The next server frame: its opcode and payload; `None` when the stream ended.
    async fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            if let Some(parsed) = parse(&self.buf) {
                let (op, payload, used) = parsed;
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

    /// The next text frame of a client that answers pings.
    pub(in crate::wiring) async fn message(&mut self) -> Value {
        loop {
            match self.frame().await {
                Some((OP_TEXT, p)) => return serde_json::from_slice(&p).unwrap(),
                Some((OP_PING, p)) => self.send(&frame(true, OP_PONG, &p)).await,
                other => panic!("expected a text frame, got {other:?}"),
            }
        }
    }

    /// Reads the connect sequence: hello, then one `camera_health` per camera and the storage state.
    async fn connected(&mut self, cameras: usize) {
        assert_eq!(self.json().await["type"], "hello");
        for _ in 0..cameras {
            assert_eq!(self.json().await["type"], "camera_health");
        }
        assert_eq!(self.json().await["type"], "storage_alert");
    }

    async fn expect_close(&mut self, code: u16) {
        match self.frame().await {
            Some((OP_CLOSE, p)) => {
                assert_eq!(u16::from_be_bytes([p[0], p[1]]), code, "{p:?}");
            }
            other => panic!("expected a close {code}, got {other:?}"),
        }
    }

    async fn send(&mut self, bytes: &[u8]) {
        let _ = self.io.write_all(bytes).await;
    }

    /// Answers the server's close and waits for the stream to end.
    async fn finish_close(&mut self) {
        self.send(&frame(true, OP_CLOSE, &1000_u16.to_be_bytes()))
            .await;
        while self.frame().await.is_some() {}
    }
}

/// One server frame from the front of `buf`: opcode, payload and the bytes it used.
fn parse(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
    let b0 = *buf.first()?;
    let b1 = *buf.get(1)?;
    assert_eq!(b1 & 0x80, 0, "the server must not mask");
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

fn msg(kind: &str) -> Vec<u8> {
    json!({"v": 1, "type": kind}).to_string().into_bytes()
}

// ---- tests ----------------------------------------------------------------------------------

/// The route behind the real router and accept loop: handshake, connect sequence, a camera change
/// and a storage threshold change over the socket.
#[tokio::test(start_paused = true)]
async fn an_upgrade_gets_the_connect_sequence_and_then_the_changes() {
    let r = rig(
        "",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Run,
    );
    let (mut c, reply) = Client::request(&r, 64 * 1024, Some(&r.bearers[0]), &[]).await;
    assert_eq!(reply.status, 101);
    assert_eq!(
        reply.header("sec-websocket-accept"),
        Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
    );
    assert_eq!(reply.header("upgrade"), Some("websocket"));
    c.connected(1).await;
    r.link.set(
        "cam-a",
        LinkState::Degraded(FailureKind::Timeout),
        1_700_000_000_500,
    );
    let v = c.json().await;
    assert_eq!(
        (
            v["type"].as_str(),
            v["state"].as_str(),
            v["error_kind"].as_str(),
            v["snapshot"].as_bool()
        ),
        (
            Some("camera_health"),
            Some("degraded"),
            Some("timeout"),
            Some(false)
        )
    );
    *r.stor.0.lock().unwrap() = storage(100);
    let v = c.json().await;
    assert_eq!(v["type"], "storage_alert");
    assert_eq!(v["hot"]["below_floor"], true);
}

#[tokio::test(start_paused = true)]
async fn an_upgrade_without_a_credential_is_401_and_a_router_without_settings_is_503() {
    let r = rig(
        "",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Run,
    );
    let (_, reply) = Client::request(&r, 8192, None, &[]).await;
    assert_eq!(reply.status, 401);
    // A token in the URL is no credential: the path and query here carry a valid secret.
    let secret = r.bearers[0].trim_start_matches("Bearer ").to_owned();
    let (mut io, server) = tokio::io::duplex(8192);
    r.feed.send(server).unwrap();
    let req = format!(
        "GET /api/v1/events/ws?token={secret} HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n\r\n"
    );
    io.write_all(req.as_bytes()).await.unwrap();
    let mut c = Client {
        io,
        buf: Vec::new(),
    };
    assert_eq!(c.read_head().await.status, 401);
    // A router nobody gave the event socket's settings refuses every upgrade (fail closed).
    let unwired = rig(
        "",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Unwired,
    );
    let (_, reply) = Client::request(&unwired, 8192, Some(&unwired.bearers[0]), &[]).await;
    assert_eq!(reply.status, 503);
}

/// A request that is not a valid upgrade is refused before any cap is taken.
#[tokio::test(start_paused = true)]
async fn a_bad_upgrade_request_takes_no_slot() {
    let r = rig(
        "event_ws_max_connections = 1\nevent_ws_per_principal = 1",
        limits(8, Duration::from_secs(5)),
        1,
        &[],
        Wiring::Run,
    );
    for _ in 0..3 {
        let (mut io, server) = tokio::io::duplex(8192);
        r.feed.send(server).unwrap();
        let req = format!(
            "GET /api/v1/events/ws HTTP/1.1\r\nHost: test\r\nAuthorization: {}\r\n\r\n",
            r.bearers[0]
        );
        io.write_all(req.as_bytes()).await.unwrap();
        let mut c = Client {
            io,
            buf: Vec::new(),
        };
        let status = c.read_head().await.status;
        assert!(status == 400 || status == 426, "{status}");
    }
    // The one slot is still free.
    let mut c = Client::open(&r, &r.bearers[0]).await;
    c.connected(0).await;
}

/// ADR 0007 section 9 caps, through the config keys: the global cap answers 503 and the
/// per-principal cap 429, both with `Retry-After: 5`; a refusal holds no slot; closing a socket
/// frees exactly one.
#[tokio::test(start_paused = true)]
async fn the_caps_answer_503_and_429_and_closing_frees_exactly_one_slot() {
    let r = rig(
        "event_ws_max_connections = 3\nevent_ws_per_principal = 2",
        limits(16, Duration::from_secs(5)),
        3,
        &["cam-a"],
        Wiring::Run,
    );
    let (a, b, c) = (&r.bearers[0], &r.bearers[1], &r.bearers[2]);
    let mut a1 = Client::open(&r, a).await;
    a1.connected(1).await;
    let mut a2 = Client::open(&r, a).await;
    a2.connected(1).await;
    // The principal is at its share: 429, even though a slot is free.
    let (_, reply) = Client::request(&r, 8192, Some(a), &[]).await;
    assert_eq!(
        (reply.status, reply.header("retry-after")),
        (429, Some("5"))
    );
    let mut b1 = Client::open(&r, b).await;
    b1.connected(1).await;
    // Every socket is open: another principal gets 503.
    let (_, reply) = Client::request(&r, 8192, Some(c), &[]).await;
    assert_eq!(
        (reply.status, reply.header("retry-after")),
        (503, Some("5"))
    );
    // Closing one frees exactly one slot.
    a1.send(&frame(true, OP_CLOSE, &1000_u16.to_be_bytes()))
        .await;
    a1.expect_close(1000).await;
    drop(a1);
    let mut c1 = Client::open(&r, c).await;
    c1.connected(1).await;
    let (_, reply) = Client::request(&r, 8192, Some(c), &[]).await;
    assert_eq!(
        reply.status, 503,
        "c has a share left, but every socket is open"
    );
}

/// The 257-socket limit of the accept loop counts upgraded sockets: the connection permit stays
/// with the socket after the `101` (hyper's connection ends there).
#[tokio::test(start_paused = true)]
async fn an_upgraded_socket_keeps_its_connection_permit() {
    let r = rig(
        "event_ws_max_connections = 8\nevent_ws_per_principal = 8",
        limits(2, Duration::from_secs(5)),
        1,
        &[],
        Wiring::Run,
    );
    let b = &r.bearers[0];
    let mut one = Client::open(&r, b).await;
    one.connected(0).await;
    let mut two = Client::open(&r, b).await;
    two.connected(0).await;
    assert_eq!(r.stats.open(), 2);
    // A third connection waits in the backlog: both permits are held by the sockets.
    let (mut io, server) = tokio::io::duplex(8192);
    r.feed.send(server).unwrap();
    let req = "GET /api/v1/health HTTP/1.1\r\nHost: test\r\n\r\n";
    io.write_all(req.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(
        r.stats.open(),
        2,
        "a third connection was accepted past the permits"
    );
    let mut third = Client {
        io,
        buf: Vec::new(),
    };
    assert!(
        tokio::time::timeout(Duration::from_secs(1), third.read_head())
            .await
            .is_err(),
        "a third connection was served past the permits"
    );
    // Closing one socket returns its permit: the waiting connection is served.
    one.send(&frame(true, OP_CLOSE, &1000_u16.to_be_bytes()))
        .await;
    one.finish_close().await;
    assert_eq!(third.read_head().await.status, 200);
}

/// TEST-9: every kind of inbound frame, at the sizes around the 125-byte ceiling. The client sends
/// nothing in v1: control frames are fine, a data frame closes `1008`, a frame or message over
/// 125 bytes `1009`; a frame the library refuses (unmasked, an oversized control frame) ends the
/// socket with no close frame.
#[expect(
    clippy::too_many_lines,
    reason = "a table over every kind of inbound frame"
)]
#[tokio::test(start_paused = true)]
async fn inbound_frames_close_with_the_adr_codes() {
    enum Want {
        Close(u16),
        Dropped,
    }
    let ok = |n: usize| vec![b'a'; n];
    let rows: Vec<(&str, Vec<Vec<u8>>, Want)> = vec![
        (
            "empty text",
            vec![frame(true, OP_TEXT, b"")],
            Want::Close(1008),
        ),
        (
            "text",
            vec![frame(true, OP_TEXT, &msg("subscribe"))],
            Want::Close(1008),
        ),
        (
            "125-byte text",
            vec![frame(true, OP_TEXT, &ok(125))],
            Want::Close(1008),
        ),
        (
            "126-byte text",
            vec![frame(true, OP_TEXT, &ok(126))],
            Want::Close(1009),
        ),
        (
            "empty binary",
            vec![frame(true, OP_BIN, b"")],
            Want::Close(1008),
        ),
        (
            "125-byte binary",
            vec![frame(true, OP_BIN, &ok(125))],
            Want::Close(1008),
        ),
        (
            "126-byte binary",
            vec![frame(true, OP_BIN, &ok(126))],
            Want::Close(1009),
        ),
        (
            "64 KiB binary",
            vec![frame(true, OP_BIN, &ok(65_536))],
            Want::Close(1009),
        ),
        (
            "fragmented text within the ceiling",
            vec![
                frame(false, OP_TEXT, b"a"),
                frame(false, OP_CONT, b"b"),
                frame(true, OP_CONT, b"c"),
            ],
            Want::Close(1008),
        ),
        (
            "126 one-byte fragments past the ceiling",
            std::iter::once(frame(false, OP_TEXT, b"a"))
                .chain((0..124).map(|_| frame(false, OP_CONT, b"a")))
                .chain([frame(true, OP_CONT, b"a")])
                .collect(),
            Want::Close(1009),
        ),
        ("unmasked text", vec![vec![0x81, 0x01, b'a']], Want::Dropped),
        (
            "126-byte ping (a frame over 125 bytes)",
            vec![frame(true, OP_PING, &ok(126))],
            Want::Close(1009),
        ),
        (
            "fragmented ping",
            vec![frame(false, OP_PING, b"x")],
            Want::Dropped,
        ),
    ];
    for (name, frames, want) in rows {
        let r = rig(
            "",
            limits(8, Duration::from_secs(5)),
            1,
            &["cam-a"],
            Wiring::Run,
        );
        let mut c = Client::open(&r, &r.bearers[0]).await;
        c.connected(1).await;
        for f in &frames {
            c.send(f).await;
        }
        match want {
            Want::Close(code) => {
                c.expect_close(code).await;
                c.finish_close().await;
            }
            Want::Dropped => {
                // No close frame: the stream just ends.
                assert!(c.frame().await.is_none(), "{name}: the server answered");
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            r.stats.open(),
            0,
            "{name}: the connection outlived the socket"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn control_frames_are_answered_or_ignored_and_never_close() {
    let r = rig(
        "",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Run,
    );
    let mut c = Client::open(&r, &r.bearers[0]).await;
    c.connected(1).await;
    c.send(&frame(true, OP_PING, b"hello")).await;
    assert_eq!(c.frame().await, Some((OP_PONG, b"hello".to_vec())));
    c.send(&frame(true, OP_PING, &[7; 125])).await;
    assert_eq!(c.frame().await, Some((OP_PONG, vec![7; 125])));
    c.send(&frame(true, OP_PONG, b"")).await;
    r.link.set("cam-a", LinkState::Backoff, 2);
    assert_eq!(c.json().await["state"], "backoff");
}

/// The server pings every 20 s; a pong keeps the socket, no pong in 10 s closes it `1001`.
#[tokio::test(start_paused = true)]
async fn the_server_pings_and_closes_a_peer_that_does_not_answer() {
    let r = rig(
        "",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Run,
    );
    let mut c = Client::open(&r, &r.bearers[0]).await;
    c.connected(1).await;
    let t0 = tokio::time::Instant::now();
    assert_eq!(c.frame().await.map(|f| f.0), Some(OP_PING));
    assert_eq!(t0.elapsed(), Duration::from_secs(20));
    c.send(&frame(true, OP_PONG, b"")).await;
    assert_eq!(c.frame().await.map(|f| f.0), Some(OP_PING));
    assert_eq!(t0.elapsed(), Duration::from_secs(40));
    let pinged = tokio::time::Instant::now();
    c.expect_close(1001).await;
    assert_eq!(pinged.elapsed(), Duration::from_secs(10));
    c.finish_close().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.stats.open(), 0);
}

/// A peer that never reads: its socket is dropped without a close frame when a send stalls for
/// 5 s, however many changes the server has queued for it, and its connection permit is freed
/// (`max_write_buffer_size` and the one-send-at-a-time rule keep the buffer bounded meanwhile).
#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_is_dropped_after_the_send_timeout() {
    let r = rig(
        "",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Run,
    );
    // A tiny pipe: the first messages fill it and the client reads nothing more.
    let (mut c, reply) = Client::request(&r, 256, Some(&r.bearers[0]), &[]).await;
    assert_eq!(reply.status, 101);
    let started = tokio::time::Instant::now();
    for i in 0..50 {
        r.link.set(
            "cam-a",
            if i % 2 == 0 {
                LinkState::Backoff
            } else {
                LinkState::Streaming
            },
            i,
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Wait for the socket to go: the server closes its end of the pipe.
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(
        r.stats.open(),
        0,
        "the stalled socket kept its connection permit"
    );
    assert!(started.elapsed() >= Duration::from_secs(5));
    // What the client can still read ends without a close frame.
    let mut saw_close = false;
    while let Some((op, _)) = c.frame().await {
        saw_close |= op == OP_CLOSE;
    }
    assert!(
        !saw_close,
        "a close frame was written to a peer that never reads"
    );
}

/// A slow reader gets `resync` and a fresh snapshot and stays open; a fast one keeps receiving.
#[tokio::test(start_paused = true)]
async fn a_lagging_socket_gets_resync_and_stays_open_while_others_keep_receiving() {
    let r = rig(
        "event_ws_max_connections = 4\nevent_ws_per_principal = 4",
        limits(8, Duration::from_secs(5)),
        1,
        &["cam-a"],
        Wiring::Feed(2),
    );
    let b = &r.bearers[0];
    let mut fast = Client::open(&r, b).await;
    fast.connected(1).await;
    // A pipe smaller than one message: the server's send blocks until the client reads.
    let (mut slow, reply) = Client::request(&r, 64, Some(b), &[]).await;
    assert_eq!(reply.status, 101);
    // Read the connect sequence in full, then stop reading.
    slow.connected(1).await;
    for (i, state) in [
        LinkState::Backoff,
        LinkState::Connecting,
        LinkState::Streaming,
        LinkState::Backoff,
    ]
    .into_iter()
    .enumerate()
    {
        r.link.set("cam-a", state, 10 + i64::try_from(i).unwrap());
        let seen = fast.json().await;
        assert_eq!(
            (seen["type"].as_str(), seen["snapshot"].as_bool()),
            (Some("camera_health"), Some(false))
        );
    }
    // The slow client reads again: whatever it was sent, then resync, then the snapshot.
    let mut kinds = Vec::new();
    loop {
        let v = slow.json().await;
        let kind = (
            v["type"].as_str().unwrap().to_owned(),
            v["snapshot"].as_bool(),
        );
        let done = kind == ("storage_alert".to_owned(), Some(true));
        kinds.push(kind);
        if done {
            break;
        }
    }
    assert!(
        kinds.iter().any(|(t, _)| t == "resync"),
        "no resync: {kinds:?}"
    );
    // Still open: a new change reaches both.
    r.link.set("cam-a", LinkState::Streaming, 99);
    for c in [&mut fast, &mut slow] {
        let v = c.json().await;
        assert_eq!(
            (v["type"].as_str(), v["state"].as_str()),
            (Some("camera_health"), Some("streaming"))
        );
    }
}

/// ADR 0007 section 9 plumbing item 4: sixteen sockets plus one stuck socket across a graceful
/// shutdown. Every socket that reads gets `1001`; the stuck one is dropped (by its own 5 s send
/// bound when the grace is long, by the forced teardown when it is short); `serve` returns within
/// the grace and every permit is released.
#[tokio::test(start_paused = true)]
async fn sixteen_sockets_and_one_stuck_one_across_a_graceful_shutdown() {
    for grace in [Duration::from_secs(8), Duration::from_secs(1)] {
        let r = rig(
            "event_ws_max_connections = 20\nevent_ws_per_principal = 5",
            limits(32, grace),
            5,
            &["cam-a"],
            Wiring::Run,
        );
        let mut clients = Vec::new();
        for who in 0..4 {
            for _ in 0..4 {
                let mut c = Client::open(&r, &r.bearers[who]).await;
                c.connected(1).await;
                clients.push(c);
            }
        }
        // The stuck one: a pipe too small for the connect sequence, never read.
        let (stuck, reply) = Client::request(&r, 64, Some(&r.bearers[4]), &[]).await;
        assert_eq!(reply.status, 101);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(r.stats.open(), 17);
        let begun = tokio::time::Instant::now();
        r.stop.cancel();
        for c in &mut clients {
            c.expect_close(1001).await;
            c.finish_close().await;
        }
        let serve_end = r.task;
        let long_grace = grace > Duration::from_secs(5);
        if long_grace {
            // The stuck socket's own bound (the 5 s send timeout on its close frame) ends it
            // before the grace runs out: checked while the grace is still running.
            tokio::time::sleep_until(begun + Duration::from_secs(6)).await;
            assert_eq!(
                r.stats.open(),
                0,
                "{grace:?}: the stuck socket was still open after its 5 s send bound"
            );
        }
        tokio::time::timeout(HOUR, serve_end)
            .await
            .expect("serve never returned")
            .unwrap();
        // `serve` returns within the grace, on both paths: the stuck socket ends by itself
        // (long grace) or is torn down when the grace ends (short grace).
        assert!(begun.elapsed() <= grace, "{grace:?}: {:?}", begun.elapsed());
        assert_eq!(r.stats.open(), 0, "{grace:?}: a permit was never released");
        drop(stuck);
    }
}

/// Reads until the server closes, answering its pings (an unanswered ping is its own, unrelated
/// close); the code of the close and the virtual time it took.
async fn until_close(c: &mut Client) -> (u16, Duration) {
    let t0 = tokio::time::Instant::now();
    loop {
        match c.frame().await {
            Some((OP_PING, _)) => c.send(&frame(true, OP_PONG, b"")).await,
            Some((OP_CLOSE, p)) => return (u16::from_be_bytes([p[0], p[1]]), t0.elapsed()),
            Some(_) => {}
            None => panic!("the stream ended without a close frame"),
        }
    }
}

/// One connected socket of a rig with `tokens` principals, the first of them used.
async fn one_socket(tokens: usize) -> (Rig, Client) {
    let r = rig(
        "",
        limits(8, Duration::from_secs(5)),
        tokens,
        &["cam-a"],
        Wiring::Run,
    );
    let mut c = Client::open(&r, &r.bearers[0]).await;
    c.connected(1).await;
    (r, c)
}

/// #490 through the real router, accept loop and settings: the 30 s re-validation looks the token
/// up again in the same store the upgrade used. A revoked token closes the socket `4401` at the
/// first period.
#[tokio::test(start_paused = true)]
async fn a_revoked_token_closes_the_socket_4401_at_the_first_period() {
    let (r, mut c) = one_socket(1).await;
    r.registry
        .0
        .lock()
        .unwrap()
        .get_mut(&r.token_ids[0])
        .unwrap()
        .revoked = true;
    assert_eq!(until_close(&mut c).await, (4401, Duration::from_secs(30)));
    c.finish_close().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.stats.open(), 0);
}

/// A store that fails is not an answer: the socket stays through two failed periods and closes
/// `1011` at the third (90 s), never `4401`.
#[tokio::test(start_paused = true)]
async fn a_store_that_keeps_failing_closes_the_socket_1011_at_the_third_period() {
    let (r, mut c) = one_socket(1).await;
    r.registry
        .1
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(until_close(&mut c).await, (1011, Duration::from_secs(90)));
    c.finish_close().await;
}

/// A store that recovers after two failed periods leaves the socket open (W2): the third period
/// succeeds and the count starts again.
#[tokio::test(start_paused = true)]
async fn a_store_that_recovers_after_two_failed_periods_leaves_the_socket_open() {
    use std::sync::atomic::Ordering;
    let (r, mut c) = one_socket(1).await;
    r.registry.1.store(true, Ordering::SeqCst);
    let heal = async {
        tokio::time::sleep(Duration::from_secs(70)).await;
        r.registry.1.store(false, Ordering::SeqCst);
    };
    let watch = tokio::time::timeout(Duration::from_secs(300), until_close(&mut c));
    let (closed, ()) = tokio::join!(watch, heal);
    assert!(closed.is_err(), "the socket closed: {closed:?}");
}
