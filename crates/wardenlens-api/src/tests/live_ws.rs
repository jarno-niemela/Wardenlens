//! The live video WebSocket over a real accept loop on loopback (#304): the route, its refusals,
//! the transport rule, the shared caps and the bytes, against the same fake hub the HTTP route
//! tests use. The session loop's timing (ping, idle, write timeout, stop) is tested over a fake
//! wire with a paused clock in `live::ws::tests`; nothing here waits on real time, every wait is
//! on a condition.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::too_many_lines,
    reason = "test fixtures over synthetic data; a panic is a failing test"
)]

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::http::header;
use axum::serve::ListenerExt as _;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt as _;
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveFragment, LiveItem, LiveLimits, Mode, Stream,
};
use wardenlens_core::mp4box::{SliceSource, summarize};

use super::live::{
    LIVE, Rig, chunk, init_segment, limits, live_fragment, request_from, rig, rig_with, until, wlnd,
};
use crate::connection::connection_control;
use crate::{LiveSettings, ShutdownSignal, with_live};

const WS: &str = "/api/v1/cameras/cam-a/live/ws";
const MIME: &str = "video/mp4; codecs=\"avc1.42001e\"";

// ---- a minimal client -----------------------------------------------------------------------

async fn serve(app: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // No Nagle: with it a small frame sent while the previous one is unacknowledged waits for the
    // peer's delayed ACK, a timer of the kernel's own, which a paused test clock cannot move.
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    addr
}

/// What the client sends besides the request line and the upgrade headers.
#[derive(Clone, Default)]
struct Opts<'a> {
    auth: Option<&'a str>,
    /// The subprotocol the client offers; `None` offers none.
    protocol: Option<&'a str>,
    extra: Vec<(&'a str, &'a str)>,
}

impl<'a> Opts<'a> {
    fn bearer(auth: &'a str) -> Self {
        Self {
            auth: Some(auth),
            protocol: Some("wardenlens.v1"),
            extra: Vec::new(),
        }
    }

    /// A client that reached the server through a tunnel: the forwarding header makes it `Remote`
    /// (ADR 0008 section 8 rule 1).
    fn remote(mut self) -> Self {
        self.extra.push(("X-Forwarded-For", "203.0.113.7"));
        self
    }
}

struct Client {
    stream: TcpStream,
    buf: Vec<u8>,
}

struct Reply {
    status: u16,
    head: String,
    client: Client,
}

impl Reply {
    fn header(&self, name: &str) -> Option<&str> {
        let prefix = format!("{name}: ");
        self.head.lines().find_map(|l| {
            l.to_ascii_lowercase()
                .starts_with(&prefix)
                .then(|| &l[prefix.len()..])
        })
    }
}

