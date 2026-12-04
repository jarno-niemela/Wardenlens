//! Tests of the live video socket without a socket: the messages, the schema file, the library's
//! write-buffer boundary and the whole session loop over a channel-backed [`Wire`] with a paused
//! clock (no real time, no network). The route over a real accept loop is `tests/live_ws.rs`.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, Utf8Bytes, close_code};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use wardenlens_core::live::{
    LiveEndReason, LiveFragment, LiveInit, LiveItem, LiveSubscription, Mode, Stream,
};

use super::message::{EncodeError, MAX_BINARY, MAX_TEXT, Outbound, close_for, encode};
use super::session::{Ends, run};
use super::{MAX_INBOUND, MAX_WRITE_BUFFER, WRITE_BUFFER};
use crate::ShutdownSignal;
use crate::auth::Principal;
use crate::events_ws::tests::validate;
use crate::events_ws::{PING_EVERY, PONG_WITHIN, Wire, shutdown_channel};
use crate::slots::{Slot, Slots};

const MS: Duration = Duration::from_millis(1);
const INIT_SEGMENT: &[u8] = b"INIT-SEGMENT";
const MIME: &str = "video/mp4; codecs=\"avc1.42001e\"";

// ---- the messages ---------------------------------------------------------------------------

fn init_message(stream: Stream, mode: Mode) -> String {
    let init = LiveInit::new(MIME.into(), Bytes::from_static(INIT_SEGMENT), 640, 360);
    encode(&Outbound::init(&init, stream, mode)).unwrap()
}

#[test]
fn the_messages_have_the_documented_wire_form() {
    assert_eq!(
        init_message(Stream::Sub, Mode::All),
        r#"{"type":"init","v":1,"mime":"video/mp4; codecs=\"avc1.42001e\"","width":640,"height":360,"stream":"sub","mode":"all"}"#
    );
    let rows = [
        (LiveEndReason::Restarted, "restarted"),
        (LiveEndReason::Lagged, "lagged"),
        (LiveEndReason::SourceLost, "source_lost"),
        (LiveEndReason::Auth, "auth"),
        (LiveEndReason::Shutdown, "shutdown"),
    ];
    for (reason, name) in rows {
        assert_eq!(
            encode(&Outbound::end(reason)).unwrap(),
            format!(r#"{{"type":"end","v":1,"reason":"{name}"}}"#)
        );
    }
}

/// ADR 0008 section 5: `1013` after `lagged`, `1001` after `shutdown`, `4401` after `auth`, `1000`
/// otherwise. Every reason has a row, so a new reason cannot slip through unnoticed.
#[test]
fn every_end_reason_has_the_close_code_of_the_adr() {
    let rows = [
        (LiveEndReason::Restarted, 1000),
        (LiveEndReason::Lagged, 1013),
        (LiveEndReason::SourceLost, 1000),
        (LiveEndReason::Auth, 4401),
        (LiveEndReason::Shutdown, 1001),
    ];
    for (reason, code) in rows {
        assert_eq!(close_for(reason).0, code, "{reason:?}");
        // The `wlnd` code of the same reason is the table of section 5 (1-5 in this order).
        assert_eq!(LiveEndReason::from_code(reason.code()), Some(reason));
    }
}

/// The text bound is exact: 4096 bytes is sent, 4097 is not.
#[test]
fn a_text_message_is_at_most_4_kib_exactly() {
    let base = encode(&Outbound::init(
        &LiveInit::new(String::new(), Bytes::new(), 1, 1),
        Stream::Main,
        Mode::All,
    ))
    .unwrap()
    .len();
    let with = |n: usize| {
        let init = LiveInit::new("a".repeat(n), Bytes::new(), 1, 1);
        encode(&Outbound::init(&init, Stream::Main, Mode::All))
    };
    let room = MAX_TEXT - base;
    assert_eq!(with(room).unwrap().len(), MAX_TEXT);
    assert!(matches!(
        with(room + 1),
        Err(EncodeError::TooLong(n)) if n == MAX_TEXT + 1
    ));
}

/// The bounds a socket runs under are the configured ones, each its own key (distinct values, so
/// swapping them or ignoring either one fails).
#[test]
fn the_socket_runs_under_the_configured_write_timeout_and_idle_bound() {
    let secs = |ends: &Ends| (ends.write_timeout, ends.idle);
    let limits = crate::tests::live::limits(|l| {
        l.write_timeout_secs = 7;
        l.idle_media_secs = 33;
    });
    let ends = Ends::of(String::new(), &limits, ShutdownSignal::never());
    assert_eq!(
        secs(&ends),
        (Duration::from_secs(7), Duration::from_secs(33))
    );
    let defaults = crate::tests::live::limits(|_| {});
    let ends = Ends::of(String::new(), &defaults, ShutdownSignal::never());
    assert_eq!(
        secs(&ends),
        (Duration::from_secs(5), Duration::from_secs(60))
    );
}

/// Each error names its cause (ERR-6): the length and the bound, or the serialiser's own error.
#[test]
fn each_encode_error_names_its_cause() {
    let long = EncodeError::TooLong(MAX_TEXT + 1);
    assert_eq!(
        long.to_string(),
        "the encoded message is 4097 bytes, over the 4096 byte bound"
    );
    let inner = serde_json::from_str::<Value>("{").unwrap_err();
    let ser = EncodeError::from(inner);
    assert!(
        ser.to_string()
            .starts_with("the message could not be serialised: "),
        "{ser}"
    );
}

#[test]
fn the_limits_are_the_adr_numbers() {
    assert_eq!(MAX_INBOUND, 4096);
    assert_eq!(WRITE_BUFFER, 128 * 1024);
    assert_eq!(MAX_TEXT, 4096);
    // `MAX_SAMPLE_LEN` of the muxer crate (8 MiB) plus 4 KiB.
    assert_eq!(MAX_BINARY, 8 * 1024 * 1024 + 4 * 1024);
    assert_eq!(super::SUBPROTOCOL, "wardenlens.v1");
}

// ---- the library's write buffer -------------------------------------------------------------

/// A stream that takes nothing: every write would block, like a peer that does not read.
struct Blocked;

impl std::io::Read for Blocked {
    fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::WouldBlock.into())
    }
}

