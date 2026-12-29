//! Adversary tests for the verdict in the event list and on the event socket (#821, ADR 0017
//! sections 6 to 8), over the public API only: `router` + `with_events` + `with_event_socket`,
//! served by `axum::serve` over in-memory pipes with a paused clock, and a hand-written RFC 6455
//! client. The clients follow `events-ws.schema.json` to the letter. Synthetic data only.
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
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::{broadcast, mpsc};
use wardenlens_api::token::Token;
use wardenlens_api::{
    EventSettings, EventSocketSettings, ShutdownTrigger, shutdown_channel, with_event_socket,
    with_events,
};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, LinkStatus,
};
use wardenlens_core::events::{
    Change, EndReason, Event, EventCursor, EventEnd, EventFeed, EventFilter, EventId, EventKind,
    EventLimit, EventListError, EventLister, EventPage, EventParts, EventSource, EventSources,
    EventSubscribe, FeedError, FilterReason, MAX_EVENT_DURATION_MS, Subscription, Transition,
    Verdict,
};
use wardenlens_core::storage::{
    MemorySegmentFiles, StorageSnapshot, StorageStatus, StorageStatusError,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

const HOUR: Duration = Duration::from_secs(3600);
const T0: i64 = 1_700_000_000_000;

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

struct NoCameras;

impl CameraDirectory for NoCameras {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(Vec::new()))
    }
    fn get(
        &self,
        _id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(None))
    }
}

impl CameraStatus for NoCameras {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(None)
    }
}

impl StorageStatus for NoCameras {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(StorageSnapshot::initial()))
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(T0)
    }
}

struct State {
    rows: BTreeMap<u64, Event>,
    seq: u64,
    tx: Option<broadcast::Sender<Transition>>,
}

/// The engine's hub and the store in one, always consistent; a keyset cursor bound to the filter.
#[derive(Clone)]
struct Engine(Arc<Mutex<State>>);

struct Feed(Option<broadcast::Receiver<Transition>>);

impl EventFeed for Feed {
    async fn recv(&mut self) -> Result<Transition, FeedError> {
        let Some(rx) = self.0.as_mut() else {
            return Err(FeedError::Closed);
        };
        rx.recv().await.map_err(|e| match e {
            broadcast::error::RecvError::Lagged(n) => FeedError::Lagged(n),
            broadcast::error::RecvError::Closed => FeedError::Closed,
        })
    }
}

impl EventSubscribe for Engine {
    type Feed = Feed;

    fn subscribe(&self) -> Subscription<Feed> {
        let s = self.0.lock().unwrap();
        let open: Vec<Arc<Event>> = s
            .rows
            .values()
            .filter(|e| e.is_open())
            .cloned()
            .map(Arc::new)
            .collect();
        Subscription {
            feed: Feed(s.tx.as_ref().map(broadcast::Sender::subscribe)),
            seq: s.seq,
            open: Arc::from(open),
        }
    }
}

fn key(e: &Event) -> (i64, u64) {
    (e.started_at().as_i64(), e.id().get())
}

impl EventLister for Engine {
    fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> impl Future<Output = Result<EventPage, EventListError>> + Send {
        let show = format!("{:?}", filter.show());
        let after = cursor.map(|c| {
            let mut p = c.as_token().split('.');
            let (Some(s), Some(at), Some(id)) = (p.next(), p.next(), p.next()) else {
                return Err(EventListError::InvalidCursor);
            };
            if s != show {
                return Err(EventListError::InvalidCursor);
            }
            Ok((at.parse::<i64>().unwrap(), id.parse::<u64>().unwrap()))
        });
        let after = match after.transpose() {
            Ok(a) => a,
            Err(e) => return std::future::ready(Err(e)),
        };
        let s = self.0.lock().unwrap();
        let mut rows: Vec<Event> = s
            .rows
            .values()
            .filter(|e| filter.matches(e) && after.is_none_or(|a| key(e) < a))
            .cloned()
            .collect();
        rows.sort_by_key(|e| std::cmp::Reverse(key(e)));
        let more = rows.len() > limit.get();
        rows.truncate(limit.get());
        let next = rows.last().filter(|_| more).map(|e| {
            let (at, id) = key(e);
            EventCursor::from_token(format!("{show}.{at}.{id}")).unwrap()
        });
        std::future::ready(Ok(EventPage::new(rows, next)))
    }