async fn request(addr: SocketAddr, method: &str, uri: &str, o: &Opts<'_>) -> Reply {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!(
        "{method} {uri} HTTP/1.1\r\nHost: test\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    );
    if let Some(a) = o.auth {
        write!(req, "Authorization: {a}\r\n").unwrap();
    }
    if let Some(p) = o.protocol {
        write!(req, "Sec-WebSocket-Protocol: {p}\r\n").unwrap();
    }
    for (k, v) in &o.extra {
        write!(req, "{k}: {v}\r\n").unwrap();
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    let end = loop {
        let mut chunk = [0_u8; 4096];
        let n = stream.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before a reply head");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let head = String::from_utf8(buf[..end].to_vec()).unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head,
        client: Client {
            stream,
            buf: buf[end..].to_vec(),
        },
    }
}

async fn upgrade(addr: SocketAddr, uri: &str, o: &Opts<'_>) -> Reply {
    request(addr, "GET", uri, o).await
}

impl Client {
    async fn fill(&mut self, n: usize) -> bool {
        while self.buf.len() < n {
            let mut chunk = vec![0_u8; 64 * 1024];
            let got = self.stream.read(&mut chunk).await.unwrap_or(0);
            if got == 0 {
                return false;
            }
            self.buf.extend_from_slice(&chunk[..got]);
        }
        true
    }

    /// The next server frame (opcode, payload); `None` when the server closed the connection.
    async fn frame(&mut self) -> Option<(u8, Vec<u8>)> {
        if !self.fill(2).await {
            return None;
        }
        let opcode = self.buf[0] & 0x0f;
        assert_eq!(self.buf[0] & 0x80, 0x80, "a fragmented server frame");
        assert_eq!(self.buf[1] & 0x80, 0, "a masked server frame");
        let (len, header) = match self.buf[1] & 0x7f {
            126 => {
                assert!(self.fill(4).await);
                (
                    usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]])),
                    4,
                )
            }
            127 => {
                assert!(self.fill(10).await);
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.buf[2..10]);
                (usize::try_from(u64::from_be_bytes(b)).unwrap(), 10)
            }
            n => (usize::from(n), 2),
        };
        assert!(
            self.fill(header + len).await,
            "the connection ended inside a frame"
        );
        let payload = self.buf[header..header + len].to_vec();
        self.buf.drain(..header + len);
        Some((opcode, payload))
    }

    /// The next whole server frame already received, without waiting; `None` when there is none.
    fn try_frame(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            if self.buf.len() >= 2 {
                let (len, header) = match self.buf[1] & 0x7f {
                    126 if self.buf.len() >= 4 => (
                        usize::from(u16::from_be_bytes([self.buf[2], self.buf[3]])),
                        4,
                    ),
                    127 if self.buf.len() >= 10 => {
                        let mut b = [0u8; 8];
                        b.copy_from_slice(&self.buf[2..10]);
                        (usize::try_from(u64::from_be_bytes(b)).unwrap(), 10)
                    }
                    126 | 127 => (usize::MAX, 0),
                    n => (usize::from(n), 2),
                };
                if header != 0 && self.buf.len() >= header + len {
                    let opcode = self.buf[0] & 0x0f;
                    let payload = self.buf[header..header + len].to_vec();
                    self.buf.drain(..header + len);
                    return Some((opcode, payload));
                }
            }
            let mut chunk = vec![0_u8; 64 * 1024];
            match self.stream.try_read(&mut chunk) {
                Ok(n) if n > 0 => self.buf.extend_from_slice(&chunk[..n]),
                _ => return None,
            }
        }
    }

    async fn text(&mut self) -> Value {
        match self.frame().await {
            Some((1, p)) => serde_json::from_slice(&p).unwrap(),
            other => panic!("expected a text frame, got {other:?}"),
        }
    }

    async fn binary(&mut self) -> Vec<u8> {
        match self.frame().await {
            Some((2, p)) => p,
            other => panic!("expected a binary frame, got {other:?}"),
        }
    }

    async fn expect_close(&mut self, code: u16) {
        match self.frame().await {
            Some((8, p)) => assert_eq!(u16::from_be_bytes([p[0], p[1]]), code),
            other => panic!("expected a close {code}, got {other:?}"),
        }
    }

    /// A masked client frame (the mask is all zero, which is a legal mask).
    async fn send(&mut self, opcode: u8, payload: &[u8]) {
        let mut f = vec![0x80 | opcode];
        match payload.len() {
            n if n < 126 => f.push(0x80 | u8::try_from(n).unwrap()),
            n => {
                f.push(0x80 | 0x7e);
                f.extend_from_slice(&u16::try_from(n).unwrap().to_be_bytes());
            }
        }
        f.extend_from_slice(&[0, 0, 0, 0]);
        f.extend_from_slice(payload);
        // The server may already have dropped the connection (after a `1009`): not an error.
        let _ = self.stream.write_all(&f).await;
    }
}

/// The rig's app, served.
async fn served(rig: &Rig) -> SocketAddr {
    serve(rig.app.clone()).await
}

fn init_text(stream: &str, mode: &str) -> Value {
    json!({"v":1,"type":"init","mime":MIME,"width":640,"height":360,"stream":stream,"mode":mode})
}

// ---- the stream -----------------------------------------------------------------------------

