//! Round-2 adversary tests for the live video WebSocket (#304, ADR 0008 sections 5, 7 and 8),
//! over the public API only, on tokio's paused clock. The served-over-pipes rig and the
//! hand-written RFC 6455 client are the round-1 module's (copied: that module keeps its helpers
//! private). Synthetic data only.
#![allow(dead_code, reason = "a copied client: not every helper is used here")]

use std::fmt::Write as _;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request};
use axum::http::StatusCode;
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

// ---- round 2 ----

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

/// A peer that sends the upgrade request and goes away while the subscribe is still pending (a
/// hub that has no keyframe yet) gives its slot back: by the end of the subscribe wait at the
/// latest (`live.sub_start_secs`, 8 s), and the next request of a cap of one is served.
#[tokio::test(start_paused = true)]
async fn a_peer_gone_during_the_subscribe_wait_gives_its_slots_back() {
    for peer in [LOCAL, REMOTE] {
        let s = capped(|l| {
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        });
        s.rig.hub.hang(true);
        let mut a = ask(0);
        a.peer = Some(peer);
        let c = Client::send_request(&s, &a).await;
        within(Duration::from_secs(1), "subscribing", || {
            s.rig.hub.calls() == 1
        })
        .await;
        drop(c);
        tokio::time::sleep(Duration::from_secs(9)).await;
        settle().await;
        s.rig.hub.hang(false);
        let (_c, r) = Client::open(&s, &a).await;
        assert_eq!(
            r.status, 101,
            "{peer}: the slot of a vanished peer leaked: {}",
            r.head
        );
    }
}

/// How a remote socket ends in [`the_remote_pool_slot_comes_back_on_every_exit_path`].
#[derive(Debug, Clone, Copy)]
enum Exit {
    HubEnd,
    HubGone,
    PeerClose,
    PeerGone,
    DataFrame,
    Oversize,
    NoPong,
    Idle,
}

/// The remote pool's slot is held by the upgraded task and given back however it ends: with a
/// pool of one, a second remote stream of the same principal is served after each way out.
#[tokio::test(start_paused = true)]
async fn the_remote_pool_slot_comes_back_on_every_exit_path() {
    for exit in [
        Exit::HubEnd,
        Exit::HubGone,
        Exit::PeerClose,
        Exit::PeerGone,
        Exit::DataFrame,
        Exit::Oversize,
        Exit::NoPong,
        Exit::Idle,
    ] {
        let s = capped(|l| {
            l.max_streams = 8;
            l.max_streams_per_principal = 8;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
            l.idle_media_secs = 20;
        });
        let mut a = ask(0);
        a.peer = Some(REMOTE);
        let (mut c, r) = Client::open(&s, &a).await;
        assert_eq!(r.status, 101, "{exit:?}");
        c.started().await;
        // The pool is full now.
        let (_x, full) = Client::open(&s, &a).await;
        assert_eq!(
            full.status, 429,
            "{exit:?}: the pool did not count the socket"
        );
        match exit {
            Exit::HubEnd => s.rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted)),
            Exit::HubGone => s.rig.hub.drop_feeds(),
            Exit::PeerClose => c.send(&frame(true, OP_CLOSE, &1000u16.to_be_bytes())).await,
            Exit::DataFrame => c.send(&frame(true, OP_BIN, b"x")).await,
            Exit::Oversize => c.send(&frame(true, OP_BIN, &[0u8; 5000])).await,
            Exit::PeerGone | Exit::NoPong | Exit::Idle => {}
        }
        if matches!(exit, Exit::PeerGone) {
            drop(c);
        } else {
            // Read (never answering a ping) until the server is done.
            let _ = until_close(&mut c).await;
            drop(c);
        }
        within(Duration::from_secs(40), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
        settle().await;
        let (_d, again) = Client::open(&s, &a).await;
        assert_eq!(
            again.status, 101,
            "{exit:?}: the remote pool slot leaked: {}",
            again.head
        );
    }
}

