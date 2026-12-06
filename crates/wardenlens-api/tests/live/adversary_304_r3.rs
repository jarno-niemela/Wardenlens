//! Round-3 adversary tests for the live video WebSocket (#304, ADR 0008 sections 5, 7 and 8),
//! over the public API only, on tokio's paused clock. The served-over-pipes rig and the
//! hand-written RFC 6455 client are the round-2 module's (copied: that module keeps its helpers
//! private). Synthetic data only.
#![allow(dead_code, reason = "a copied client: not every helper is used here")]

use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request};
use axum::middleware::Next;
use serde_json::Value;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::sync::mpsc;
use tokio::time::Instant;
use wardenlens_api::{ShutdownSignal, ShutdownTrigger, shutdown_channel};
use wardenlens_core::live::{LiveEndReason, LiveFragment, LiveItem, LiveLimits};

use super::support::*;

const WS: &str = "/api/v1/cameras/cam-a/live/ws";
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const OP_TEXT: u8 = 1;
const OP_BIN: u8 = 2;
const OP_CLOSE: u8 = 8;
const OP_PING: u8 = 9;
const OP_PONG: u8 = 10;
const HOUR: Duration = Duration::from_secs(3600);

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

/// Moves the test header `x-test-peer` into `ConnectInfo`, as the accept loop would set it.
async fn peer_from_header(mut req: Request, next: Next) -> axum::response::Response {
    if let Some(v) = req.headers_mut().remove("x-test-peer") {
        let addr: SocketAddr = v.to_str().unwrap().parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
    }
    next.run(req).await
}

struct Served {
    rig: Rig,
    pipes: mpsc::UnboundedSender<DuplexStream>,
}

fn serve(rig: Rig) -> Served {
    let app: Router = rig
        .app
        .clone()
        .layer(axum::middleware::from_fn(peer_from_header));
    let (pipes, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        axum::serve(Pipes(rx), app).await.unwrap();
    });
    Served { rig, pipes }
}

fn served(limits: LiveLimits, shutdown: ShutdownSignal) -> Served {
    serve(rig_full(limits, shutdown, Duration::ZERO, 3))
}

fn served_default() -> Served {
    served(limits(|_| {}), ShutdownSignal::never())
}

fn stoppable() -> (Served, ShutdownTrigger) {
    let (trigger, signal) = shutdown_channel();
    (served(limits(|_| {}), signal), trigger)
}

// ---- a hand-written client ------------------------------------------------------------------

#[derive(Clone)]
struct Ask<'a> {
    method: &'a str,
    who: usize,
    peer: Option<&'a str>,
    protocol: Option<&'a str>,
    extra: Vec<(&'a str, &'a str)>,
    pipe: usize,
}

fn ask(who: usize) -> Ask<'static> {
    Ask {
        method: "GET",
        who,
        peer: Some(LOCAL),
        protocol: Some("wardenlens.v1"),
        extra: Vec::new(),
        pipe: 1 << 20,
    }
}

struct Client {
    io: DuplexStream,
    buf: Vec<u8>,
}

struct Reply {
    status: u16,
    head: String,
}

impl Reply {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().find_map(|l| {
            let (k, v) = l.split_once(": ")?;
            k.eq_ignore_ascii_case(name).then(|| v.to_owned())
        })
    }
}

fn frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut f = vec![(u8::from(fin) << 7) | opcode];
    let len = payload.len();
    if len < 126 {
        f.push(0x80 | u8::try_from(len).unwrap());
    } else {
        f.push(0x80 | 0x7e);
        f.extend_from_slice(&u16::try_from(len).unwrap().to_be_bytes());
    }
    let mask = [0x12, 0x34, 0x56, 0x78];
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