/// Criterion 1: a socket gets the init text, the init segment, then fragments that parse with
/// `core::mp4box`; the bytes are those the HTTP route serves for the same hub input.
#[tokio::test]
async fn the_socket_serves_the_bytes_the_http_route_serves_for_the_same_hub_input() {
    let rig = rig();
    let addr = served(&rig).await;
    // HTTP is the subscription 0, the WebSocket the subscription 1: one hub, two transports.
    let mut http = rig
        .get(&format!("{LIVE}?stream=main&mode=keyframes"))
        .await
        .into_body();
    let mut r = upgrade(
        addr,
        &format!("{WS}?stream=main&mode=keyframes"),
        &Opts::bearer(&rig.auth[0]),
    )
    .await;
    assert_eq!(r.status, 101, "{}", r.head);
    assert_eq!(r.header("sec-websocket-protocol"), Some("wardenlens.v1"));
    assert_eq!(r.client.text().await, init_text("main", "keyframes"));
    let mut ws_bytes = vec![r.client.binary().await];
    let mut http_bytes = vec![chunk(&mut http).await.unwrap().to_vec()];
    assert_eq!(
        ws_bytes[0],
        init_segment(),
        "binary message 1 is ftyp and moov"
    );
    for seq in 1..=3u32 {
        rig.fake.fragment(0, seq);
        rig.fake.fragment(1, seq);
        http_bytes.push(chunk(&mut http).await.unwrap().to_vec());
        ws_bytes.push(r.client.binary().await);
        assert_eq!(
            ws_bytes[seq as usize],
            live_fragment(seq).bytes,
            "a message is a fragment"
        );
    }
    assert_eq!(
        ws_bytes, http_bytes,
        "the transports served different bytes"
    );
    // Init and fragments are a file `core::mp4box` accepts, with three samples.
    let all = ws_bytes.concat();
    assert_eq!(summarize(&mut SliceSource(&all)).unwrap().frame_count, 3);
    assert_eq!(
        rig.fake.calls(),
        vec![
            ("cam-a".to_owned(), Stream::Main, Mode::Keyframes),
            ("cam-a".to_owned(), Stream::Main, Mode::Keyframes)
        ],
        "one hub subscription each, with the same query"
    );
    // The same end on both: `wlnd` 1 over HTTP, `end` `restarted` and `1000` over the socket.
    rig.fake.push(0, LiveItem::End(LiveEndReason::Restarted));
    rig.fake.push(1, LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(chunk(&mut http).await.unwrap(), wlnd(1));
    assert_eq!(
        r.client.text().await,
        json!({"v":1,"type":"end","reason":"restarted"})
    );
    r.client.expect_close(1000).await;
}

/// The camera, stream and mode follow the HTTP route's defaults: `sub` when the camera has one,
/// else `main`, and the `init` message says which.
#[tokio::test]
async fn the_default_stream_and_mode_are_named_in_the_init_message() {
    let rig = rig();
    let addr = served(&rig).await;
    let rows = [
        ("/api/v1/cameras/cam-a/live/ws", "sub", "all"),
        ("/api/v1/cameras/cam-a/live/ws?stream=main", "main", "all"),
        ("/api/v1/cameras/cam-b/live/ws", "main", "all"),
        (
            "/api/v1/cameras/cam-b/live/ws?mode=keyframes",
            "main",
            "keyframes",
        ),
    ];
    for (uri, stream, mode) in rows {
        let mut r = upgrade(addr, uri, &Opts::bearer(&rig.auth[0])).await;
        assert_eq!(r.status, 101, "{uri}");
        assert_eq!(r.client.text().await, init_text(stream, mode), "{uri}");
    }
}

/// A stream whose `mime` is over 1024 bytes (what `live-ws.schema.json` allows) is refused before
/// the upgrade (`500`) and holds nothing; 1024 bytes upgrades.
#[tokio::test]
async fn an_init_mime_over_1024_bytes_is_500_and_holds_nothing() {
    for (len, want) in [(1024usize, 101u16), (1025, 500), (5000, 500)] {
        let rig = rig();
        *rig.fake.0.mime.lock().unwrap() = Some("a".repeat(len));
        let addr = served(&rig).await;
        let r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
        assert_eq!(r.status, want, "{len}");
        if want == 500 {
            until("released", || {
                rig.settings.open_streams() == 0 && rig.fake.open() == 0
            })
            .await;
        }
    }
}

// ---- refusals -------------------------------------------------------------------------------

/// Every way to be refused before the upgrade: the status, and nothing held afterwards.
#[tokio::test]
async fn every_refusal_before_the_upgrade_holds_no_slot_and_no_subscription() {
    let rig = rig();
    let addr = served(&rig).await;
    let ok = Opts::bearer(&rig.auth[0]);
    let long = format!("{WS}?stream={}", "m".repeat(300));
    let rows: Vec<(&str, String, Opts<'_>, u16)> = vec![
        (
            "no credential",
            WS.into(),
            Opts {
                protocol: Some("wardenlens.v1"),
                ..Opts::default()
            },
            401,
        ),
        (
            "a bad token",
            WS.into(),
            Opts::bearer("Bearer garbage"),
            401,
        ),
        (
            "no subprotocol",
            WS.into(),
            Opts {
                protocol: None,
                ..ok.clone()
            },
            400,
        ),
        (
            "another subprotocol",
            WS.into(),
            Opts {
                protocol: Some("wardenlens.v2"),
                ..ok.clone()
            },
            400,
        ),
        (
            "a bad id",
            "/api/v1/cameras/BAD_ID/live/ws".into(),
            ok.clone(),
            400,
        ),
        (
            "an unknown camera",
            "/api/v1/cameras/cam-z/live/ws".into(),
            ok.clone(),
            404,
        ),
        (
            "sub of a camera without one",
            "/api/v1/cameras/cam-b/live/ws?stream=sub".into(),
            ok.clone(),
            404,
        ),
        ("a bad stream", format!("{WS}?stream=both"), ok.clone(), 400),
        ("a bad mode", format!("{WS}?mode=%00"), ok.clone(), 400),
        (
            "a duplicate key",
            format!("{WS}?mode=all&mode=all"),
            ok.clone(),
            400,
        ),
        ("an unknown key", format!("{WS}?token=x"), ok.clone(), 400),
        ("a long query", long, ok.clone(), 400),
    ];
    for (name, uri, opts, want) in rows {
        let r = upgrade(addr, &uri, &opts).await;
        assert_eq!(r.status, want, "{name}: {}", r.head);
        assert_eq!(rig.settings.open_streams(), 0, "{name}: took a slot");
        assert_eq!(rig.fake.open(), 0, "{name}: subscribed");
    }
    assert!(
        rig.fake.calls().is_empty(),
        "a refused request reached the hub"
    );
    // An ordinary GET that is not an upgrade is refused too.
    let mut s = TcpStream::connect(addr).await.unwrap();
    let get = format!(
        "GET {WS} HTTP/1.1\r\nHost: test\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
        rig.auth[0]
    );
    s.write_all(get.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    assert!(out.starts_with("HTTP/1.1 4"), "{out}");
    assert_eq!(rig.settings.open_streams(), 0);
}

/// Criterion 5: a viewer is allowed, an unauthenticated caller is refused, a revoked token too,
/// and `HEAD` and the other methods are `405`.
#[tokio::test]
async fn a_viewer_is_allowed_and_everyone_else_is_refused() {
    let rig = rig();
    let addr = served(&rig).await;
    let mut ok = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(ok.status, 101);
    assert_eq!(ok.client.text().await["type"], "init");
    // A bearer client may omit `Origin`, and a token in the URL is never a credential.
    let url_token = upgrade(
        addr,
        &format!("{WS}?access_token=x"),
        &Opts {
            protocol: Some("wardenlens.v1"),
            ..Opts::default()
        },
    )
    .await;
    assert_eq!(url_token.status, 401);
    for method in ["HEAD", "POST", "PUT", "DELETE"] {
        let r = request(addr, method, WS, &Opts::bearer(&rig.auth[0])).await;
        assert_eq!(r.status, 405, "{method}");
    }
    assert_eq!(rig.fake.calls().len(), 1, "a refused request subscribed");
    assert_eq!(rig.settings.open_streams(), 1);
}

/// A revoked token is refused `401` and subscribes nothing (the same router, a store that holds one
/// revoked and one good token).
#[tokio::test]
async fn a_revoked_token_is_401_and_a_good_one_still_upgrades() {
    use super::{FakeDirectory, FakeStatus, FakeStorage, FakeStore};
    let store = FakeStore::default();
    let (revoked, good) = (
        crate::token::Token::generate().unwrap(),
        crate::token::Token::generate().unwrap(),
    );
    store.add(&revoked, true);
    store.add(&good, false);
    let fake = super::live::Fake::default();
    let settings = LiveSettings::new(fake.clone(), limits(|_| {}), ShutdownSignal::never());
    let app = crate::build(
        std::sync::Arc::new(store),
        FakeDirectory {
            cameras: vec![super::live::camera("cam-a", Some("/sub"))],
            ..FakeDirectory::default()
        },
        FakeStatus::default(),
        FakeStorage::default(),
        super::FakeLister::default(),
        wardenlens_core::storage::MemorySegmentFiles::new(),
        crate::LIMITS,
    );
    let addr = serve(with_live(app, settings)).await;
    let bad = format!("Bearer {}", revoked.expose());
    assert_eq!(upgrade(addr, WS, &Opts::bearer(&bad)).await.status, 401);
    assert_eq!(fake.calls().len(), 0, "a revoked token subscribed");
    let ok = format!("Bearer {}", good.expose());
    assert_eq!(upgrade(addr, WS, &Opts::bearer(&ok)).await.status, 101);
}

/// A router with no live settings refuses every upgrade `503`, fail closed.
#[tokio::test]
async fn a_router_without_live_settings_refuses_503() {
    use super::{FakeDirectory, FakeStatus, FakeStorage, FakeStore};
    let store = FakeStore::default();
    let token = crate::token::Token::generate().unwrap();
    store.add(&token, false);
    let app = crate::build(
        std::sync::Arc::new(store),
        FakeDirectory {
            cameras: vec![super::live::camera("cam-a", Some("/sub"))],
            ..FakeDirectory::default()
        },
        FakeStatus::default(),
        FakeStorage::default(),
        super::FakeLister::default(),
        wardenlens_core::storage::MemorySegmentFiles::new(),
        crate::LIMITS,
    );
    let addr = serve(app).await;
    let auth = format!("Bearer {}", token.expose());
    let r = upgrade(addr, WS, &Opts::bearer(&auth)).await;
    assert_eq!(r.status, 503);
}

/// Every subscribe failure has the HTTP route's answer, and holds nothing.
#[tokio::test]
async fn every_subscribe_failure_has_the_http_routes_answer() {
    let rows = [
        (LiveError::NoSuchCamera, 404),
        (LiveError::NoSuchStream, 404),
        (LiveError::CodecUnsupported, 422),
        (LiveError::BFramesUnsupported, 422),
        (LiveError::SourceUnavailable, 503),
        (LiveError::ShuttingDown, 503),
    ];
    for (error, want) in rows {
        let rig = rig();
        *rig.fake.0.error.lock().unwrap() = Some(error);
        let addr = served(&rig).await;
        let r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
        assert_eq!(r.status, want, "{error:?}");
        if want == 503 {
            assert_eq!(r.header("retry-after"), Some("5"), "{error:?}");
        }
        until("released", || rig.settings.open_streams() == 0).await;
    }
}

// ---- the local or remote rule ---------------------------------------------------------------

/// Criterion 2, the table of ADR 0008 section 8: `{Local, Remote} x {http, ws}`. A `Remote`
/// client may not use HTTP (`403 transport_not_allowed`); every other cell is allowed. A `Local`
/// client's WebSocket takes no slot of the remote pool, a `Remote` client's takes one.
#[tokio::test]
async fn the_transport_rule_for_each_class() {
    #[derive(Clone, Copy, Debug)]
    enum Via {
        Http,
        Ws,
    }
    // (client class is remote, transport, expected status, remote-pool slots held, live slots)
    let rows = [
        (false, Via::Http, 200u16, 0usize, 1usize),
        (true, Via::Http, 403, 0, 0),
        (false, Via::Ws, 101, 0, 1),
        (true, Via::Ws, 101, 1, 1),
    ];
    for (remote, via, want, pool, live) in rows {
        let rig = rig();
        let addr = served(&rig).await;
        let opts = if remote {
            Opts::bearer(&rig.auth[0]).remote()
        } else {
            Opts::bearer(&rig.auth[0])
        };
        // Keep what the cell opens alive while the counters are read.
        let (status, _keep): (u16, Box<dyn std::any::Any>) = match via {
            Via::Http => {
                let from = if remote {
                    "8.8.8.8:50000"
                } else {
                    "127.0.0.1:50000"
                };
                let resp = rig
                    .app
                    .clone()
                    .oneshot(request_from(LIVE, Some(&rig.auth[0]), from))
                    .await
                    .unwrap();
                let status = resp.status().as_u16();
                if remote {
                    assert_eq!(
                        crate::tests::body_string(resp).await,
                        r#"{"error":"transport_not_allowed"}"#,
                        "the answer names the rule"
                    );
                    (status, Box::new(()))
                } else {
                    (status, Box::new(resp))
                }
            }
            Via::Ws => {
                let r = upgrade(addr, WS, &opts).await;
                (r.status, Box::new(r))
            }
        };
        assert_eq!(status, want, "remote={remote} {via:?}");
        assert_eq!(
            rig.settings.open_remote_streams(),
            pool,
            "remote={remote} {via:?}"
        );
        assert_eq!(rig.settings.open_streams(), live, "remote={remote} {via:?}");
    }
}

/// A forwarding header from the (untrusted) loopback peer makes the request `Remote` for HTTP as
/// well, the classifier being the one place the class is decided.
#[tokio::test]
async fn a_forwarded_request_is_remote_for_both_transports() {
    let rig = rig();
    let mut req = request_from(LIVE, Some(&rig.auth[0]), "127.0.0.1:50000");
    req.headers_mut().insert(
        "x-forwarded-for",
        header::HeaderValue::from_static("198.51.100.1"),
    );
    let resp = rig.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

// ---- the caps -------------------------------------------------------------------------------

/// What opens a stream: the HTTP route or the socket, for principal 0 or 1.
enum Open {
    Http(usize),
    Ws(usize),
}

enum Held {
    #[expect(
        dead_code,
        reason = "held for its drop: the stream is open while this lives"
    )]
    Http(axum::http::Response<axum::body::Body>),
    #[expect(
        dead_code,
        reason = "held for its drop: the stream is open while this lives"
    )]
    Ws(Client),
}