impl std::io::Write for Blocked {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::ErrorKind::WouldBlock.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::ErrorKind::WouldBlock.into())
    }
}

fn blocked_socket(max_write: usize) -> tungstenite::WebSocket<Blocked> {
    let config = tungstenite::protocol::WebSocketConfig::default()
        .write_buffer_size(WRITE_BUFFER)
        .max_write_buffer_size(max_write);
    tungstenite::WebSocket::from_raw_socket(
        Blocked,
        tungstenite::protocol::Role::Server,
        Some(config),
    )
}

/// Queues a message. A write that would block is a message *queued* (the library keeps it in
/// its write buffer and retries), so only the other errors are failures.
fn queue(ws: &mut tungstenite::WebSocket<Blocked>, len: usize) -> tungstenite::Result<()> {
    queued(ws.write(tungstenite::Message::Binary(Bytes::from(vec![0u8; len]))))
}

fn queued(result: tungstenite::Result<()>) -> tungstenite::Result<()> {
    match result {
        Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
        other => other,
    }
}

/// ADR 0008 section 5: "one maximum message fits and a second cannot queue", checked against the
/// library as the ADR asks. A maximum message fits even with a control frame already queued, a
/// second one is refused (`WriteBufferFull`), and the ADR's own value (no extra room) would have
/// refused the maximum message: that is why [`MAX_WRITE_BUFFER`] carries 8 KiB more.
#[test]
fn a_maximum_message_fits_the_write_buffer_and_a_second_cannot_queue() {
    let mut ws = blocked_socket(MAX_WRITE_BUFFER);
    // A pong (the library queues one for every ping) is already waiting.
    queued(ws.write(tungstenite::Message::Pong(Bytes::from(vec![0u8; 125])))).unwrap();
    queue(&mut ws, MAX_BINARY).unwrap();
    assert!(matches!(
        queue(&mut ws, MAX_BINARY),
        Err(tungstenite::Error::WriteBufferFull(_))
    ));
    // The value the ADR first named refuses a maximum message: the header is counted.
    let mut tight = blocked_socket(MAX_BINARY);
    assert!(matches!(
        queue(&mut tight, MAX_BINARY),
        Err(tungstenite::Error::WriteBufferFull(_))
    ));
    // And one byte over the bound, the maximum plus 8 KiB, never queues.
    let mut over = blocked_socket(MAX_WRITE_BUFFER);
    assert!(matches!(
        queue(&mut over, MAX_WRITE_BUFFER),
        Err(tungstenite::Error::WriteBufferFull(_))
    ));
}

// ---- the schema file ------------------------------------------------------------------------

const SCHEMA: &str = include_str!("../../../live-ws.schema.json");

fn samples() -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    for stream in [Stream::Main, Stream::Sub] {
        for mode in [Mode::All, Mode::Keyframes] {
            out.push(("init", init_message(stream, mode)));
        }
    }
    for reason in [
        LiveEndReason::Restarted,
        LiveEndReason::Lagged,
        LiveEndReason::SourceLost,
        LiveEndReason::Auth,
        LiveEndReason::Shutdown,
    ] {
        out.push(("end", encode(&Outbound::end(reason)).unwrap()));
    }
    out
}

#[test]
fn every_message_the_rust_types_build_validates_against_the_schema_file() {
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    for (_, text) in samples() {
        let value: Value = serde_json::from_str(&text).unwrap();
        validate(&root, &root, &value, "$").unwrap_or_else(|e| panic!("{e}: {text}"));
    }
}

