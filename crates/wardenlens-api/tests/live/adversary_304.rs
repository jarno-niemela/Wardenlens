//! Adversary tests for the live video WebSocket (#304, ADR 0008 sections 5, 7 and 8) over the
//! public API only: `router` + `with_live`, served by `axum::serve` over in-memory pipes on
//! tokio's paused clock, with a hand-written RFC 6455 client. The TCP peer the classifier sees is
//! set per request by a test layer (header `x-test-peer`, removed before the API sees it).
//! Synthetic data only.

use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request};
use axum::http::StatusCode;
use axum::middleware::Next;
use serde_json::{Value, json};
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

// ---- byte identity with HTTP and the close for each end ---------------------------------------

/// How the stream is ended in a run.
#[derive(Clone, Copy, Debug)]
enum Ending {
    Hub(LiveEndReason),
    /// The hub drops the subscription's sender (a hub that went away).
    HubGone,
    Stop,
}

/// The HTTP body for `fragments` then `ending`, as one byte string (wlnd included).
async fn http_body(fragments: u64, ending: Ending) -> Vec<u8> {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(limits(|_| {}), signal, Duration::ZERO, 1);
    let resp = rig.get(LIVE).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    let mut all = chunk(&mut body).await.unwrap().to_vec();
    for seq in 1..=fragments {
        rig.hub.fragment(0, seq);
        all.extend_from_slice(&chunk(&mut body).await.unwrap());
    }
    match ending {
        Ending::Hub(r) => rig.hub.push(0, LiveItem::End(r)),
        Ending::HubGone => rig.hub.drop_feeds(),
        Ending::Stop => trigger.fire(),
    }
    while let Some(c) = chunk(&mut body).await {
        all.extend_from_slice(&c);
    }
    all
}