async fn open(rig: &Rig, addr: SocketAddr, how: &Open) -> Result<Held, (u16, Option<String>)> {
    match how {
        Open::Http(who) => {
            let resp = rig
                .app
                .clone()
                .oneshot(request_from(LIVE, Some(&rig.auth[*who]), "127.0.0.1:50000"))
                .await
                .unwrap();
            if resp.status() == StatusCode::OK {
                Ok(Held::Http(resp))
            } else {
                let after = resp
                    .headers()
                    .get(header::RETRY_AFTER)
                    .map(|v| v.to_str().unwrap().to_owned());
                Err((resp.status().as_u16(), after))
            }
        }
        Open::Ws(who) => {
            let r = upgrade(addr, WS, &Opts::bearer(&rig.auth[*who])).await;
            if r.status == 101 {
                Ok(Held::Ws(r.client))
            } else {
                Err((r.status, r.header("retry-after").map(str::to_owned)))
            }
        }
    }
}

/// Criterion 4: the per-principal and global caps are one counter for both transports. Whatever
/// mix of HTTP and WebSocket streams fills a cap, the next request of either kind is refused, with
/// the per-principal answer first.
#[tokio::test]
async fn the_caps_are_one_counter_for_both_transports() {
    use Open::{Http, Ws};
    // (what fills the caps, what is then refused and how)
    let fills: Vec<(&str, Vec<Open>)> = vec![
        ("http then ws", vec![Http(0), Ws(0)]),
        ("ws then http", vec![Ws(0), Http(0)]),
        ("ws and ws", vec![Ws(0), Ws(0)]),
        ("http and http", vec![Http(0), Http(0)]),
    ];
    for (name, fill) in fills {
        let rig = rig_with(
            limits(|l| {
                l.max_streams = 3;
                l.max_streams_per_principal = 2;
                l.remote_streams = 3;
                l.remote_streams_per_principal = 2;
            }),
            ShutdownSignal::never(),
        );
        let addr = served(&rig).await;
        let mut held = Vec::new();
        for how in &fill {
            held.push(
                open(&rig, addr, how)
                    .await
                    .unwrap_or_else(|e| panic!("{name}: {e:?}")),
            );
        }
        assert_eq!(rig.settings.open_streams(), 2, "{name}");
        // Principal 0 is at its cap: `429` for the next of either transport.
        for next in [Http(0), Ws(0)] {
            let refused = open(&rig, addr, &next)
                .await
                .err()
                .unwrap_or_else(|| panic!("{name}"));
            assert_eq!(refused, (429, Some("5".to_owned())), "{name}");
        }
        // Principal 1 takes the last global slot, whichever transport holds the others.
        held.push(
            open(&rig, addr, &Ws(1))
                .await
                .unwrap_or_else(|e| panic!("{name}: {e:?}")),
        );
        assert_eq!(rig.settings.open_streams(), 3, "{name}");
        for next in [Http(1), Ws(1)] {
            let refused = open(&rig, addr, &next)
                .await
                .err()
                .unwrap_or_else(|| panic!("{name}"));
            assert_eq!(
                refused,
                (503, Some("5".to_owned())),
                "{name}: the global cap"
            );
        }
        assert_eq!(
            rig.settings.open_streams(),
            3,
            "{name}: a refusal took a slot"
        );
        assert_eq!(rig.fake.open(), 3, "{name}: a refusal subscribed");
        // Closing a stream of either transport frees exactly one slot.
        drop(held.remove(0));
        until("a slot freed", || rig.settings.open_streams() == 2).await;
        assert!(open(&rig, addr, &Ws(1)).await.is_ok(), "{name}");
        drop(held);
    }
}