    fn get(
        &self,
        id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send {
        std::future::ready(Ok(self.0.lock().unwrap().rows.get(&id.get()).cloned()))
    }
}

impl Engine {
    fn new(capacity: usize) -> Self {
        Self(Arc::new(Mutex::new(State {
            rows: BTreeMap::new(),
            seq: 0,
            tx: Some(broadcast::channel(capacity).0),
        })))
    }

    fn publish(&self, change: Change, event: Event) -> u64 {
        let mut s = self.0.lock().unwrap();
        s.seq += 1;
        s.rows.insert(event.id().get(), event.clone());
        let seq = s.seq;
        if let Some(tx) = &s.tx {
            let _ = tx.send(Transition { seq, change, event });
        }
        seq
    }

    fn close(&self) {
        self.0.lock().unwrap().tx = None;
    }

    fn seq(&self) -> u64 {
        self.0.lock().unwrap().seq
    }

    fn rows(&self) -> BTreeMap<u64, Event> {
        self.0.lock().unwrap().rows.clone()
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
    _trigger: ShutdownTrigger,
    bearer: String,
}

/// `engine: None` is a router that has no events port.
fn rig(engine: Option<&Engine>) -> Rig {
    let registry = Tokens::default();
    let token = Token::generate().unwrap();
    registry.0.lock().unwrap().insert(
        token.id().as_str().to_owned(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Viewer,
        },
    );
    let mut router = wardenlens_api::router(
        Arc::new(registry),
        NoCameras,
        NoCameras,
        NoCameras,
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    if let Some(e) = engine {
        router = with_events(router, EventSettings::new(e.clone()));
    }
    let (trigger, signal) = shutdown_channel();
    let settings = EventSocketSettings::new(8, 8, signal, Arc::new(FixedClock));
    let router = with_event_socket(router, settings);
    let (feed, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        axum::serve(Pipes(rx), router).await.unwrap();
    });
    Rig {
        feed,
        _trigger: trigger,
        bearer: format!("Bearer {}", token.expose()),
    }
}

// ---- a hand-written WebSocket client --------------------------------------------------------

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const OP_TEXT: u8 = 1;
const OP_CLOSE: u8 = 8;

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
}

// ---- helpers --------------------------------------------------------------------------------

/// One `GET` of the list; `bearer: None` sends no credential.
async fn list(rig: &Rig, query: &str, bearer: Option<&str>) -> (u16, Value) {
    let (mut io, server) = tokio::io::duplex(64 * 1024);
    rig.feed.send(server).unwrap();
    let auth = bearer.map_or_else(String::new, |b| format!("Authorization: {b}\r\n"));
    let req = format!("GET /api/v1/events{query} HTTP/1.1\r\nHost: test\r\n{auth}\r\n");
    io.write_all(req.as_bytes()).await.unwrap();
    let mut c = Client {
        io,
        buf: Vec::new(),
    };
    let reply = c.read_head().await;
    let body = serde_json::from_str(&reply.body).unwrap_or(Value::Null);
    (reply.status, body)
}

fn motion(id: u64, start: i64, end: Option<i64>, verdict: Verdict) -> Event {
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
        camera: CameraId::new("cam-a").unwrap(),
        kind: EventKind::Motion,
        sources: EventSources::of(EventSource::Onvif),
        started_at: UnixMs::new(start).unwrap(),
        end: end.map_or(EventEnd::Open, |at| EventEnd::Closed {
            at: UnixMs::new(at).unwrap(),
            reason: EndReason::Stopped,
        }),
        updated_at: UnixMs::new(start).unwrap(),
        verdict,
    })
    .unwrap()
}

/// `SplitMix64`: the histories are the same in every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % n
    }
}

const VERDICTS: [Verdict; 6] = [
    Verdict::None,
    Verdict::Pending,
    Verdict::Real,
    Verdict::Filtered(FilterReason::UsualMotion),
    Verdict::Filtered(FilterReason::Streak),
    Verdict::Filtered(FilterReason::LightChange),
];