/// The WebSocket binary bytes, the `end` reason and the close code for the same input.
async fn ws_run(fragments: u64, ending: Ending) -> (Vec<u8>, String, Option<u16>, usize) {
    let (s, trigger) = stoppable();
    let (mut c, r) = Client::open(&s, &ask(0)).await;
    assert_eq!(r.status, 101, "{}", r.head);
    assert_eq!(
        r.header("sec-websocket-protocol").as_deref(),
        Some("wardenlens.v1")
    );
    assert_eq!(c.text().await["type"], "init");
    let mut all = c.binary().await;
    for seq in 1..=fragments {
        s.rig.hub.fragment(0, seq);
        all.extend_from_slice(&c.binary().await);
    }
    match ending {
        Ending::Hub(r) => s.rig.hub.push(0, LiveItem::End(r)),
        Ending::HubGone => s.rig.hub.drop_feeds(),
        Ending::Stop => trigger.fire(),
    }
    let end = c.text().await;
    assert_eq!(end["v"], 1);
    assert_eq!(end["type"], "end");
    let reason = end["reason"].as_str().unwrap().to_owned();
    let code = c.close_code().await;
    // Answer the close so the server's close wait ends at once.
    c.send(&frame(true, OP_CLOSE, &code.unwrap_or(1000).to_be_bytes()))
        .await;
    within(Duration::from_secs(10), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
    (all, reason, code, s.rig.hub.open())
}

/// ADR 0008 section 5: the WebSocket carries the same init and fragment bytes as the HTTP body,
/// for every way a stream ends; the `end` reason is the `wlnd` code's name, and each end has its
/// close code (`1013` lagged, `1001` shutdown, `1000` otherwise).
#[tokio::test(start_paused = true)]
async fn every_end_carries_the_http_bytes_the_wlnd_reason_and_its_close_code() {
    let table: &[(Ending, u8, &str, u16)] = &[
        (Ending::Hub(LiveEndReason::Restarted), 1, "restarted", 1000),
        (Ending::Hub(LiveEndReason::Lagged), 2, "lagged", 1013),
        (
            Ending::Hub(LiveEndReason::SourceLost),
            3,
            "source_lost",
            1000,
        ),
        (Ending::HubGone, 3, "source_lost", 1000),
        (Ending::Stop, 5, "shutdown", 1001),
    ];
    for &(ending, code, reason, close) in table {
        for fragments in [0u64, 1, 5] {
            let http = http_body(fragments, ending).await;
            let (ws, got_reason, got_close, open) = ws_run(fragments, ending).await;
            let (media, tail) = http.split_at(http.len() - 9);
            assert_eq!(tail, wlnd(code).as_ref(), "{ending:?}: HTTP wlnd");
            assert_eq!(ws, media, "{ending:?} x {fragments}: bytes differ");
            assert_eq!(got_reason, reason, "{ending:?}: end reason");
            assert_eq!(got_close, Some(close), "{ending:?}: close code");
            assert_eq!(open, 0);
        }
    }
}

/// Keyframes mode: the `init` message names it and the bytes are still the hub's.
#[tokio::test(start_paused = true)]
async fn keyframes_mode_and_the_main_stream_are_named_and_served() {
    let s = served_default();
    let (mut io, server) = tokio::io::duplex(1 << 20);
    s.pipes.send(server).unwrap();
    let req = format!(
        "GET {WS}?stream=main&mode=keyframes HTTP/1.1\r\nHost: t\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\nAuthorization: {}\r\nSec-WebSocket-Protocol: wardenlens.v1\r\nx-test-peer: {LOCAL}\r\n\r\n",
        s.rig.auth[0]
    );
    io.write_all(req.as_bytes()).await.unwrap();
    let mut c = Client {
        io,
        buf: Vec::new(),
    };
    assert_eq!(c.head().await.status, 101);
    assert_eq!(
        c.text().await,
        json!({"v":1,"type":"init","mime":"video/mp4; codecs=\"avc1.42001e\"","width":640,"height":360,"stream":"main","mode":"keyframes"})
    );
    assert_eq!(c.binary().await, INIT);
}

// ---- the remote pool -------------------------------------------------------------------------

/// `live.remote_streams = 0` (its documented minimum, which forces the per-principal key to 0)
/// means no remote stream at all. The PR's own test says such a pool "refuses every remote client
/// (503)": the pool is full for everyone. A `429` instead tells the client that this principal
/// "already holds its share" (the documented meaning of 429) while it holds nothing, and a client
/// that follows ADR 0008's 429 rule backs off and retries for ever.
#[tokio::test(start_paused = true)]
async fn a_remote_pool_of_zero_answers_503_not_429() {
    let s = served(
        limits(|l| {
            l.remote_streams = 0;
            l.remote_streams_per_principal = 0;
        }),
        ShutdownSignal::never(),
    );
    let mut a = ask(0);
    a.peer = Some(REMOTE);
    let (_c, r) = Client::open(&s, &a).await;
    assert_eq!(
        (r.status, r.header("retry-after").as_deref()),
        (503, Some("5")),
        "{}",
        r.head
    );
    assert_eq!(s.rig.hub.calls(), 0, "a refused upgrade subscribed");
}

/// The class is decided on the upgrade request: every remote peer or forwarding header lands in
/// the remote pool (full here: `503`), every local peer is outside it (`101`).
#[tokio::test(start_paused = true)]
async fn the_upgrade_is_classed_by_peer_and_forwarding_headers() {
    type Case<'a> = (&'a str, Option<&'a str>, &'a [(&'a str, &'a str)], u16);
    let s = served(
        limits(|l| {
            l.max_streams = 32;
            l.max_streams_per_principal = 16;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    // Principal 2 fills the pool from a public address.
    let mut filler = ask(2);
    filler.peer = Some(REMOTE);
    let (_held, r) = Client::open(&s, &filler).await;
    assert_eq!(r.status, 101);
    let table: &[Case<'_>] = &[
        ("loopback", Some("127.0.0.1:1"), &[], 101),
        ("rfc1918 10/8", Some("10.1.2.3:1"), &[], 101),
        ("rfc1918 192.168/16", Some("192.168.1.5:1"), &[], 101),
        ("rfc1918 172.16/12", Some("172.31.255.1:1"), &[], 101),
        ("link-local v4", Some("169.254.1.1:1"), &[], 101),
        ("v6 loopback", Some("[::1]:1"), &[], 101),
        ("v6 ula", Some("[fd00::1]:1"), &[], 101),
        ("v6 link-local", Some("[fe80::1]:1"), &[], 101),
        ("v4-mapped loopback", Some("[::ffff:127.0.0.1]:1"), &[], 101),
        ("v4-mapped public", Some("[::ffff:203.0.113.9]:1"), &[], 503),
        ("public v4", Some("203.0.113.9:1"), &[], 503),
        ("cgnat / tailnet v4", Some("100.64.0.1:1"), &[], 503),
        ("tailnet v6", Some("[fd7a:115c:a1e0::1]:1"), &[], 503),
        ("global v6", Some("[2001:db8::1]:1"), &[], 503),
        ("no peer at all", None, &[], 503),
        (
            "loopback + forwarded",
            Some("127.0.0.1:1"),
            &[("Forwarded", "for=10.0.0.1")],
            503,
        ),
        (
            "loopback + x-real-ip",
            Some("127.0.0.1:1"),
            &[("X-Real-IP", "10.0.0.1")],
            503,
        ),
        (
            "loopback + x-forwarded-for local",
            Some("127.0.0.1:1"),
            &[("X-Forwarded-For", "192.168.1.5")],
            503,
        ),
    ];
    for &(name, peer, extra, want) in table {
        let mut a = ask(0);
        a.peer = peer;
        a.extra = extra.to_vec();
        let (c, r) = Client::open(&s, &a).await;
        assert_eq!(r.status, want, "{name}: {}", r.head);
        drop(c);
        within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 1
        })
        .await;
    }
}

// ---- the caps across transports ---------------------------------------------------------------

/// At the global cap reached by `WebSocket`s alone, an HTTP request is `503` and a WebSocket one too;
/// a refused HTTP request does not subscribe; closing one socket frees exactly one slot.
#[tokio::test(start_paused = true)]
async fn limit_and_limit_plus_one_across_transports() {
    let s = served(
        limits(|l| {
            l.max_streams = 2;
            l.max_streams_per_principal = 2;
            l.remote_streams = 2;
            l.remote_streams_per_principal = 2;
        }),
        ShutdownSignal::never(),
    );
    let (a, ra) = Client::open(&s, &ask(0)).await;
    let mut remote = ask(1);
    remote.peer = Some(REMOTE);
    let (b, rb) = Client::open(&s, &remote).await;
    assert_eq!((ra.status, rb.status), (101, 101));
    let http = s.rig.get_as(2, LOCAL, LIVE).await;
    assert_eq!(http.status(), StatusCode::SERVICE_UNAVAILABLE);
    let (_c, rc) = Client::open(&s, &ask(2)).await;
    assert_eq!(rc.status, 503);
    assert_eq!(s.rig.hub.calls(), 2, "a refusal subscribed");
    drop(b);
    within(Duration::from_secs(10), "one freed", || {
        s.rig.hub.open() == 1
    })
    .await;
    let http = s.rig.get_as(2, LOCAL, LIVE).await;
    assert_eq!(http.status(), StatusCode::OK, "the freed slot");
    let (_d, rd) = Client::open(&s, &ask(2)).await;
    assert_eq!(rd.status, 503, "two slots freed by one close");
    drop((a, http));
}

/// `HEAD`, `POST` and a missing subprotocol take nothing and subscribe nothing.
#[tokio::test(start_paused = true)]
async fn refusals_before_the_upgrade_subscribe_nothing() {
    let s = served(
        limits(|l| {
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    for (method, protocol, want) in [
        ("HEAD", Some("wardenlens.v1"), 405),
        ("POST", Some("wardenlens.v1"), 405),
        ("GET", None, 400),
        ("GET", Some("wardenlens.v2"), 400),
        ("GET", Some("Wardenlens.V1"), 400),
    ] {
        let mut a = ask(0);
        a.method = method;
        a.protocol = protocol;
        let (_c, r) = Client::open(&s, &a).await;
        assert_eq!(r.status, want, "{method} {protocol:?}");
    }
    assert_eq!(s.rig.hub.calls(), 0);
    // Two header lines, one of them ours (RFC 6455 allows either form), and a list: both accepted.
    for extra in [
        vec![("Sec-WebSocket-Protocol", "wardenlens.v1")],
        vec![("Sec-WebSocket-Protocol", "chat, wardenlens.v1")],
    ] {
        let mut a = ask(0);
        a.protocol = Some("chat");
        a.extra = extra;
        let (c, r) = Client::open(&s, &a).await;
        assert_eq!(r.status, 101, "{}", r.head);
        assert_eq!(
            r.header("sec-websocket-protocol").as_deref(),
            Some("wardenlens.v1")
        );
        drop(c);
        within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
    }
}

// ---- release on every exit path -----------------------------------------------------------------

/// A peer that sends the request and goes away before reading anything (mid-init) releases the
/// slot and the subscription; the next stream of a cap of one is served.
#[tokio::test(start_paused = true)]
async fn a_peer_gone_before_reading_the_init_releases_everything() {
    for pipe in [16usize, 1 << 20] {
        let s = served(
            limits(|l| {
                l.max_streams = 1;
                l.max_streams_per_principal = 1;
                l.remote_streams = 1;
                l.remote_streams_per_principal = 1;
            }),
            ShutdownSignal::never(),
        );
        let mut a = ask(0);
        a.pipe = pipe;
        let c = Client::send_request(&s, &a).await;
        within(Duration::from_secs(1), "subscribed", || {
            s.rig.hub.open() == 1
        })
        .await;
        drop(c);
        let took = within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
        assert!(took <= Duration::from_secs(6), "pipe {pipe}: {took:?}");
        let (_c, r) = Client::open(&s, &ask(0)).await;
        assert_eq!(r.status, 101, "pipe {pipe}: the slot leaked");
    }
}

/// A peer that takes the `101` and then never reads and never closes, on a pipe too small for the
/// `init` text, is dropped at the write timeout (5 s), not before, and without a close frame.
/// (The `101` itself is written by hyper before the session starts; a stall there is the accept
/// loop's write stall, #344, not this route's.)
#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_the_init_is_dropped_at_the_write_timeout() {
    let s = served_default();
    let mut a = ask(0);
    a.pipe = 64;
    let (mut c, r) = Client::open(&s, &a).await;
    assert_eq!(r.status, 101);
    let t0 = Instant::now();
    tokio::time::sleep(Duration::from_millis(4900)).await;
    settle().await;
    assert_eq!(s.rig.hub.open(), 1, "dropped before the write timeout");
    within(Duration::from_secs(2), "dropped", || s.rig.hub.open() == 0).await;
    assert!(t0.elapsed() <= Duration::from_secs(7));
    // Whatever was queued is read now: no close frame among it.
    while let Some((op, _)) = c.frame().await {
        assert_ne!(op, OP_CLOSE, "a stalled peer got a close frame");
    }
}

/// A slow reader of a large fragment is dropped at the write timeout without a close frame while a
/// second socket on the same hub keeps streaming.
#[tokio::test(start_paused = true)]
async fn a_stalled_reader_is_cut_and_the_other_socket_streams_on() {
    let s = served_default();
    let mut slow = ask(0);
    slow.pipe = 4096;
    let (mut a, ra) = Client::open(&s, &slow).await;
    let (mut b, rb) = Client::open(&s, &ask(1)).await;
    assert_eq!((ra.status, rb.status), (101, 101));
    a.started().await;
    b.started().await;
    s.rig.hub.push(0, big(1, 256 * 1024));
    s.rig.hub.push(1, big(1, 256 * 1024));
    assert_eq!(b.binary().await.len(), 256 * 1024);
    within(Duration::from_secs(7), "the slow one dropped", || {
        s.rig.hub.open() == 1
    })
    .await;
    s.rig.hub.fragment(1, 2);
    assert_eq!(b.binary().await, fragment(2).bytes.to_vec());
    let mut seen = 0usize;
    while let Some((op, p)) = a.frame().await {
        assert_ne!(op, OP_CLOSE, "a close frame after a stalled write");
        seen += p.len();
    }
    assert!(seen < 256 * 1024, "the whole fragment arrived: {seen}");
}

// ---- liveness on paused time ------------------------------------------------------------------

/// The server pings at 20 s after the start; a peer that does not answer is closed `1001` 10 s
/// later, and its slot and subscription are released.
#[tokio::test(start_paused = true)]
async fn an_unanswered_ping_closes_1001_ten_seconds_later() {
    let s = served_default();
    let (mut c, r) = Client::open(&s, &ask(0)).await;
    assert_eq!(r.status, 101);
    let t0 = Instant::now();
    c.started().await;
    let (op, _) = c.frame().await.unwrap();
    let ping_at = t0.elapsed();
    assert_eq!(op, OP_PING);
    assert!(
        ping_at >= Duration::from_secs(20) && ping_at < Duration::from_millis(20_100),
        "{ping_at:?}"
    );
    assert_eq!(c.close_code().await, Some(1001));
    let close_at = t0.elapsed();
    assert!(
        close_at >= Duration::from_secs(30) && close_at < Duration::from_millis(30_100),
        "{close_at:?}"
    );
    c.send(&frame(true, OP_CLOSE, &1001u16.to_be_bytes())).await;
    within(Duration::from_secs(5), "released", || s.rig.hub.open() == 0).await;
}

/// A peer that answers every ping stays open for many intervals with no media flowing other than
/// fragments that keep the idle bound away.
#[tokio::test(start_paused = true)]
async fn answered_pings_keep_the_socket_across_many_intervals() {
    let s = served_default();
    let (mut c, _) = Client::open(&s, &ask(0)).await;
    c.started().await;
    let mut seq = 0u64;
    let mut pings = 0;
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(200) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        seq += 1;
        s.rig.hub.fragment(0, seq);
        loop {
            match c.frame().await {
                Some((OP_PING, p)) => {
                    pings += 1;
                    c.send(&frame(true, OP_PONG, &p)).await;
                }
                Some((OP_BIN, _)) => break,
                other => panic!("at {:?}: {other:?}", t0.elapsed()),
            }
        }
    }
    assert!(pings >= 9, "{pings}");
    assert_eq!(s.rig.hub.open(), 1);
}

// ---- hostile peers ------------------------------------------------------------------------------

/// A ping with the largest legal payload (125 bytes) is answered with the same pong and does not
/// end the stream.
#[tokio::test(start_paused = true)]
async fn a_maximum_ping_is_answered_and_the_stream_goes_on() {
    let s = served_default();
    let (mut c, _) = Client::open(&s, &ask(0)).await;
    c.started().await;
    let payload = [0x5a_u8; 125];
    c.send(&frame(true, OP_PING, &payload)).await;
    assert_eq!(c.frame().await, Some((OP_PONG, payload.to_vec())));
    s.rig.hub.fragment(0, 1);
    assert_eq!(c.binary().await, fragment(1).bytes.to_vec());
}

/// A control frame over 125 bytes (a protocol error) or a fragmented ping ends the socket and
/// releases its slot and subscription; it is never answered with a pong.
#[tokio::test(start_paused = true)]
async fn an_oversize_or_fragmented_ping_ends_the_socket_and_releases() {
    for bad in [
        frame(true, OP_PING, &[1u8; 126]),
        frame(true, OP_PING, &[1u8; 4000]),
        frame(false, OP_PING, b"x"),
    ] {
        let s = served(
            limits(|l| {
                l.max_streams = 1;
                l.max_streams_per_principal = 1;
                l.remote_streams = 1;
                l.remote_streams_per_principal = 1;
            }),
            ShutdownSignal::never(),
        );
        let (mut c, _) = Client::open(&s, &ask(0)).await;
        c.started().await;
        c.send(&bad).await;
        match c.frame().await {
            None | Some((OP_CLOSE, _)) => {}
            other => panic!("{other:?}"),
        }
        within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
        let (_c, r) = Client::open(&s, &ask(0)).await;
        assert_eq!(r.status, 101, "the slot leaked");
    }
}

/// A data frame sent before the client read anything (mid-init) closes `1008` and releases.
#[tokio::test(start_paused = true)]
async fn a_data_frame_sent_before_reading_the_init_closes_1008() {
    for opcode in [OP_TEXT, OP_BIN] {
        let s = served_default();
        let mut c = Client::send_request(&s, &ask(0)).await;
        c.send(&frame(true, opcode, b"hi")).await;
        assert_eq!(c.head().await.status, 101);
        let code = loop {
            match c.frame().await {
                Some((OP_CLOSE, p)) => break u16::from_be_bytes([p[0], p[1]]),
                Some((OP_TEXT | OP_BIN, _)) => {}
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(code, 1008);
        c.send(&frame(true, OP_CLOSE, &1008u16.to_be_bytes())).await;
        within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
    }
}

/// A peer close mid-stream is answered with a close and releases at once (no 2 s wait for more).
#[tokio::test(start_paused = true)]
async fn a_peer_close_is_echoed_and_releases() {
    let s = served_default();
    let (mut c, _) = Client::open(&s, &ask(0)).await;
    c.started().await;
    c.send(&frame(true, OP_CLOSE, &1000u16.to_be_bytes())).await;
    assert_eq!(c.close_code().await, Some(1000));
    within(Duration::from_secs(3), "released", || s.rig.hub.open() == 0).await;
}

/// The stop fired while a subscribe is still pending ends with `503` or a `shutdown` end, never a
/// socket that keeps streaming.
#[tokio::test(start_paused = true)]
async fn a_stop_before_the_upgrade_completes_still_ends_the_socket() {
    let (s, trigger) = stoppable();
    trigger.fire();
    let (mut client, reply) = Client::open(&s, &ask(0)).await;
    if reply.status == 101 {
        assert_eq!(client.text().await["type"], "init");
        loop {
            match client.frame().await {
                Some((OP_TEXT, p)) => {
                    let v: Value = serde_json::from_slice(&p).unwrap();
                    assert_eq!(v["reason"], "shutdown");
                }
                Some((OP_BIN, _)) => {}
                Some((OP_CLOSE, p)) => {
                    assert_eq!(u16::from_be_bytes([p[0], p[1]]), 1001);
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
    }
    client
        .send(&frame(true, OP_CLOSE, &1001u16.to_be_bytes()))
        .await;
    within(Duration::from_secs(10), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
}

// ---- the write timeout on every send ------------------------------------------------------------

/// The session's contract: every send is under `live.write_timeout_secs`, and a peer that does not
/// take one is dropped at that bound. The `1008` close for a client data frame is a send too: with
/// `live.write_timeout_secs = 1` and a peer that does not read, the socket (and its subscription
/// and slots) must go within about 1 s, not at the event socket's fixed 5 s send timeout.
#[tokio::test(start_paused = true)]
async fn the_policy_close_is_bounded_by_the_configured_write_timeout() {
    let s = served(
        limits(|l| l.write_timeout_secs = 1),
        ShutdownSignal::never(),
    );
    let mut a = ask(0);
    a.pipe = 4096;
    let (mut c, r) = Client::open(&s, &a).await;
    assert_eq!(r.status, 101);
    c.started().await;
    // Fill the pipe exactly with one whole frame (4-byte header + 4092 bytes): its send completes,
    // so the session is idle and reads the next inbound frame; the close cannot be written.
    s.rig.hub.push(0, big(1, 4092));
    settle().await;
    assert_eq!(s.rig.hub.open(), 1);
    c.send(&frame(true, OP_TEXT, b"x")).await;
    let took = within(Duration::from_secs(10), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
    assert!(
        took <= Duration::from_millis(1500),
        "a stalled peer held its stream {took:?} with a 1 s write timeout"
    );
}

/// The same for the close that follows an `end`: sent under the configured bound.
#[tokio::test(start_paused = true)]
async fn the_end_close_is_bounded_by_the_configured_write_timeout() {
    let s = served(
        limits(|l| l.write_timeout_secs = 30),
        ShutdownSignal::never(),
    );
    let (mut c, _) = Client::open(&s, &ask(0)).await;
    c.started().await;
    s.rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    assert_eq!(c.text().await["reason"], "lagged");
    assert_eq!(c.close_code().await, Some(1013));
    // The peer never answers the close: the server stops waiting after its close wait.
    let took = within(Duration::from_secs(40), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
    assert!(took <= Duration::from_secs(3), "{took:?}");
}

// ---- the check order of the caps --------------------------------------------------------------

/// ADR 0008 section 6 rule 4 and section 7: per-principal caps (`429`) before global caps (`503`).
/// A remote request of a principal already at its live per-principal cap, while the remote pool
/// is full of other principals, is over a per-principal cap: `429`. (The PR checks the remote
/// pool's global cap before the live per-principal cap, a listed deviation.)
#[tokio::test(start_paused = true)]
async fn a_principal_at_its_live_cap_gets_429_even_when_the_remote_pool_is_full() {
    let s = served(
        limits(|l| {
            l.max_streams = 8;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    let (_local, r0) = Client::open(&s, &ask(0)).await;
    let mut other = ask(1);
    other.peer = Some(REMOTE);
    let (_remote, r1) = Client::open(&s, &other).await;
    assert_eq!((r0.status, r1.status), (101, 101));
    let mut again = ask(0);
    again.peer = Some(REMOTE);
    let (_c, r) = Client::open(&s, &again).await;
    assert_eq!(r.status, 429, "{}", r.head);
}