/// The remote pool (`live.remote_streams`, `live.remote_streams_per_principal`, ADR 0008 section
/// 7): per-principal `429`, global `503`, both `Retry-After: 5`; a refusal holds nothing in either
/// pool; a `Local` client is outside the pool; closing frees the slot of both.
#[tokio::test]
async fn the_remote_pool_caps_remote_clients_only_and_a_refusal_holds_nothing() {
    let rig = rig_with(
        limits(|l| {
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    let addr = served(&rig).await;
    let remote = |who: usize| Opts::bearer(&rig.auth[who]).remote();
    let first = upgrade(addr, WS, &remote(0)).await;
    assert_eq!(first.status, 101);
    assert_eq!(
        (
            rig.settings.open_remote_streams(),
            rig.settings.open_streams()
        ),
        (1, 1)
    );
    // The same principal: per-principal first. Another one: the pool is full.
    let again = upgrade(addr, WS, &remote(0)).await;
    assert_eq!(
        (again.status, again.header("retry-after")),
        (429, Some("5"))
    );
    let other = upgrade(addr, WS, &remote(1)).await;
    assert_eq!(
        (other.status, other.header("retry-after")),
        (503, Some("5"))
    );
    assert_eq!(
        (
            rig.settings.open_remote_streams(),
            rig.settings.open_streams()
        ),
        (1, 1)
    );
    assert_eq!(rig.fake.open(), 1, "a refusal subscribed");
    // A local client (WebSocket or HTTP) is not in the pool and is still served.
    let local = upgrade(addr, WS, &Opts::bearer(&rig.auth[1])).await;
    assert_eq!(local.status, 101);
    let local_http = rig.get_as(1, LIVE).await;
    assert_eq!(local_http.status(), StatusCode::OK);
    assert_eq!(
        (
            rig.settings.open_remote_streams(),
            rig.settings.open_streams()
        ),
        (1, 3)
    );
    // Closing the remote stream frees its slot in both pools, and the pool serves the next.
    drop(first);
    until("both slots freed", || {
        (
            rig.settings.open_remote_streams(),
            rig.settings.open_streams(),
        ) == (0, 2)
    })
    .await;
    assert_eq!(upgrade(addr, WS, &remote(1)).await.status, 101);
    drop((local, local_http));
}

/// A remote pool of zero refuses every remote client (`503`) and nobody else.
#[tokio::test]
async fn a_remote_pool_of_zero_refuses_remote_clients_only() {
    // A pool of zero, and a pool whose per-principal share is zero: both closed.
    for (total, per) in [(0, 0), (4, 0)] {
        let rig = rig_with(
            limits(|l| {
                l.remote_streams = total;
                l.remote_streams_per_principal = per;
            }),
            ShutdownSignal::never(),
        );
        let addr = served(&rig).await;
        let r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0]).remote()).await;
        // The pool is closed: `503`, never the per-principal `429` (a retry cannot help).
        assert_eq!(
            (r.status, r.header("retry-after")),
            (503, Some("5")),
            "{total}/{per}"
        );
        assert_eq!(rig.settings.open_streams(), 0);
        assert_eq!(
            upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await.status,
            101
        );
    }
}