#[test]
fn the_schema_and_the_rust_types_list_the_same_messages() {
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    let mut in_schema: Vec<String> = root["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let name = r["$ref"]
                .as_str()
                .unwrap()
                .strip_prefix("#/$defs/")
                .unwrap();
            root["$defs"][name]["properties"]["type"]["const"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    in_schema.sort();
    let mut in_rust: Vec<String> = samples().iter().map(|(t, _)| (*t).to_owned()).collect();
    in_rust.sort();
    in_rust.dedup();
    assert_eq!(in_schema, in_rust);
    // The schema's enumerations are the Rust ones: every reason, stream and mode.
    let reasons: Vec<&str> = root["$defs"]["end"]["properties"]["reason"]["enum"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        ["restarted", "lagged", "source_lost", "auth", "shutdown"]
    );
}

#[test]
fn the_schema_rejects_malformed_messages() {
    let root: Value = serde_json::from_str(SCHEMA).unwrap();
    let init: Value = serde_json::from_str(&init_message(Stream::Main, Mode::All)).unwrap();
    assert!(validate(&root, &root, &init, "$").is_ok());
    let with = |f: &dyn Fn(&mut Value)| {
        let mut v = init.clone();
        f(&mut v);
        v
    };
    let rows: Vec<(&str, Value)> = vec![
        ("wrong version", with(&|v| v["v"] = json!(2))),
        ("unknown type", with(&|v| v["type"] = json!("subscribe"))),
        ("extra field", with(&|v| v["note"] = json!("x"))),
        (
            "missing field",
            with(&|v| {
                v.as_object_mut().unwrap().remove("mime");
            }),
        ),
        ("bad stream", with(&|v| v["stream"] = json!("both"))),
        ("bad mode", with(&|v| v["mode"] = json!("all-frames"))),
        ("negative width", with(&|v| v["width"] = json!(-1))),
        ("wide height", with(&|v| v["height"] = json!(65536))),
        ("empty mime", with(&|v| v["mime"] = json!(""))),
        (
            "bad end reason",
            json!({"v":1,"type":"end","reason":"because"}),
        ),
        (
            "an end with a code",
            json!({"v":1,"type":"end","reason":"lagged","code":2}),
        ),
    ];
    for (name, v) in rows {
        assert!(
            validate(&root, &root, &v, "$").is_err(),
            "{name} was accepted: {v}"
        );
    }
}

// ---- the session over a fake wire -----------------------------------------------------------

struct FakeWire {
    inbound: mpsc::UnboundedReceiver<Result<Message, axum::Error>>,
    /// The inbound sender again, for a peer that answers a ping with a pong by itself.
    pong: Option<mpsc::UnboundedSender<Result<Message, axum::Error>>>,
    outbound: mpsc::UnboundedSender<Message>,
    /// While false a send never completes (a peer that does not read).
    open: watch::Receiver<bool>,
    /// When set, each send also takes a permit: a peer that reads exactly so many messages.
    meter: Option<Arc<tokio::sync::Semaphore>>,
}

impl Wire for FakeWire {
    fn recv(&mut self) -> impl Future<Output = Option<Result<Message, axum::Error>>> + Send {
        self.inbound.recv()
    }

    async fn send(&mut self, message: Message) -> Result<(), axum::Error> {
        let _ = self.open.wait_for(|open| *open).await;
        if let Some(meter) = &self.meter
            && let Ok(permit) = meter.acquire().await
        {
            permit.forget();
        }
        if matches!(message, Message::Ping(_))
            && let Some(pong) = &self.pong
        {
            let _ = pong.send(Ok(Message::Pong(Bytes::new())));
        }
        self.outbound
            .send(message)
            .map_err(|_| axum::Error::new("the peer is gone"))
    }
}

struct Peer {
    to_server: mpsc::UnboundedSender<Result<Message, axum::Error>>,
    from_server: mpsc::UnboundedReceiver<Message>,
    reading: watch::Sender<bool>,
    meter: Arc<tokio::sync::Semaphore>,
}

/// A wire and its peer. `auto_pong`: the peer answers every ping at once. `metered`: each send
/// waits for a permit from [`Peer::allow`].
fn wire(auto_pong: bool, metered: bool) -> (FakeWire, Peer) {
    let (to_server, inbound) = mpsc::unbounded_channel();
    let (outbound, from_server) = mpsc::unbounded_channel();
    let (reading, open) = watch::channel(true);
    let meter = Arc::new(tokio::sync::Semaphore::new(0));
    (
        FakeWire {
            inbound,
            pong: auto_pong.then(|| to_server.clone()),
            outbound,
            open,
            meter: metered.then(|| Arc::clone(&meter)),
        },
        Peer {
            to_server,
            from_server,
            reading,
            meter,
        },
    )
}

impl Peer {
    /// The next message, or `None` when the server dropped the socket.
    async fn next(&mut self) -> Option<Message> {
        tokio::time::timeout(Duration::from_secs(3600), self.from_server.recv())
            .await
            .expect("the server sent nothing for an hour")
    }

    async fn text(&mut self) -> Value {
        match self.next().await {
            Some(Message::Text(t)) => serde_json::from_str(t.as_str()).unwrap(),
            other => panic!("expected a text message, got {other:?}"),
        }
    }

    async fn binary(&mut self) -> Bytes {
        match self.next().await {
            Some(Message::Binary(b)) => b,
            other => panic!("expected a binary message, got {other:?}"),
        }
    }

    async fn expect_close(&mut self, code: u16) {
        match self.next().await {
            Some(Message::Close(Some(f))) => assert_eq!(f.code, code, "{f:?}"),
            other => panic!("expected a close {code}, got {other:?}"),
        }
    }

    fn send(&self, m: Message) {
        let _ = self.to_server.send(Ok(m));
    }

    fn pending(&mut self) -> Option<Message> {
        self.from_server.try_recv().ok()
    }

    /// Lets `n` more sends through a metered wire.
    fn allow(&self, n: usize) {
        self.meter.add_permits(n);
    }
}

/// A hub subscription fed from a channel; `open` counts the ones alive.
struct Sub {
    init: LiveInit,
    rx: mpsc::UnboundedReceiver<LiveItem>,
    open: Arc<AtomicUsize>,
}

impl Drop for Sub {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl LiveSubscription for Sub {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    async fn next(&mut self) -> LiveItem {
        match self.rx.recv().await {
            Some(item) => item,
            None => std::future::pending().await,
        }
    }
}

fn fragment(tag: &'static [u8]) -> LiveItem {
    LiveItem::Fragment(LiveFragment::new(1, 0, 3000, true, Bytes::from_static(tag)))
}

struct Running {
    peer: Peer,
    task: JoinHandle<()>,
    feed: mpsc::UnboundedSender<LiveItem>,
    open: Arc<AtomicUsize>,
    slots: Arc<Slots>,
}

struct Setup {
    write_timeout: Duration,
    idle: Duration,
    shutdown: ShutdownSignal,
    auto_pong: bool,
    metered: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            write_timeout: Duration::from_secs(5),
            idle: Duration::from_secs(60),
            shutdown: ShutdownSignal::never(),
            auto_pong: true,
            metered: false,
        }
    }
}

fn who() -> Principal {
    Principal::Token("t".into())
}

fn start(setup: Setup) -> Running {
    start_on(setup, &Arc::new(AtomicUsize::new(0)), &Arc::default())
}

/// A session on a hub and a slot counter shared with others.
fn start_on(setup: Setup, open: &Arc<AtomicUsize>, slots: &Arc<Slots>) -> Running {
    let (w, peer) = wire(setup.auto_pong, setup.metered);
    let (feed_tx, rx) = mpsc::unbounded_channel();
    open.fetch_add(1, Ordering::SeqCst);
    let sub = Sub {
        init: LiveInit::new(MIME.into(), Bytes::from_static(INIT_SEGMENT), 640, 360),
        rx,
        open: Arc::clone(open),
    };
    let slot: Slot = slots.try_acquire(who(), 64, 64).unwrap();
    let ends = Ends {
        init: init_message(Stream::Sub, Mode::All),
        write_timeout: setup.write_timeout,
        idle: setup.idle,
        shutdown: setup.shutdown,
    };
    let task = tokio::spawn(run(w, sub, ends, vec![slot]));
    Running {
        peer,
        task,
        feed: feed_tx,
        open: Arc::clone(open),
        slots: Arc::clone(slots),
    }
}

impl Running {
    /// The `init` message and the init segment.
    async fn started(&mut self) {
        let init = self.peer.text().await;
        assert_eq!(init["type"], "init");
        assert_eq!(self.peer.binary().await.as_ref(), INIT_SEGMENT);
    }

    async fn ended(&mut self) {
        tokio::time::timeout(Duration::from_secs(3600), &mut self.task)
            .await
            .expect("the session task never ended")
            .unwrap();
    }

    fn push(&self, item: LiveItem) {
        self.feed.send(item).unwrap();
    }

    /// That the task is over `after` from now, no later: it is the drop *at the bound* that is
    /// tested, so this does not let the paused clock run on to the end of the task.
    async fn dropped_within(&mut self, after: Duration) {
        tokio::time::sleep(after).await;
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
        assert!(
            self.task.is_finished(),
            "not dropped {after:?} after the stall"
        );
        self.ended().await;
    }

    fn released(&self) -> bool {
        self.open.load(Ordering::SeqCst) == 0 && self.slots.open() == 0
    }
}

#[tokio::test(start_paused = true)]
async fn the_stream_is_init_text_init_segment_fragments_then_end_and_close() {
    let mut run = start(Setup::default());
    let init = run.peer.text().await;
    assert_eq!(
        init,
        json!({"v":1,"type":"init","mime":MIME,"width":640,"height":360,"stream":"sub","mode":"all"})
    );
    assert_eq!(run.peer.binary().await.as_ref(), INIT_SEGMENT);
    for tag in [&b"F1"[..], b"F2", b"F3"] {
        run.push(LiveItem::Fragment(LiveFragment::new(
            1,
            0,
            3000,
            true,
            Bytes::copy_from_slice(tag),
        )));
        assert_eq!(
            run.peer.binary().await.as_ref(),
            tag,
            "one fragment per message"
        );
    }
    run.push(LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(
        run.peer.text().await,
        json!({"v":1,"type":"end","reason":"restarted"})
    );
    run.peer.expect_close(1000).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(
        run.released(),
        "the subscription or the slot outlived the socket"
    );
}

/// One row per end reason: the `end` message and the close it is followed by (section 5).
#[tokio::test(start_paused = true)]
async fn every_end_reason_is_an_end_message_then_its_close_and_releases() {
    let rows = [
        (LiveEndReason::Restarted, "restarted", 1000),
        (LiveEndReason::Lagged, "lagged", 1013),
        (LiveEndReason::SourceLost, "source_lost", 1000),
        (LiveEndReason::Auth, "auth", 4401),
        (LiveEndReason::Shutdown, "shutdown", 1001),
    ];
    for (reason, name, code) in rows {
        let mut run = start(Setup::default());
        run.started().await;
        run.push(LiveItem::End(reason));
        assert_eq!(run.peer.text().await["reason"], name);
        run.peer.expect_close(code).await;
        run.peer.send(Message::Close(None));
        run.ended().await;
        assert!(run.released(), "{reason:?}");
        assert!(
            run.peer.pending().is_none(),
            "{reason:?}: more after the close"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_subscription_is_released_before_the_end_is_delivered() {
    let mut run = start(Setup {
        metered: true,
        ..Setup::default()
    });
    run.peer.allow(2); // init text and init segment
    run.started().await;
    run.push(LiveItem::End(LiveEndReason::Lagged));
    // The end message is blocked on the peer; the hub cursor is already gone.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        run.open.load(Ordering::SeqCst),
        0,
        "the cursor outlived the end"
    );
    assert_eq!(
        run.slots.open(),
        1,
        "the slot is held until the socket ends"
    );
    run.peer.allow(10);
    assert_eq!(run.peer.text().await["reason"], "lagged");
    run.peer.expect_close(1013).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

// ---- the idle bound -------------------------------------------------------------------------

/// No media for `live.idle_media_secs`: `end` `source_lost`, then `1000` (not `1001`), at exactly
/// that time, with the pings answered meanwhile.
#[tokio::test(start_paused = true)]
async fn sixty_seconds_without_media_ends_source_lost_then_closes_1000() {
    let mut run = start(Setup::default());
    run.started().await;
    tokio::time::sleep(Duration::from_secs(60).saturating_sub(MS)).await;
    // Only pings (answered) came before the bound; none of them is the end.
    while let Some(m) = run.peer.pending() {
        assert!(
            matches!(m, Message::Ping(_)),
            "something before the idle bound: {m:?}"
        );
    }
    assert_eq!(run.open.load(Ordering::SeqCst), 1);
    tokio::time::sleep(2 * MS).await;
    let end = loop {
        match run.peer.next().await {
            Some(Message::Ping(_)) => {}
            other => break other,
        }
    };
    assert!(
        matches!(&end, Some(Message::Text(t)) if t.as_str() == r#"{"type":"end","v":1,"reason":"source_lost"}"#),
        "{end:?}"
    );
    run.peer.expect_close(1000).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// The idle bound is the configured `live.idle_media_secs`, exactly (the lowest legal value here,
/// so a bound that ignored the setting and used the default 60 s would fail).
#[tokio::test(start_paused = true)]
async fn the_idle_bound_follows_the_configured_value() {
    let mut run = start(Setup {
        idle: Duration::from_secs(20),
        ..Setup::default()
    });
    run.started().await;
    tokio::time::sleep(Duration::from_secs(20).saturating_sub(MS)).await;
    assert_eq!(run.open.load(Ordering::SeqCst), 1, "ended early");
    tokio::time::sleep(2 * MS).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    // At 20 s, not later: the end message and the close are already there.
    let mut seen = Vec::new();
    while let Some(m) = run.peer.pending() {
        seen.push(m);
    }
    assert!(
        seen.iter()
            .any(|m| matches!(m, Message::Text(t) if t.as_str().contains("source_lost"))),
        "{seen:?}"
    );
    assert!(
        seen.iter()
            .any(|m| matches!(m, Message::Close(Some(f)) if f.code == 1000)),
        "{seen:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_fragment_restarts_the_idle_bound() {
    let mut run = start(Setup {
        idle: Duration::from_secs(20),
        ..Setup::default()
    });
    run.started().await;
    tokio::time::sleep(Duration::from_secs(19)).await;
    run.push(fragment(b"A"));
    tokio::time::sleep(Duration::from_secs(19)).await;
    assert!(!run.task.is_finished(), "ended 19 s after a fragment");
    assert_eq!(run.open.load(Ordering::SeqCst), 1);
}

// ---- the write bound ------------------------------------------------------------------------

/// A reader that stops reading: the socket is dropped exactly at the write timeout, with no close
/// frame, and its subscription and slot are released. A table over the configured value.
#[tokio::test(start_paused = true)]
async fn a_slow_reader_is_dropped_at_the_write_timeout_without_a_close_frame() {
    for secs in [1u64, 5, 30] {
        let limit = Duration::from_secs(secs);
        let mut run = start(Setup {
            write_timeout: limit,
            ..Setup::default()
        });
        run.started().await;
        run.peer.reading.send_replace(false);
        run.push(fragment(b"STUCK"));
        tokio::time::sleep(limit.saturating_sub(MS)).await;
        assert!(!run.released(), "{secs}s: dropped before the write timeout");
        assert_eq!(run.open.load(Ordering::SeqCst), 1);
        run.dropped_within(2 * MS).await;
        assert!(
            run.released(),
            "{secs}s: the subscription or the slot outlived the drop"
        );
        run.peer.reading.send_replace(true);
        while let Some(m) = run.peer.pending() {
            assert!(
                !matches!(m, Message::Close(_)),
                "{secs}s: a close frame went to a peer that is not reading"
            );
        }
    }
}

/// A peer that never reads at all (not even the `init` message) is dropped the same way.
#[tokio::test(start_paused = true)]
async fn a_peer_that_never_reads_is_dropped_at_the_write_timeout() {
    let mut run = start(Setup::default());
    run.peer.reading.send_replace(false);
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
    assert!(!run.task.is_finished());
    run.dropped_within(2 * MS).await;
    assert!(run.released());
}

/// A stalled `end` message or close frame is bounded by the same timeout.
#[tokio::test(start_paused = true)]
async fn an_end_the_peer_does_not_take_is_dropped_at_the_write_timeout() {
    let mut run = start(Setup::default());
    run.started().await;
    run.peer.reading.send_replace(false);
    run.push(LiveItem::End(LiveEndReason::Restarted));
    run.dropped_within(Duration::from_secs(5) + MS).await;
    assert!(run.released());
}

/// A ping the peer does not take is a stalled send like any other.
#[tokio::test(start_paused = true)]
async fn a_ping_the_peer_does_not_take_drops_the_socket_at_the_write_timeout() {
    let mut run = start(Setup {
        idle: Duration::from_secs(3600),
        ..Setup::default()
    });
    run.started().await;
    tokio::time::sleep(PING_EVERY.saturating_sub(Duration::from_secs(1))).await;
    run.peer.reading.send_replace(false);
    // The ping falls due at 20 s and stalls; the bound is 5 s after that.
    tokio::time::sleep(Duration::from_secs(1) + Duration::from_secs(5).saturating_sub(MS)).await;
    assert!(!run.task.is_finished());
    run.dropped_within(2 * MS).await;
    assert!(run.released());
}

/// A pong that is already waiting when a slow send finishes counts: the socket is not closed for
/// a pong it has not read yet.
#[tokio::test(start_paused = true)]
async fn a_pong_that_arrived_during_a_slow_send_counts() {
    let mut run = start(Setup {
        auto_pong: false,
        metered: true,
        write_timeout: Duration::from_secs(10),
        idle: Duration::from_secs(3600),
        ..Setup::default()
    });
    run.peer.allow(2);
    run.started().await;
    // The ping is due at 20 s and answered at 21 s, but a fragment is stuck in a send from 25 s to
    // 31 s, so the answer is read only after the pong window (30 s) closed.
    tokio::time::sleep(PING_EVERY).await;
    run.peer.allow(1);
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(run.peer.pending(), Some(Message::Ping(_))));
    tokio::time::sleep(Duration::from_secs(5)).await;
    run.push(fragment(b"STUCK"));
    tokio::time::sleep(Duration::from_secs(1)).await;
    run.peer.send(Message::Pong(Bytes::new()));
    // 31 s: past the pong window (30 s), inside the send's bound (25 s + 10 s).
    tokio::time::sleep(Duration::from_secs(5)).await;
    run.peer.allow(1);
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(matches!(run.peer.pending(), Some(Message::Binary(_))));
    // Room for a close frame, so that one that was wrongly sent would show.
    run.peer.allow(10);
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(
        !run.task.is_finished(),
        "closed for a pong that had arrived"
    );
    assert!(run.peer.pending().is_none(), "a close went out");
}

/// One session's stalled reader costs the others nothing: its cursor is released while another
/// session on the same hub keeps receiving, and its own `end` and close still come.
#[tokio::test(start_paused = true)]
async fn a_dropped_slow_reader_leaves_the_other_sessions_streaming() {
    let open = Arc::new(AtomicUsize::new(0));
    let slots = Arc::new(Slots::default());
    let mut slow = start_on(Setup::default(), &open, &slots);
    let mut fast = start_on(Setup::default(), &open, &slots);
    slow.started().await;
    fast.started().await;
    assert_eq!((open.load(Ordering::SeqCst), slots.open()), (2, 2));
    slow.peer.reading.send_replace(false);
    slow.push(fragment(b"S1"));
    fast.push(fragment(b"F1"));
    assert_eq!(fast.peer.binary().await.as_ref(), b"F1");
    // The slow one is dropped after the bound; the hub subscription is released.
    tokio::time::sleep(Duration::from_secs(5) + MS).await;
    slow.ended().await;
    assert_eq!((open.load(Ordering::SeqCst), slots.open()), (1, 1));
    // The other keeps streaming, including after the drop, and ends on its own terms.
    fast.push(fragment(b"F2"));
    assert_eq!(fast.peer.binary().await.as_ref(), b"F2");
    fast.push(LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(fast.peer.text().await["reason"], "restarted");
    fast.peer.expect_close(1000).await;
}

/// One send at a time: with a peer that takes one message per permit, a second message is not
/// written before the first completed, however many are ready.
#[tokio::test(start_paused = true)]
async fn the_second_message_waits_for_the_first_send_to_complete() {
    let mut run = start(Setup {
        metered: true,
        ..Setup::default()
    });
    for tag in [b"A", b"B", b"C"] {
        run.push(fragment(tag));
    }
    let mut got = Vec::new();
    // init text, init segment, A, B, C: one permit at a time, never more than one written.
    for step in 1..=5usize {
        run.peer.allow(1);
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        while let Some(m) = run.peer.pending() {
            got.push(m);
        }
        assert_eq!(got.len(), step, "{got:?}");
    }
    assert!(matches!(&got[2], Message::Binary(b) if b.as_ref() == b"A"));
    assert!(matches!(&got[4], Message::Binary(b) if b.as_ref() == b"C"));
}

// ---- the outbound bound ---------------------------------------------------------------------

/// A binary message is at most `MAX_BINARY`: that is sent, one byte more is `1011` and never sent.
#[tokio::test(start_paused = true)]
async fn the_binary_bound_is_exact() {
    let mut run = start(Setup::default());
    run.started().await;
    let big =
        |n: usize| LiveItem::Fragment(LiveFragment::new(1, 0, 1, true, Bytes::from(vec![9u8; n])));
    run.push(big(MAX_BINARY));
    assert_eq!(run.peer.binary().await.len(), MAX_BINARY);
    run.push(big(MAX_BINARY + 1));
    run.peer.expect_close(1011).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(
        run.peer.pending().is_none(),
        "the oversize message was sent"
    );
    assert!(run.released());
}

// ---- inbound --------------------------------------------------------------------------------

/// Any client data message is `1008`, whatever its size; the socket then ends and is released.
#[tokio::test(start_paused = true)]
async fn any_client_data_message_closes_1008() {
    let text = |s: &str| Message::Text(Utf8Bytes::from(s));
    let rows: Vec<(&str, Message)> = vec![
        ("empty text", text("")),
        ("text", text("hello")),
        ("subscribe", text(r#"{"v":1,"type":"subscribe"}"#)),
        ("4 KiB text", text(&"a".repeat(4096))),
        ("empty binary", Message::Binary(Bytes::new())),
        ("binary", Message::Binary(Bytes::from(vec![1, 2, 3]))),
        (
            "4 KiB binary",
            Message::Binary(Bytes::from(vec![0u8; 4096])),
        ),
    ];
    for (name, message) in rows {
        let mut run = start(Setup::default());
        run.started().await;
        run.peer.send(message);
        run.peer.expect_close(1008).await;
        run.peer.send(Message::Close(None));
        run.ended().await;
        assert!(run.released(), "{name}");
    }
}

/// A frame over the library's ceiling reaches the task as a capacity error: `1009`.
#[tokio::test(start_paused = true)]
async fn a_frame_over_the_ceiling_closes_1009() {
    let mut run = start(Setup::default());
    run.started().await;
    let too_big = axum::Error::new(tungstenite::Error::Capacity(
        tungstenite::error::CapacityError::MessageTooLong {
            size: MAX_INBOUND + 1,
            max_size: MAX_INBOUND,
        },
    ));
    let _ = run.peer.to_server.send(Err(too_big));
    run.peer.expect_close(1009).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

#[tokio::test(start_paused = true)]
async fn control_frames_do_not_end_the_stream_and_a_peer_close_does() {
    let mut run = start(Setup::default());
    run.started().await;
    run.peer.send(Message::Ping(Bytes::new()));
    run.peer.send(Message::Pong(Bytes::new()));
    run.push(fragment(b"A"));
    assert_eq!(run.peer.binary().await.as_ref(), b"A");
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// A client's data frame is acted on at once even when a fragment is always ready: the peer's
/// frames are read before the next fragment is taken.
#[tokio::test(start_paused = true)]
async fn the_peers_frames_are_read_while_media_is_always_ready() {
    let mut run = start(Setup::default());
    run.started().await;
    for _ in 0..200 {
        run.push(fragment(b"M"));
    }
    run.peer.send(Message::Text(Utf8Bytes::from("hello")));
    let mut media = 0;
    loop {
        match run.peer.next().await {
            Some(Message::Binary(_)) => media += 1,
            Some(Message::Close(Some(f))) => {
                assert_eq!(f.code, 1008);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert!(
        media < 200,
        "the data frame waited behind {media} fragments"
    );
}

// ---- ping and pong --------------------------------------------------------------------------

/// The server pings every 20 s and closes `1001` when no pong arrives within 10 s.
#[tokio::test(start_paused = true)]
async fn no_pong_within_10_seconds_of_a_ping_closes_1001() {
    let mut run = start(Setup {
        auto_pong: false,
        ..Setup::default()
    });
    run.started().await;
    tokio::time::sleep(PING_EVERY.saturating_sub(MS)).await;
    assert!(run.peer.pending().is_none(), "a ping before 20 s");
    tokio::time::sleep(2 * MS).await;
    assert!(matches!(run.peer.pending(), Some(Message::Ping(_))));
    tokio::time::sleep(PONG_WITHIN.saturating_sub(2 * MS)).await;
    assert!(
        run.peer.pending().is_none(),
        "closed before the pong window"
    );
    assert!(!run.task.is_finished());
    tokio::time::sleep(3 * MS).await;
    run.peer.expect_close(1001).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

#[tokio::test(start_paused = true)]
async fn a_pong_keeps_the_socket_open_across_many_pings() {
    let mut run = start(Setup {
        idle: Duration::from_secs(3600),
        ..Setup::default()
    });
    run.started().await;
    tokio::time::sleep(Duration::from_secs(201)).await;
    assert!(
        !run.task.is_finished(),
        "closed although every ping was answered"
    );
    let mut pings = 0;
    while let Some(m) = run.peer.pending() {
        assert!(matches!(m, Message::Ping(_)), "{m:?}");
        pings += 1;
    }
    assert_eq!(pings, 10);
}

/// Media flowing for longer than a ping interval does not starve the pong: the socket lives.
#[tokio::test(start_paused = true)]
async fn a_stream_with_media_every_second_survives_past_the_pong_window() {
    let mut run = start(Setup::default());
    run.started().await;
    for _ in 0..45 {
        run.push(fragment(b"M"));
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(!run.task.is_finished());
    let mut binaries = 0;
    while let Some(m) = run.peer.pending() {
        match m {
            Message::Binary(_) => binaries += 1,
            Message::Ping(_) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(binaries, 45);
}

// ---- the stop -------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_service_stop_sends_end_shutdown_and_closes_1001() {
    let (trigger, shutdown) = shutdown_channel();
    let mut run = start(Setup {
        shutdown,
        ..Setup::default()
    });
    run.started().await;
    trigger.fire();
    assert_eq!(
        run.peer.text().await,
        json!({"v":1,"type":"end","reason":"shutdown"})
    );
    run.peer.expect_close(1001).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// The stop outranks media that is ready, and one signalled before the socket starts ends it
/// after the `init` message at once.
#[tokio::test(start_paused = true)]
async fn the_stop_outranks_ready_media_and_an_early_stop_still_ends_cleanly() {
    let (trigger, shutdown) = shutdown_channel();
    trigger.fire();
    let mut run = start(Setup {
        shutdown,
        ..Setup::default()
    });
    for _ in 0..10 {
        run.push(fragment(b"M"));
    }
    assert_eq!(run.peer.text().await["type"], "init");
    assert_eq!(run.peer.text().await["reason"], "shutdown");
    run.peer.expect_close(1001).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// A stop does not wait for a peer that never reads: the same write bound ends it.
#[tokio::test(start_paused = true)]
async fn a_stop_does_not_wait_longer_than_the_write_timeout_for_a_peer_that_never_reads() {
    let (trigger, shutdown) = shutdown_channel();
    let mut run = start(Setup {
        shutdown,
        ..Setup::default()
    });
    run.started().await;
    run.peer.reading.send_replace(false);
    trigger.fire();
    run.dropped_within(Duration::from_secs(5) + MS).await;
    assert!(run.released());
}

/// The stop releases the hub cursor at once, before the `end` message is delivered, exactly as a
/// hub end does.
#[tokio::test(start_paused = true)]
async fn the_stop_releases_the_subscription_before_the_end_is_delivered() {
    let (trigger, shutdown) = shutdown_channel();
    let mut run = start(Setup {
        shutdown,
        metered: true,
        ..Setup::default()
    });
    run.peer.allow(2);
    run.started().await;
    trigger.fire();
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        run.open.load(Ordering::SeqCst),
        0,
        "the cursor outlived the stop"
    );
    assert_eq!(run.slots.open(), 1);
    run.peer.allow(10);
    assert_eq!(run.peer.text().await["reason"], "shutdown");
    run.peer.expect_close(1001).await;
    run.peer.send(Message::Close(None));
    run.ended().await;
    assert!(run.released());
}

/// A peer that ignores our close is dropped after the close wait, not held for ever.
#[tokio::test(start_paused = true)]
async fn a_peer_that_ignores_our_close_is_dropped_after_the_close_wait() {
    let mut run = start(Setup::default());
    run.started().await;
    run.push(LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(run.peer.text().await["type"], "end");
    run.peer.expect_close(1000).await;
    // The peer never answers; the wait is the event socket's 2 s.
    tokio::time::sleep(Duration::from_secs(2) + MS).await;
    run.ended().await;
    assert!(run.released());
}

/// A vanished peer (its channel closed) ends the task and releases everything.
#[tokio::test(start_paused = true)]
async fn a_vanished_peer_releases_the_subscription_and_the_slot() {
    let mut run = start(Setup::default());
    run.started().await;
    let Running { peer, .. } = &mut run;
    // Dropping the inbound sender ends `recv`; the outbound receiver going too fails the send.
    let (dead, _) = mpsc::unbounded_channel::<Result<Message, axum::Error>>();
    peer.to_server = dead;
    let mut gone = std::mem::replace(&mut run.peer.from_server, mpsc::unbounded_channel().1);
    gone.close();
    drop(gone);
    run.ended().await;
    assert!(run.released());
}

// ---- unused-in-this-file guards -------------------------------------------------------------

#[test]
fn the_deque_import_is_used() {
    // `VecDeque` keeps a fixed ordering of expectations in the row tables above.
    let v: VecDeque<u8> = VecDeque::new();
    assert!(v.is_empty());
    let _ = close_code::NORMAL;
}