/// One change the engine may make: an open, a close, or an allowed verdict of any event.
fn step(engine: &Engine, rng: &mut Rng, now: &mut i64) {
    *now += 1_000;
    let rows = engine.rows();
    let picked = rows.values().nth(usize::try_from(rng.below(64)).unwrap());
    let Some(e) = picked else {
        let id = u64::try_from(rows.len()).unwrap() + 1;
        let v = VERDICTS[usize::try_from(rng.below(2)).unwrap()];
        engine.publish(Change::Opened, motion(id, *now, None, v));
        return;
    };
    let mut parts = e.clone().into_parts();
    if e.is_open() && rng.below(2) == 0 {
        parts.end = EventEnd::Closed {
            at: UnixMs::new(*now).unwrap(),
            reason: EndReason::Stopped,
        };
        engine.publish(Change::Closed, Event::new(parts).unwrap());
        return;
    }
    let to = VERDICTS[usize::try_from(rng.below(6)).unwrap()];
    if e.verdict().may_become(to) {
        parts.verdict = to;
        engine.publish(Change::Updated, Event::new(parts).unwrap());
    }
}

/// A client that does what the schema file says and nothing more. `show` is what it adds to the
/// list request: nothing for a client from before verdicts, `&show=all` for one that knows them.
struct Viewer {
    show: &'static str,
    held: BTreeMap<u64, Value>,
    seq: u64,
    parts: Vec<Value>,
    synced_before: bool,
    resyncs: u32,
}

impl Viewer {
    fn new(show: &'static str) -> Self {
        Self {
            show,
            held: BTreeMap::new(),
            seq: 0,
            parts: Vec::new(),
            synced_before: false,
            resyncs: 0,
        }
    }

    fn put(&mut self, e: &Value) {
        self.held.insert(e["id"].as_u64().unwrap(), e.clone());
    }

    /// The list from an hour before the last start seen, page by page.
    async fn requery(&mut self, rig: &Rig) {
        let last = self.held.values().filter_map(|e| e["started_at"].as_i64());
        let from = last.max().unwrap_or(T0) - MAX_EVENT_DURATION_MS;
        // The histories span less than a day from T0, 2023-11-14T22:13:20Z.
        let from = rfc3339(from);
        let mut cursor = String::new();
        loop {
            let query = format!("?from={from}&limit=3{}{cursor}", self.show);
            let (status, page) = list(rig, &query, Some(&rig.bearer)).await;
            assert_eq!(status, 200, "{query}");
            for e in page["events"].as_array().unwrap() {
                self.put(e);
            }
            match page["next_cursor"].as_str() {
                Some(c) => cursor = format!("&cursor={c}"),
                None => return,
            }
        }
    }

    /// Reads until the view reflects `seq`.
    async fn follow(&mut self, rig: &Rig, socket: &mut Client, seq: u64) {
        loop {
            let v = socket.json().await;
            match v["type"].as_str().unwrap() {
                "resync" => self.resyncs += 1,
                "snapshot" => {
                    self.parts.extend(v["events"].as_array().unwrap().clone());
                    if v["more"] == true {
                        continue;
                    }
                    self.held.retain(|_, e| !e["ended_at"].is_null());
                    for e in std::mem::take(&mut self.parts) {
                        self.put(&e);
                    }
                    self.seq = v["seq"].as_u64().unwrap();
                    if std::mem::replace(&mut self.synced_before, true) {
                        self.requery(rig).await;
                    }
                }
                "event" => {
                    let n = v["seq"].as_u64().unwrap();
                    assert!(n > self.seq, "{v} after {}", self.seq);
                    self.seq = n;
                    self.put(&v["event"]);
                }
                _ => continue,
            }
            if self.seq >= seq && self.parts.is_empty() {
                return;
            }
        }
    }
}

/// `ms` as RFC 3339, for the two days around [`T0`].
fn rfc3339(ms: i64) -> String {
    let day = 1_699_920_000_000; // 2023-11-14T00:00:00Z
    let s = (ms - day) / 1000;
    format!(
        "2023-11-{:02}T{:02}:{:02}:{:02}Z",
        14 + s / 86_400,
        s / 3600 % 24,
        s / 60 % 60,
        s % 60
    )
}

fn facts(e: &Event) -> Value {
    json!([
        e.ended_at().map(UnixMs::as_i64),
        e.verdict().as_str(),
        e.verdict().filter_reason().map(FilterReason::as_str)
    ])
}

// ---- tests ----------------------------------------------------------------------------------