/// Every close on the live socket is bounded by `live.write_timeout_secs` (round-1 fix 6). The
/// echo of a peer's close is a close too: with a 1 s write timeout and a peer that has filled the
/// pipe and does not read, the socket and its slots go within about 1 s.
#[tokio::test(start_paused = true)]
async fn the_echo_of_a_peer_close_is_bounded_by_the_configured_write_timeout() {
    let s = capped(|l| l.write_timeout_secs = 1);
    let mut a = ask(0);
    a.pipe = 4096;
    let (mut c, r) = Client::open(&s, &a).await;
    assert_eq!(r.status, 101);
    c.started().await;
    // Fill the pipe exactly with one whole frame (4-byte header + 4092 bytes).
    s.rig.hub.push(0, big(1, 4092));
    settle().await;
    assert_eq!(s.rig.hub.open(), 1);
    c.send(&frame(true, OP_CLOSE, &1000u16.to_be_bytes())).await;
    let took = within(Duration::from_secs(10), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
    assert!(
        took <= Duration::from_millis(1500),
        "a stalled peer that closed held its stream {took:?} with a 1 s write timeout"
    );
}

/// A peer that never reads is dropped at exactly the configured write timeout, across its range
/// (1 to 30 s): not at the event socket's 5 s, and not later than the bound plus a little.
#[tokio::test(start_paused = true)]
async fn a_never_reading_peer_is_dropped_at_the_configured_write_timeout_across_its_range() {
    for secs in [1u32, 7, 30] {
        let s = capped(|l| l.write_timeout_secs = secs);
        let mut a = ask(0);
        a.pipe = 64;
        let (_c, r) = Client::open(&s, &a).await;
        assert_eq!(r.status, 101);
        let bound = Duration::from_secs(u64::from(secs));
        tokio::time::sleep(bound.checked_sub(Duration::from_millis(100)).unwrap()).await;
        settle().await;
        assert_eq!(
            s.rig.hub.open(),
            1,
            "{secs} s: dropped before the write timeout"
        );
        let took = within(Duration::from_secs(5), "dropped", || s.rig.hub.open() == 0).await;
        assert!(
            took <= Duration::from_millis(1100),
            "{secs} s: dropped {took:?} late"
        );
    }
}

/// An unsolicited pong (allowed by RFC 6455) does not answer a ping sent later: a peer that sent
/// one early and then never answers is still closed `1001` ten seconds after the ping.
#[tokio::test(start_paused = true)]
async fn an_early_unsolicited_pong_does_not_answer_the_next_ping() {
    let s = served_default();
    let (mut c, _) = Client::open(&s, &ask(0)).await;
    let t0 = Instant::now();
    c.started().await;
    c.send(&frame(true, OP_PONG, b"early")).await;
    assert_eq!(c.frame().await.map(|f| f.0), Some(OP_PING));
    assert_eq!(c.close_code().await, Some(1001));
    let at = t0.elapsed();
    assert!(
        at >= Duration::from_secs(30) && at < Duration::from_millis(30_200),
        "{at:?}"
    );
}

/// ADR 0008 section 11: a continuation-fragmented data message closes `1008` when it finishes
/// within the ceiling and `1009` when its fragments add up past 4 KiB, never buffering more; a
/// bare continuation is the library's protocol error. Each way, the slot comes back.
#[tokio::test(start_paused = true)]
async fn fragmented_data_messages_close_1008_or_1009_and_release() {
    // (name, frames, the close code expected; `None`: dropped by the library, any close allowed)
    let mut many = vec![frame(false, OP_TEXT, b"a")];
    for _ in 0..4100 {
        many.push(frame(false, OP_CONT, b"a"));
    }
    many.push(frame(true, OP_CONT, b"a"));
    let table: Vec<Row> = vec![
        (
            "finished within the ceiling",
            vec![frame(false, OP_BIN, b"a"), frame(true, OP_CONT, b"b")],
            Some(1008),
        ),
        (
            "a ping between the fragments",
            vec![
                frame(false, OP_TEXT, b"a"),
                frame(true, OP_PING, b"p"),
                frame(true, OP_CONT, b"b"),
            ],
            Some(1008),
        ),
        ("1-byte fragments past 4 KiB", many, Some(1009)),
        (
            "a bare continuation",
            vec![frame(true, OP_CONT, b"z")],
            None,
        ),
    ];
    for (name, frames, want) in table {
        let s = capped(|l| {
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        });
        let (mut c, r) = Client::open(&s, &ask(0)).await;
        assert_eq!(r.status, 101);
        c.started().await;
        let all: Vec<u8> = frames.concat();
        c.send(&all).await;
        let got = until_close(&mut c).await;
        if let Some(want) = want {
            assert_eq!(got, Some(want), "{name}");
        }
        drop(c);
        within(Duration::from_secs(10), "released", || {
            s.rig.hub.open() == 0
        })
        .await;
        settle().await;
        let (_c, r) = Client::open(&s, &ask(0)).await;
        assert_eq!(r.status, 101, "{name}: the slot leaked");
    }
}

/// A peer that sends its close with the upgrade request, before reading anything (mid-init),
/// gets a close back and releases at once; nothing but the init messages comes before it.
#[tokio::test(start_paused = true)]
async fn a_peer_that_closes_before_reading_the_init_gets_a_close_and_releases() {
    let s = served_default();
    let mut c = Client::send_request(&s, &ask(0)).await;
    c.send(&frame(true, OP_CLOSE, &1000u16.to_be_bytes())).await;
    assert_eq!(c.head().await.status, 101);
    let t0 = Instant::now();
    let code = loop {
        match c.frame().await {
            Some((OP_CLOSE, p)) => break Some(u16::from_be_bytes([p[0], p[1]])),
            Some((OP_TEXT | OP_BIN, _)) => {}
            None => break None,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(code, Some(1000));
    within(Duration::from_secs(10), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
    assert!(t0.elapsed() <= Duration::from_secs(3), "{:?}", t0.elapsed());
}

/// No compression: a client offering `permessage-deflate` is upgraded without it.
#[tokio::test(start_paused = true)]
async fn an_offered_permessage_deflate_is_not_accepted() {
    let s = served_default();
    let mut a = ask(0);
    a.extra = vec![(
        "Sec-WebSocket-Extensions",
        "permessage-deflate; client_max_window_bits",
    )];
    let (mut c, r) = Client::open(&s, &a).await;
    assert_eq!(r.status, 101);
    assert_eq!(r.header("sec-websocket-extensions"), None, "{}", r.head);
    // And the frames carry no RSV1 (compressed) bit.
    c.fill().await;
    assert_eq!(c.buf[0] & 0x70, 0, "a reserved bit is set");
}

/// Mixed transports at the per-principal cap: one HTTP stream and one socket of a principal with
/// a cap of two leave it no third on either transport (`429`, `Retry-After: 5`), while another
/// principal is still served on both; closing the socket frees exactly the one slot.
#[tokio::test(start_paused = true)]
async fn per_principal_limit_and_limit_plus_one_across_transports() {
    let s = capped(|l| {
        l.max_streams = 8;
        l.max_streams_per_principal = 2;
    });
    let http = s.rig.get_as(0, LOCAL, LIVE).await;
    assert_eq!(http.status(), StatusCode::OK);
    let (ws, r) = Client::open(&s, &ask(0)).await;
    assert_eq!(r.status, 101);
    let (_x, third) = Client::open(&s, &ask(0)).await;
    assert_eq!(
        (third.status, third.header("retry-after").as_deref()),
        (429, Some("5"))
    );
    let third_http = s.rig.get_as(0, LOCAL, LIVE).await;
    assert_eq!(third_http.status(), StatusCode::TOO_MANY_REQUESTS);
    let (_y, other) = Client::open(&s, &ask(1)).await;
    assert_eq!(other.status, 101);
    drop(ws);
    within(Duration::from_secs(10), "freed", || s.rig.hub.open() == 2).await;
    let (_z, again) = Client::open(&s, &ask(0)).await;
    assert_eq!(again.status, 101);
    let (_w, over) = Client::open(&s, &ask(0)).await;
    assert_eq!(over.status, 429, "one close freed two slots");
    drop(http);
}

/// Byte identity under a hub restart in the middle of large fragments: the socket's binary
/// messages are the HTTP body's chunks, one for one, up to the end.
#[tokio::test(start_paused = true)]
async fn large_fragments_are_one_message_each_and_byte_identical() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(limits(|_| {}), signal, Duration::ZERO, 1);
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    let mut http = vec![chunk(&mut body).await.unwrap().to_vec()];
    let sizes = [1usize, 125, 126, 65_535, 65_536, 300_000];
    for (i, n) in sizes.iter().enumerate() {
        rig.hub.push(0, big(u64::try_from(i).unwrap() + 1, *n));
        http.push(chunk(&mut body).await.unwrap().to_vec());
    }
    rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    drop(trigger);

    let s = served_default();
    let (mut c, r) = Client::open(&s, &ask(0)).await;
    assert_eq!(r.status, 101);
    assert_eq!(c.text().await["type"], "init");
    let mut ws = vec![c.binary().await];
    for (i, n) in sizes.iter().enumerate() {
        s.rig.hub.push(0, big(u64::try_from(i).unwrap() + 1, *n));
        ws.push(c.binary().await);
    }
    s.rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(c.text().await["reason"], "restarted");
    assert_eq!(c.close_code().await, Some(1000));
    assert_eq!(ws, http);
}

/// Concurrent remote upgrades, all on the wire before any reply is read, against a remote pool of
/// three (two per principal): exactly three are upgraded, every refusal holds nothing, and the
/// pool is whole again once they close.
#[tokio::test(start_paused = true)]
async fn concurrent_remote_upgrades_admit_exactly_the_pool() {
    let s = capped(|l| {
        l.max_streams = 16;
        l.max_streams_per_principal = 8;
        l.remote_streams = 3;
        l.remote_streams_per_principal = 2;
    });
    let mut pending = Vec::new();
    for who in [0usize, 0, 0, 1, 1, 1, 2, 2, 2] {
        let mut a = ask(who);
        a.peer = Some(REMOTE);
        pending.push(Client::send_request(&s, &a).await);
    }
    let mut open = Vec::new();
    let mut refused = Vec::new();
    for mut c in pending {
        let r = c.head().await;
        match r.status {
            101 => open.push(c),
            429 | 503 => {
                assert_eq!(r.header("retry-after").as_deref(), Some("5"));
                refused.push(r.status);
            }
            other => panic!("{other}: {}", r.head),
        }
    }
    assert_eq!(open.len(), 3, "refused {refused:?}");
    settle().await;
    assert_eq!(s.rig.hub.open(), 3, "a refusal subscribed");
    drop(open);
    within(Duration::from_secs(10), "released", || {
        s.rig.hub.open() == 0
    })
    .await;
    let mut again = Vec::new();
    for who in [0usize, 1, 2] {
        let mut a = ask(who);
        a.peer = Some(REMOTE);
        let (c, r) = Client::open(&s, &a).await;
        assert_eq!(r.status, 101, "principal {who}: a pool slot leaked");
        again.push(c);
    }
}
