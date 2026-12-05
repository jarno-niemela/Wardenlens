//! Ticket #304 criterion 3 over the route: a live WebSocket whose peer never reads is dropped at
//! `live.write_timeout_secs` (1 s here), its hub subscription and slots are released, and meanwhile
//! an event socket on the same router keeps receiving its JSON push and a second live socket keeps
//! receiving fragments. Axum serves in-memory pipes on tokio's paused clock; a pipe of 4 KiB is a
//! peer that stops taking bytes. Synthetic data only.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::future::Future;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wardenlens_api::token::Token;
use wardenlens_api::{
    EventSocketSettings, LiveSettings, ShutdownSignal, with_event_socket, with_live,
};
use wardenlens_core::camera::{CameraId, CameraStatus, LinkState, LinkStatus};
use wardenlens_core::live::{LiveFragment, LiveItem};
use wardenlens_core::storage::MemorySegmentFiles;
use wardenlens_core::time::{Clock, Timestamp};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

use super::common;
use super::support::{Dir, Hub, INIT, NoStorage, fragment, limits, settle};

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const HOUR: Duration = Duration::from_secs(3600);

struct Registry(Mutex<HashMap<String, TokenRecord>>);

impl TokenStore for Registry {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        std::future::ready(Ok(self.0.lock().unwrap().get(id.as_str()).cloned()))
    }
}

/// The one camera's link state, changeable by the test.
#[derive(Clone)]
struct Links(Arc<Mutex<LinkState>>);

impl CameraStatus for Links {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(Some(LinkStatus {
            state: *self.0.lock().unwrap(),
            since: Timestamp::from_unix_millis(1),
            last_failure: None,
            attempts: 0,
        }))
    }
}

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(7)
    }
}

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
    pipes: mpsc::UnboundedSender<DuplexStream>,
    auth: String,
    hub: Hub,
    link: Arc<Mutex<LinkState>>,
}

/// The live route and the event socket on one router, `write_timeout_secs = 1`, two live streams.
fn served() -> Served {
    let token = Token::generate().unwrap();
    let registry = Registry(Mutex::default());
    registry.0.lock().unwrap().insert(
        token.id().as_str().to_owned(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Viewer,
        },
    );
    let link = Arc::new(Mutex::new(LinkState::Streaming));
    let app = wardenlens_api::router(
        Arc::new(registry),
        Dir {
            delay: Duration::ZERO,
        },
        Links(Arc::clone(&link)),
        NoStorage,
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    let hub = Hub::default();
    let live = LiveSettings::new(
        hub.clone(),
        limits(|l| {
            l.write_timeout_secs = 1;
            l.max_streams = 2;
            l.max_streams_per_principal = 2;
            l.remote_streams = 2;
            l.remote_streams_per_principal = 2;
        }),
        ShutdownSignal::never(),
    );
    let events = EventSocketSettings::new(4, 2, ShutdownSignal::never(), Arc::new(FixedClock));
    let app = with_event_socket(with_live(app, live), events);
    let (pipes, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        axum::serve(Pipes(rx), app).await.unwrap();
    });
    Served {
        pipes,
        auth: format!("Bearer {}", token.expose()),
        hub,
        link,
    }
}

struct Client {
    io: DuplexStream,
    buf: Vec<u8>,
}