/// Whatever the engine does while a client reads, lags or is away, a client that follows the schema
/// ends with the truth. One that knows verdicts: every event, with its verdict and end of now. One
/// from before verdicts: every event that is not filtered, with its end, and no filtered one as
/// still open unless it is.
#[tokio::test(start_paused = true)]
async fn after_any_history_of_verdicts_lags_and_reconnects_both_kinds_of_client_have_the_truth() {
    let (mut resyncs, mut late, mut hidden) = (0, 0, 0);
    for seed in 0..12 {
        let mut rng = Rng(seed);
        let engine = Engine::new(4);
        let rig = rig(Some(&engine));
        let mut now = T0;
        let mut clients = [Viewer::new("&show=all"), Viewer::new("")];
        for _ in 0..4 {
            let mut sockets = Vec::new();
            for _ in &clients {
                sockets.push(Client::open(&rig, &rig.bearer).await);
            }
            for _ in 0..5 {
                // Up to 11 changes with no await between them: past 4 the feed lags.
                for _ in 0..rng.below(12) {
                    step(&engine, &mut rng, &mut now);
                }
                let seq = engine.seq();
                for (c, s) in clients.iter_mut().zip(&mut sockets) {
                    if c.seq < seq || !c.synced_before {
                        c.follow(&rig, s, seq).await;
                    }
                }
            }
            drop(sockets);
            // Away: changes nobody hears.
            for _ in 0..rng.below(12) {
                step(&engine, &mut rng, &mut now);
            }
        }
        let mut last = Vec::new();
        for c in &mut clients {
            let mut s = Client::open(&rig, &rig.bearer).await;
            c.seq = 0;
            c.follow(&rig, &mut s, engine.seq()).await;
            last.push(s);
            resyncs += c.resyncs;
        }
        let [aware, unaware] = &clients;
        for (id, e) in &engine.rows() {
            let got = &aware.held[id];
            assert_eq!(
                json!([got["ended_at"], got["verdict"], got["filter_reason"]]),
                facts(e),
                "seed {seed} event {id}"
            );
            let end = json!(e.ended_at().map(UnixMs::as_i64));
            match (unaware.held.get(id), e.verdict()) {
                (Some(got), _) => assert_eq!(got["ended_at"], end, "seed {seed} event {id}"),
                (None, Verdict::Filtered(_)) => hidden += 1,
                (None, v) => panic!("seed {seed}: event {id} ({v:?}) is not shown"),
            }
            late += u32::from(!e.is_open() && e.verdict() != Verdict::Pending);
        }
    }
    // The histories reached the branches this test is about.
    assert!(
        resyncs > 10 && late > 20 && hidden > 2,
        "{resyncs} {late} {hidden}"
    );
}

/// The largest events the core can build, more than one part of them, and the largest `seq`: every
/// frame as sent stays under 4,096 bytes and the parts together are the whole open set.
#[tokio::test(start_paused = true)]
async fn the_largest_open_set_and_seq_stay_under_4096_bytes_a_frame() {
    let engine = Engine::new(64);
    let all = EventSource::ALL
        .into_iter()
        .fold(EventSources::EMPTY, EventSources::with);
    let big = |n: u64, end| {
        Event::new(EventParts {
            id: EventId::new(u64::try_from(i64::MAX).unwrap() - n).unwrap(),
            camera: CameraId::new(&"c".repeat(32)).unwrap(),
            kind: EventKind::Motion,
            sources: all,
            started_at: UnixMs::MAX,
            end,
            updated_at: UnixMs::MAX,
            verdict: Verdict::Filtered(FilterReason::LightChange),
        })
        .unwrap()
    };
    {
        let mut s = engine.0.lock().unwrap();
        s.seq = u64::MAX - 2;
        for n in 0..31 {
            let e = big(n, EventEnd::Open);
            s.rows.insert(e.id().get(), e);
        }
    }
    let rig = rig(Some(&engine));
    let mut c = Client::open(&rig, &rig.bearer).await;
    let (mut events, mut parts) = (0, 0);
    loop {
        let (op, text) = c.frame().await.unwrap();
        assert_eq!(op, OP_TEXT);
        assert!(text.len() < 4_096, "{} bytes", text.len());
        let v: Value = serde_json::from_slice(&text).unwrap();
        if v["type"] == "snapshot" {
            assert_eq!(v["seq"], u64::MAX - 2);
            parts += 1;
            events += v["events"].as_array().unwrap().len();
            if v["more"] == false {
                break;
            }
        }
    }
    assert_eq!((parts, events), (4, 31));
    for reason in EndReason::ALL {
        engine.0.lock().unwrap().seq = u64::MAX - 1;
        let end = EventEnd::Closed {
            at: UnixMs::MAX,
            reason,
        };
        engine.publish(Change::Updated, big(0, end));
        let (_, text) = c.frame().await.unwrap();
        assert!(text.len() < 4_096, "{} bytes", text.len());
        let v: Value = serde_json::from_slice(&text).unwrap();
        assert_eq!(v["seq"], u64::MAX);
        assert_eq!(v["event"]["filter_reason"], "light_change");
    }
}