/// A remote request refused by the live cap after the pool took its slot gives the pool slot back.
#[tokio::test]
async fn a_remote_request_refused_by_the_live_cap_gives_back_its_pool_slot() {
    let rig = rig_with(
        limits(|l| {
            l.max_streams = 1;
            l.max_streams_per_principal = 1;
            l.remote_streams = 1;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    let addr = served(&rig).await;
    let local = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(local.status, 101);
    let r = upgrade(addr, WS, &Opts::bearer(&rig.auth[1]).remote()).await;
    assert_eq!((r.status, r.header("retry-after")), (503, Some("5")));
    assert_eq!(
        rig.settings.open_remote_streams(),
        0,
        "the pool slot leaked"
    );
    assert_eq!(rig.settings.open_streams(), 1);
    drop(local);
}

/// WebSocket streams are separate connections: they take no slot of an HTTP connection's
/// media-stream budget, even one that is full (ADR 0008 section 4).
#[tokio::test]
async fn a_socket_takes_nothing_from_the_connections_media_budget() {
    let rig = rig();
    let (control, _end) = connection_control(Duration::from_secs(120));
    let guards: Vec<_> = (0..10)
        .map(|_| control.media().try_live(12, 10).unwrap())
        .collect();
    assert_eq!(control.media().counts(), (10, 10));
    let app = rig.app.clone().layer(axum::middleware::from_fn(
        move |mut req: axum::extract::Request, next: axum::middleware::Next| {
            let control = control.clone();
            async move {
                req.extensions_mut().insert(control);
                next.run(req).await
            }
        },
    ));
    let addr = serve(app).await;
    let r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(
        r.status, 101,
        "a full HTTP budget refused a socket: {}",
        r.head
    );
    drop(guards);
}

// ---- the credential and the stop ------------------------------------------------------------

/// A client's data frame closes `1008` and releases the subscription and the slots.
#[tokio::test]
async fn a_client_data_frame_closes_1008_and_releases_everything() {
    let rig = rig();
    let addr = served(&rig).await;
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0]).remote()).await;
    assert_eq!(r.status, 101);
    assert_eq!(r.client.text().await["type"], "init");
    assert_eq!(r.client.binary().await, init_segment());
    r.client.send(1, b"hello").await;
    r.client.expect_close(1008).await;
    r.client.send(8, &1000u16.to_be_bytes()).await;
    until("released", || {
        rig.settings.open_streams() == 0
            && rig.settings.open_remote_streams() == 0
            && rig.fake.open() == 0
    })
    .await;
}