impl Client {
    /// Upgrades `path` over a pipe of `pipe` bytes; returns the client and the status.
    async fn open(s: &Served, path: &str, protocol: bool, pipe: usize) -> (Self, u16) {
        let (mut io, server) = tokio::io::duplex(pipe);
        s.pipes.send(server).unwrap();
        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\nAuthorization: {}\r\n",
            s.auth
        );
        if protocol {
            write!(req, "Sec-WebSocket-Protocol: wardenlens.v1\r\n").unwrap();
        }
        req.push_str("\r\n");
        io.write_all(req.as_bytes()).await.unwrap();
        let mut c = Self {
            io,
            buf: Vec::new(),
        };
        let status = loop {
            if let Some(end) = c.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = c.buf.drain(..end + 4).collect();
                let head = String::from_utf8(head).unwrap();
                let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
                if status != 101 {
                    c.buf.clear();
                }
                break status;
            }
            assert!(c.fill().await, "closed before a reply head");
        };
        (c, status)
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

    /// The next server frame; `None` when the server closed the pipe.
    async fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            if let Some((op, payload, used)) = self.parse() {
                self.buf.drain(..used);
                return Some((op, payload));
            }
            if !self.fill().await {
                return None;
            }
        }
    }

    async fn text(&mut self) -> Value {
        match self.frame().await {
            Some((1, p)) => serde_json::from_slice(&p).unwrap(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    async fn binary(&mut self) -> Vec<u8> {
        match self.frame().await {
            Some((2, p)) => p,
            other => panic!("expected binary, got {other:?}"),
        }
    }

    /// The next event-socket message of `type_`, skipping the others.
    async fn event(&mut self, type_: &str, state: Option<&str>) -> Value {
        for _ in 0..20 {
            let v = self.text().await;
            if v["type"] == type_ && state.is_none_or(|s| v["state"] == s) {
                return v;
            }
        }
        panic!("no {type_} {state:?} message");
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

const LIVE_WS: &str = "/api/v1/cameras/cam-a/live/ws";
const EVENTS_WS: &str = "/api/v1/events/ws";

#[tokio::test(start_paused = true)]
async fn a_stalled_live_socket_is_dropped_while_the_event_socket_and_another_live_socket_go_on() {
    let s = served();
    // Two live sockets (the cap) and one event socket. `slow` has a 4 KiB pipe it never reads.
    let (mut slow, a) = Client::open(&s, LIVE_WS, true, 4096).await;
    let (mut fast, b) = Client::open(&s, LIVE_WS, true, 1 << 20).await;
    let (mut events, e) = Client::open(&s, EVENTS_WS, false, 1 << 20).await;
    assert_eq!((a, b, e), (101, 101, 101));
    assert_eq!(fast.text().await["type"], "init");
    assert_eq!(fast.binary().await, INIT);
    assert_eq!(events.event("hello", None).await["v"], 1);
    events.event("camera_health", Some("streaming")).await;
    assert_eq!(s.hub.open(), 2);
    // The live cap is full: another live socket is refused (and subscribes nothing).
    let (_, full) = Client::open(&s, LIVE_WS, true, 1 << 20).await;
    assert_eq!(
        full, 429,
        "the baseline: the principal holds its two live streams"
    );
    // The slow socket is sent more than its pipe holds; the fast one gets the same.
    s.hub.push(0, big(1, 256 * 1024));
    s.hub.push(1, big(1, 256 * 1024));
    assert_eq!(fast.binary().await.len(), 256 * 1024);
    // Dropped at the 1 s write timeout (not later), its subscription released.
    let t0 = Instant::now();
    loop {
        settle().await;
        if s.hub.open() == 1 {
            break;
        }
        assert!(
            t0.elapsed() <= Duration::from_secs(3),
            "the stalled socket was not dropped"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        t0.elapsed() <= Duration::from_millis(1500),
        "dropped after {:?} with a 1 s write timeout",
        t0.elapsed()
    );
    // Its slot is back: the cap that refused a moment ago takes a new live socket.
    let (mut again, ok) = Client::open(&s, LIVE_WS, true, 1 << 20).await;
    assert_eq!(ok, 101, "the dropped socket still held its slot");
    assert_eq!(again.text().await["type"], "init");
    // The other live socket keeps receiving fragments...
    s.hub.fragment(1, 2);
    assert_eq!(fast.binary().await, fragment(2).bytes.to_vec());
    // ...and the event socket keeps receiving its JSON push.
    *s.link.lock().unwrap() = LinkState::Connecting;
    events.event("camera_health", Some("connecting")).await;
    // The dropped socket was sent no close frame.
    while let Some((op, _)) = slow.frame().await {
        assert_ne!(op, 8, "a close frame after a stalled write");
    }
}