/// What the engine publishes in its last step before it stops (a lost lease shows every held event
/// again) arrives before the socket closes.
#[tokio::test(start_paused = true)]
async fn verdicts_published_just_before_the_feed_ends_arrive_before_the_close() {
    let engine = Engine::new(64);
    let rig = rig(Some(&engine));
    let mut c = Client::open(&rig, &rig.bearer).await;
    let streak = Verdict::Filtered(FilterReason::Streak);
    for id in 1..=20 {
        engine.publish(Change::Opened, motion(id, T0, None, streak));
    }
    for id in 1..=20 {
        let end = (id % 2 == 0).then_some(T0 + 1);
        engine.publish(Change::Updated, motion(id, T0, end, Verdict::None));
    }
    engine.close();
    let mut held = BTreeMap::new();
    let code = loop {
        match c.frame().await {
            Some((OP_TEXT, p)) => {
                let v: Value = serde_json::from_slice(&p).unwrap();
                let one = v["event"].as_object().map(|_| v["event"].clone());
                let many = v["events"].as_array().cloned().unwrap_or_default();
                for e in many.into_iter().chain(one) {
                    held.insert(e["id"].as_u64().unwrap(), e["verdict"].clone());
                }
            }
            Some((OP_CLOSE, p)) => break u16::from_be_bytes([p[0], p[1]]),
            Some(_) => {}
            None => break 0,
        }
    };
    assert_ne!(code, 0, "no close frame");
    // Even ids may be missing altogether if the socket subscribed after they had closed.
    for id in (1..=20).filter(|id| id % 2 == 1) {
        assert_eq!(held.get(&id), Some(&json!("none")), "event {id}");
    }
    assert!(held.values().all(|v| v == "none"), "{held:?}");
}

/// `show` after percent-decoding, in the name and in the value; a refusal comes before the port is
/// looked at and after the credential; no refusal repeats the text it was sent.
#[tokio::test(start_paused = true)]
async fn show_is_judged_decoded_after_the_credential_and_before_the_port() {
    let engine = Engine::new(4);
    let streak = Verdict::Filtered(FilterReason::Streak);
    engine.publish(Change::Opened, motion(1, T0, None, Verdict::Pending));
    engine.publish(Change::Opened, motion(2, T0, None, streak));
    let with = rig(Some(&engine));
    let without = rig(None);
    for (query, want) in [
        ("?show=%66iltered", Some(2)),
        ("?%73how=filtered", Some(2)),
        ("?&show=filtered&", Some(2)),
        ("?verdict=filtered", Some(1)),
        ("?show", None),
        ("?show=all&%73how=all", None),
        ("?show=+all", None),
        ("?show=all%0A", None),
        ("?show=%EF%BD%81ll", None),
        ("?show=a%CC%81ll", None),
        ("?show=%22all%22", None),
        ("?show=null", None),
        ("?show=none", None),
        ("?show=0", None),
    ] {
        let (status, body) = list(&with, query, Some(&with.bearer)).await;
        match want {
            Some(id) => {
                assert_eq!(status, 200, "{query}");
                assert_eq!(body["events"][0]["id"], id, "{query}");
                assert_eq!(body["events"].as_array().unwrap().len(), 1, "{query}");
            }
            None => {
                assert_eq!(
                    (status, body),
                    (400, json!({"error": "bad_request"})),
                    "{query}"
                );
            }
        }
        let (status, _) = list(&without, query, Some(&without.bearer)).await;
        assert_eq!(status, if want.is_some() { 503 } else { 400 }, "{query}");
        let (status, _) = list(&with, query, None).await;
        assert_eq!(status, 401, "{query}");
    }
}