/// A frame over the 4 KiB ceiling is `1009` (not buffered further).
#[tokio::test]
async fn a_frame_over_4_kib_closes_1009() {
    let rig = rig();
    let addr = served(&rig).await;
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.client.text().await["type"], "init");
    r.client.send(2, &vec![0u8; 4097]).await;
    loop {
        match r.client.frame().await {
            Some((8, p)) => {
                assert_eq!(u16::from_be_bytes([p[0], p[1]]), 1009);
                break;
            }
            Some((2, _)) => {}
            other => panic!("{other:?}"),
        }
    }
    until("released", || {
        rig.settings.open_streams() == 0 && rig.fake.open() == 0
    })
    .await;
}

/// The service stop ends a socket `end` `shutdown` and `1001`, on a real socket.
#[tokio::test]
async fn the_service_stop_closes_1001_on_a_real_socket() {
    let (trigger, signal) = crate::shutdown_channel();
    let rig = rig_with(
        LiveLimits::new(wardenlens_core::live::LiveLimitsInput::default()).unwrap(),
        signal,
    );
    let addr = served(&rig).await;
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.client.text().await["type"], "init");
    assert_eq!(r.client.binary().await, init_segment());
    trigger.fire();
    assert_eq!(
        r.client.text().await,
        json!({"v":1,"type":"end","reason":"shutdown"})
    );
    r.client.expect_close(1001).await;
    r.client.send(8, &1001u16.to_be_bytes()).await;
    until("released", || {
        rig.settings.open_streams() == 0 && rig.fake.open() == 0
    })
    .await;
}