impl Client {
    /// Writes the upgrade request on a new pipe; reads nothing.
    async fn send_request(s: &Served, a: &Ask<'_>) -> Self {
        let (mut io, server) = tokio::io::duplex(a.pipe);
        s.pipes.send(server).unwrap();
        let mut req = format!(
            "{} {WS} HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\nAuthorization: {}\r\n",
            a.method, s.rig.auth[a.who]
        );
        if let Some(p) = a.protocol {
            write!(req, "Sec-WebSocket-Protocol: {p}\r\n").unwrap();
        }
        if let Some(p) = a.peer {
            write!(req, "x-test-peer: {p}\r\n").unwrap();
        }
        for (k, v) in &a.extra {
            write!(req, "{k}: {v}\r\n").unwrap();
        }
        req.push_str("\r\n");
        io.write_all(req.as_bytes()).await.unwrap();
        Self {
            io,
            buf: Vec::new(),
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

    async fn head(&mut self) -> Reply {
        loop {
            if let Some(end) = self.buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                let head = String::from_utf8(head).unwrap();
                let status = head.split(' ').nth(1).unwrap().parse().unwrap();
                if status != 101 {
                    // Not a socket: drop any body.
                    self.buf.clear();
                }
                return Reply { status, head };
            }
            assert!(self.fill().await, "closed before a reply head");
        }
    }

    async fn open(s: &Served, a: &Ask<'_>) -> (Self, Reply) {
        let mut c = Self::send_request(s, a).await;
        let r = c.head().await;
        (c, r)
    }

    fn parse(&self) -> Option<(u8, Vec<u8>, usize)> {
        let b0 = *self.buf.first()?;
        let b1 = *self.buf.get(1)?;
        assert_eq!(b1 & 0x80, 0, "a masked server frame");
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
            Some((OP_TEXT, p)) => serde_json::from_slice(&p).unwrap(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    async fn binary(&mut self) -> Vec<u8> {
        match self.frame().await {
            Some((OP_BIN, p)) => p,
            other => panic!("expected binary, got {other:?}"),
        }
    }

    async fn close_code(&mut self) -> Option<u16> {
        match self.frame().await {
            Some((OP_CLOSE, p)) => Some(u16::from_be_bytes([p[0], p[1]])),
            None => None,
            other => panic!("expected a close, got {other:?}"),
        }
    }

    async fn send(&mut self, bytes: &[u8]) {
        let _ = self.io.write_all(bytes).await;
    }

    /// Takes the `init` text and the init segment.
    async fn started(&mut self) {
        assert_eq!(self.text().await["type"], "init");
        assert_eq!(self.binary().await, INIT);
    }
}

/// Lets time pass and every ready task run until `cond` holds, at most `limit` of paused time.
async fn within(limit: Duration, what: &str, cond: impl Fn() -> bool) -> Duration {
    let t0 = Instant::now();
    loop {
        settle().await;
        if cond() {
            return t0.elapsed();
        }
        assert!(t0.elapsed() <= limit, "not within {limit:?}: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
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

// ---- round 2 helpers ----

const OP_CONT: u8 = 0;

/// A case name, the frames the peer sends and the close it should get.
type Row = (&'static str, Vec<Vec<u8>>, Option<u16>);

fn capped(f: impl FnOnce(&mut wardenlens_core::live::LiveLimitsInput)) -> Served {
    served(limits(f), ShutdownSignal::never())
}

/// Reads frames until the server's close or the end of the pipe: the close code, if any.
async fn until_close(c: &mut Client) -> Option<u16> {
    loop {
        match c.frame().await {
            Some((OP_CLOSE, p)) => return Some(u16::from_be_bytes([p[0], p[1]])),
            Some(_) => {}
            None => return None,
        }
    }
}

// ---- round 3 ----

/// How the server starts a close in [`a_server_close_the_peer_does_not_echo_is_bounded_by_the_write_timeout`].
#[derive(Debug, Clone, Copy)]
enum Start {
    /// A client data frame: `1008`.
    DataFrame,
    /// A frame over the 4 KiB ceiling: `1009`.
    Oversize,
    /// No pong for 10 s after a ping: `1001`.
    NoPong,
}

/// Round 3 bounded the echo wait of a *peer-started* close by `limit.min(CLOSE_WAIT)`, so that
/// with `live.write_timeout_secs = 1` nothing on the live socket waits longer than about 1 s. A
/// *server-started* close (`1008`, `1009`, `1001` no pong) to a peer that reads it but never
/// echoes it is the same wait: it must be bounded the same way. The subscription is held by the
/// feed until the task returns, so `hub.open()` shows when the task let go.
#[tokio::test(start_paused = true)]
#[ignore = "#543: close_within drains for a fixed CLOSE_WAIT"]
async fn a_server_close_the_peer_does_not_echo_is_bounded_by_the_write_timeout() {
    for start in [Start::DataFrame, Start::Oversize, Start::NoPong] {
        let s = capped(|l| l.write_timeout_secs = 1);
        let (mut c, r) = Client::open(&s, &ask(0)).await;
        assert_eq!(r.status, 101, "{start:?}");
        c.started().await;
        match start {
            Start::DataFrame => c.send(&frame(true, OP_TEXT, b"x")).await,
            Start::Oversize => c.send(&frame(true, OP_BIN, &[0u8; 5000])).await,
            Start::NoPong => {}
        }
        // Read up to the server's close (never answering a ping), then neither echo nor go.
        let code = until_close(&mut c).await;
        assert!(code.is_some(), "{start:?}: no close frame");
        let t0 = Instant::now();
        within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
        let took = t0.elapsed();
        assert!(
            took <= Duration::from_millis(1500),
            "{start:?} (close {code:?}): the task held its subscription {took:?} after its close \
             with a 1 s write timeout"
        );
        drop(c);
    }
}

/// The same for the close after an `end`: the subscription goes before the end is delivered, but
/// the live slot is held by the task until its close wait is over. With a cap of one and a 1 s
/// write timeout, the next stream must be admitted within about 1 s of the close.
#[tokio::test(start_paused = true)]
#[ignore = "#543: close_within drains for a fixed CLOSE_WAIT"]
async fn the_slot_after_an_unechoed_end_close_comes_back_within_the_write_timeout() {
    let s = capped(|l| {
        l.write_timeout_secs = 1;
        l.max_streams = 1;
        l.max_streams_per_principal = 1;
        l.remote_streams = 1;
        l.remote_streams_per_principal = 1;
    });
    let (mut c, r) = Client::open(&s, &ask(0)).await;
    assert_eq!(r.status, 101);
    c.started().await;
    s.rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(c.text().await["reason"], "restarted");
    assert_eq!(c.close_code().await, Some(1000));
    let t0 = Instant::now();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    settle().await;
    let (_d, again) = Client::open(&s, &ask(0)).await;
    assert_eq!(
        again.status,
        101,
        "the slot was still held {:?} after the close with a 1 s write timeout: {}",
        t0.elapsed(),
        again.head
    );
    drop(c);
}

/// Malformed peer closes (a 1-byte payload, a reserved code, a reason that is not UTF-8, a
/// fragmented close) end the socket one way or another, and every one gives its slots back.
#[tokio::test(start_paused = true)]
async fn malformed_peer_closes_end_the_socket_and_release() {
    let rows: Vec<(&str, Vec<u8>)> = vec![
        ("one-byte payload", frame(true, OP_CLOSE, &[3])),
        ("code 1005", frame(true, OP_CLOSE, &1005u16.to_be_bytes())),
        ("code 999", frame(true, OP_CLOSE, &999u16.to_be_bytes())),
        ("code 5000", frame(true, OP_CLOSE, &5000u16.to_be_bytes())),
        (
            "invalid utf-8 reason",
            frame(true, OP_CLOSE, &[0x03, 0xe8, 0xff, 0xfe]),
        ),
        (
            "fragmented close",
            frame(false, OP_CLOSE, &1000u16.to_be_bytes()),
        ),
        ("over 125 bytes", frame(true, OP_CLOSE, &[0x03; 200])),
    ];
    for (name, bytes) in rows {
        let s = capped(|l| {
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        });
        let (mut c, r) = Client::open(&s, &ask(0)).await;
        assert_eq!(r.status, 101, "{name}");
        c.started().await;
        c.send(&bytes).await;
        let _ = until_close(&mut c).await;
        drop(c);
        within(Duration::from_secs(10), name, || s.rig.hub.open() == 0).await;
        settle().await;
        let (_d, again) = Client::open(&s, &ask(0)).await;
        assert_eq!(again.status, 101, "{name}: the slot leaked");
    }
}

/// A peer that floods pings and never reads (so every pong backs up) on a silent camera is still
/// dropped in bounded time: at the latest the next server ping cannot be written and the write
/// timeout drops it (20 s + 5 s), and the media idle bound would end it anyway.
#[tokio::test(start_paused = true)]
async fn a_ping_flooding_peer_that_never_reads_is_dropped_in_bounded_time() {
    let s = served_default();
    let mut a = ask(0);
    a.pipe = 4096;
    let (c, r) = Client::open(&s, &a).await;
    assert_eq!(r.status, 101);
    let (mut rd, mut wr) = tokio::io::split(c.io);
    let ping = frame(true, OP_PING, &[0x55; 125]);
    let flood = tokio::spawn(async move {
        for _ in 0..100_000 {
            if wr.write_all(&ping).await.is_err() {
                break;
            }
        }
        wr
    });
    let took = within(Duration::from_secs(120), "dropped", || {
        s.rig.hub.open() == 0
    })
    .await;
    assert!(took <= Duration::from_secs(27), "held {took:?}");
    flood.abort();
    let mut sink = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), rd.read_to_end(&mut sink)).await;
}

/// The idle bound is about media, not traffic: a peer that answers every ping (and sends its own
/// pongs) on a camera that sends nothing still gets `end` `source_lost` and `1000` at the idle
/// bound, not the ping cadence, and never `1001`.
#[tokio::test(start_paused = true)]
async fn a_chatty_peer_on_a_silent_camera_still_ends_source_lost_at_the_idle_bound() {
    let s = capped(|l| l.idle_media_secs = 45);
    let (mut c, r) = Client::open(&s, &ask(0)).await;
    assert_eq!(r.status, 101);
    let t0 = Instant::now();
    c.started().await;
    loop {
        match c.frame().await {
            Some((OP_PING, p)) => c.send(&frame(true, OP_PONG, &p)).await,
            Some((OP_TEXT, p)) => {
                let end: Value = serde_json::from_slice(&p).unwrap();
                assert_eq!(end["reason"], "source_lost");
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    let at = t0.elapsed();
    assert!(
        at >= Duration::from_secs(45) && at < Duration::from_millis(45_500),
        "{at:?}"
    );
    assert_eq!(c.close_code().await, Some(1000));
}