/// A maximum-size fragment goes through end to end (the write buffer holds one), and one byte
/// more is `1011`, never sent.
#[tokio::test]
async fn a_maximum_fragment_is_delivered_and_one_byte_more_is_1011() {
    const MAX: usize = 8 * 1024 * 1024 + 4 * 1024;
    let big =
        |n: usize| LiveItem::Fragment(LiveFragment::new(1, 0, 1, true, Bytes::from(vec![5u8; n])));
    let rig = rig();
    let addr = served(&rig).await;
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.client.text().await["type"], "init");
    assert_eq!(r.client.binary().await, init_segment());
    rig.fake.push(0, big(MAX));
    let got = r.client.binary().await;
    assert_eq!((got.len(), got[0], got[MAX - 1]), (MAX, 5, 5));
    rig.fake.push(0, big(MAX + 1));
    r.client.expect_close(1011).await;
    r.client.send(8, &1011u16.to_be_bytes()).await;
    until("released", || {
        rig.settings.open_streams() == 0 && rig.fake.open() == 0
    })
    .await;
}

/// The inbound ceiling is 4 KiB exactly: a 4096-byte data frame is a policy violation (`1008`),
/// one byte more is too big (`1009`).
#[tokio::test]
async fn the_inbound_ceiling_is_4096_bytes() {
    for (len, code) in [(4096usize, 1008u16), (4097, 1009)] {
        let rig = rig();
        let addr = served(&rig).await;
        let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
        assert_eq!(r.client.text().await["type"], "init");
        assert_eq!(r.client.binary().await, init_segment());
        r.client.send(2, &vec![0u8; len]).await;
        r.client.expect_close(code).await;
        r.client.send(8, &code.to_be_bytes()).await;
        until("released", || rig.fake.open() == 0).await;
    }
}

/// A client frame that is not masked is the library's protocol error, not a data frame of ours
/// (`accept_unmasked_frames` is false): never `1008`, and the socket is released.
#[tokio::test]
async fn an_unmasked_client_frame_is_refused_by_the_library() {
    let rig = rig();
    let addr = served(&rig).await;
    let mut r = upgrade(addr, WS, &Opts::bearer(&rig.auth[0])).await;
    assert_eq!(r.client.text().await["type"], "init");
    assert_eq!(r.client.binary().await, init_segment());
    // FIN + text, length 5, no mask bit.
    r.client
        .stream
        .write_all(&[0x81, 5, b'h', b'e', b'l', b'l', b'o'])
        .await
        .unwrap();
    loop {
        match r.client.frame().await {
            None => break,
            Some((8, p)) => {
                assert_ne!(
                    u16::from_be_bytes([p[0], p[1]]),
                    1008,
                    "read as a data frame"
                );
                break;
            }
            Some((9, _)) => {}
            other => panic!("{other:?}"),
        }
    }
    until("released", || {
        rig.settings.open_streams() == 0 && rig.fake.open() == 0
    })
    .await;
}

/// The remote pool's two keys are not interchangeable: a total of 2 with 1 per principal lets two
/// principals in and turns a principal's second stream away with `429` (not `503`).
#[tokio::test]
async fn the_remote_pool_total_and_per_principal_keys_are_distinct() {
    let rig = rig_with(
        limits(|l| {
            l.remote_streams = 2;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    let addr = served(&rig).await;
    let remote = |who: usize| Opts::bearer(&rig.auth[who]).remote();
    let a = upgrade(addr, WS, &remote(0)).await;
    let again = upgrade(addr, WS, &remote(0)).await;
    assert_eq!((a.status, again.status), (101, 429));
    let b = upgrade(addr, WS, &remote(1)).await;
    assert_eq!(b.status, 101, "the pool has room for a second principal");
    assert_eq!(rig.settings.open_remote_streams(), 2);
    assert_eq!(upgrade(addr, WS, &remote(1)).await.status, 429);
    drop((a, b));
}

mod revalidation;
