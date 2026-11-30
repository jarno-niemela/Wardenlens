//! The connection bounds of the accept loop (#344, cross-ADR rulings R3 and R9), over real
//! loopback sockets through `http::serve`: the write stall (plain and upgraded), the h2 idle and
//! first-request bounds, the per-connection abort handle and the asset deadline. The pure
//! timing rules have deterministic paused-clock tests next to their code (`stall`, `track`,
//! `wardenlens_api::connection`); a real clock here is only an upper bound or a hang guard.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};

use axum::Router;
use axum::body::{Body as AxumBody, Bytes};
use axum::extract::{Extension, Request};
use axum::http::{Response, StatusCode};
use axum::routing::get;
use hyper::body::{Body, Frame};
use hyper_util::rt::{TokioExecutor, TokioIo};
use wardenlens_api::{AssetDeadline, ConnectionControl};
use wardenlens_ingest::CancelToken;

use super::*;

/// A shrunk limit for these tests; far above the scheduling noise of a loaded host.
const SHORT: Duration = Duration::from_secs(1);
/// How long a body takes to free itself in the tests of the release order.
const SLOW_DROP: Duration = Duration::from_millis(300);
/// The documented abort grace (R9), written out so that changing the constant fails the tests.
const GRACE: Duration = Duration::from_secs(1);
/// Generous: a hang guard, not a measurement.
const GUARD: Duration = Duration::from_secs(30);

/// A 64 KiB chunk, for ever, until the body is dropped.
pub(super) struct Endless {
    chunk: Bytes,
    /// Blocks this long when dropped, before `_held` is released: a body that is slow to free.
    drop_delay: Duration,
    _held: Option<Arc<()>>,
    _deadline: Option<AssetDeadline>,
}

impl Endless {
    pub(super) fn body(
        held: Option<Arc<()>>,
        deadline: Option<AssetDeadline>,
        drop_delay: Duration,
    ) -> AxumBody {
        AxumBody::new(Self {
            chunk: Bytes::from(vec![0u8; 64 * 1024]),
            drop_delay,
            _held: held,
            _deadline: deadline,
        })
    }
}

impl Drop for Endless {
    fn drop(&mut self) {
        // Test-only delay injection: widens the window in which a signal sent too early is seen.
        std::thread::sleep(self.drop_delay);
    }
}

impl Body for Endless {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(Some(Ok(Frame::data(self.chunk.clone()))))
    }
}

/// One chunk, then nothing for ever: an open stream with no write pending.
struct Held {
    sent: bool,
    _deadline: Option<AssetDeadline>,
}

impl Body for Held {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.sent {
            Poll::Pending
        } else {
            self.sent = true;
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"x")))))
        }
    }
}

pub(super) fn held(deadline: Option<AssetDeadline>) -> Response<AxumBody> {
    Response::new(AxumBody::new(Held {
        sent: false,
        _deadline: deadline,
    }))
}

struct Server {
    addr: SocketAddr,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
}

impl Server {
    async fn start(router: Router, limits: HttpLimits) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            listener,
            router,
            limits,
            stats.clone(),
            stop.clone(),
        ));
        Self {
            addr,
            stats,
            stop,
            task,
        }
    }

    /// Stops the loop and waits for it, within the hang guard.
    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(GUARD, self.task)
            .await
            .expect("the accept loop stops")
            .unwrap();
    }

    /// Waits until no connection is open (hang guard only: the timing is asserted under a paused
    /// clock in `bounds_paused`).
    async fn drained(&self) {
        tokio::time::timeout(GUARD, async {
            while self.stats.open() > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the connection was never closed: its permit is held");
    }
}

fn limits() -> HttpLimits {
    HttpLimits {
        write_stall: SHORT,
        // Nothing but the bound under test may end a connection here.
        header_read_timeout: GUARD,
        h2_idle: GUARD,
        asset_deadline: GUARD,
        grace: Duration::from_secs(2),
        ..HttpLimits::default()
    }
}

async fn read_head(s: &mut TcpStream, want: &str) {
    let mut seen = Vec::new();
    let mut b = [0u8; 1024];
    tokio::time::timeout(GUARD, async {
        while !String::from_utf8_lossy(&seen).contains(want) {
            let n = s.read(&mut b).await.unwrap();
            assert!(n > 0, "closed before {want}");
            seen.extend_from_slice(&b[..n]);
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {want} within the hang guard"));
}

pub(super) fn get_request(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: test\r\n\r\n")
}

/// Reads and discards until the peer closes, within the hang guard.
async fn closed(mut s: TcpStream) -> bool {
    tokio::time::timeout(GUARD, async {
        let mut b = [0u8; 4096];
        loop {
            match s.read(&mut b).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    })
    .await
    .is_ok()
}

fn health() -> Router {
    Router::new().route("/health", get(|| async { "ok" }))
}

// ---- the write stall -------------------------------------------------------------------------

/// A reader that never reads holds its permit only for the stall limit (criterion 1 and 3).
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_that_never_reads_loses_its_permit_within_the_stall_limit() {
    let token = Arc::new(());
    let router = Router::new().route(
        "/big",
        get({
            let token = Arc::downgrade(&token);
            move || {
                let held = token.upgrade();
                async move { Response::new(Endless::body(held, None, SLOW_DROP)) }
            }
        }),
    );
    let server = Server::start(
        router.merge(health()),
        HttpLimits {
            max_connections: 1,
            ..limits()
        },
    )
    .await;
    let mut stuck = TcpStream::connect(server.addr).await.unwrap();
    stuck
        .write_all(get_request("/big").as_bytes())
        .await
        .unwrap();
    // The response head arrived; from here on the test reads nothing.
    read_head(&mut stuck, "\r\n\r\n").await;
    assert_eq!(server.stats.open(), 1);

    // The one permit is taken: a second client is not served until the first is cut.
    let mut second = TcpStream::connect(server.addr).await.unwrap();
    second
        .write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    // A missing bound hangs here and is caught by the hang guard; the exact bound (stall + 1 s)
    // is asserted under a paused clock.
    read_head(&mut second, "200 OK").await;
    assert_eq!(
        Arc::strong_count(&token),
        1,
        "the body of the cut response was freed"
    );
    drop(stuck);
    drop(second);
    server.stop().await;
}

/// The same rule holds for an upgraded connection: a peer that stops reading a WebSocket-like
/// stream fails the upgraded write with `TimedOut` (criterion 2).
#[tokio::test(flavor = "multi_thread")]
async fn an_upgraded_connection_is_covered_by_the_write_stall() {
    let (kinds, mut results) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/up",
        get(move |req: Request| {
            let kinds = kinds.clone();
            async move {
                let on = hyper::upgrade::on(req);
                tokio::spawn(async move {
                    let Ok(up) = on.await else { return };
                    let mut io = TokioIo::new(up);
                    let chunk = vec![0u8; 64 * 1024];
                    let err = loop {
                        if let Err(e) = io.write_all(&chunk).await {
                            break e.kind();
                        }
                    };
                    let _ = kinds.send(err);
                });
                Response::builder()
                    .status(StatusCode::SWITCHING_PROTOCOLS)
                    .header("connection", "upgrade")
                    .header("upgrade", "wltest")
                    .body(AxumBody::empty())
                    .unwrap_or_default()
            }
        }),
    );
    let server = Server::start(router, limits()).await;
    let mut client = TcpStream::connect(server.addr).await.unwrap();
    client
        .write_all(
            b"GET /up HTTP/1.1\r\nHost: test\r\nConnection: upgrade\r\nUpgrade: wltest\r\n\r\n",
        )
        .await
        .unwrap();
    read_head(&mut client, "\r\n\r\n").await;
    let kind = tokio::time::timeout(GUARD, results.recv())
        .await
        .expect("the upgraded write was never cut")
        .unwrap();
    assert_eq!(kind, std::io::ErrorKind::TimedOut);
    server.drained().await;
    drop(client);
    server.stop().await;
}

// ---- the abort handle, h1 --------------------------------------------------------------------

/// On HTTP/1 the abort handle closes the connection, and `ended` fires only after the body is
/// gone (R9).
#[tokio::test(flavor = "multi_thread")]
async fn on_h1_a_handler_abort_closes_the_connection_and_ended_follows_the_release() {
    let token = Arc::new(());
    let (ended, mut ended_rx) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/stuck",
        get({
            // A weak handle: the router never pins the token, only the response body does.
            let token = Arc::downgrade(&token);
            move |Extension(control): Extension<ConnectionControl>| {
                let held = token.upgrade();
                let ended = ended.clone();
                let token = token.clone();
                async move {
                    tokio::spawn(async move {
                        tokio::time::sleep(SHORT).await;
                        control.abort();
                        control.ended().await;
                        let _ = ended.send(token.strong_count());
                    });
                    Response::new(Endless::body(held, None, SLOW_DROP))
                }
            }
        }),
    );
    // The stall is far off: only the abort can end this connection in time.
    let server = Server::start(
        router,
        HttpLimits {
            write_stall: GUARD,
            ..limits()
        },
    )
    .await;
    let mut client = TcpStream::connect(server.addr).await.unwrap();
    client
        .write_all(get_request("/stuck").as_bytes())
        .await
        .unwrap();
    read_head(&mut client, "\r\n\r\n").await;
    let held_count = tokio::time::timeout(GUARD, ended_rx.recv())
        .await
        .expect("ended never fired")
        .unwrap();
    assert_eq!(
        held_count, 1,
        "the body was still pinned when `ended` fired"
    );
    assert!(closed(client).await);
    server.stop().await;
}

// ---- the asset deadline ----------------------------------------------------------------------

/// A response that started the asset deadline and does not finish is cut (criterion 5); one that
/// never started it (live, upgraded, download) is not; one that finished in time costs nothing.
#[tokio::test(flavor = "multi_thread")]
async fn only_a_response_that_started_the_asset_deadline_is_cut_by_it() {
    let router = Router::new()
        .route(
            "/asset-slow",
            get(|Extension(c): Extension<ConnectionControl>| async move {
                held(Some(c.start_asset_deadline()))
            }),
        )
        .route(
            "/asset-fast",
            get(|Extension(c): Extension<ConnectionControl>| async move {
                // The deadline starts and the whole body is ready: the guard drops with the
                // response.
                drop(c.start_asset_deadline());
                "done"
            }),
        )
        .route("/live", get(|| async { held(None) }));
    let server = Server::start(
        router,
        HttpLimits {
            asset_deadline: SHORT,
            ..limits()
        },
    )
    .await;

    // Exempt: a live response outlives three deadlines.
    let mut live = TcpStream::connect(server.addr).await.unwrap();
    live.write_all(get_request("/live").as_bytes())
        .await
        .unwrap();
    read_head(&mut live, "\r\n\r\n").await;

    // Finished in time: its keep-alive connection serves a second request after the deadline.
    let mut fast = TcpStream::connect(server.addr).await.unwrap();
    fast.write_all(get_request("/asset-fast").as_bytes())
        .await
        .unwrap();
    read_head(&mut fast, "done").await;

    // Overdue: cut.
    let mut slow = TcpStream::connect(server.addr).await.unwrap();
    slow.write_all(get_request("/asset-slow").as_bytes())
        .await
        .unwrap();
    read_head(&mut slow, "\r\n\r\n").await;
    assert!(closed(slow).await, "an overdue asset response was not cut");

    // After the overdue one is gone (past two deadlines), the other two are untouched.
    assert_eq!(server.stats.open(), 2);
    fast.write_all(get_request("/asset-fast").as_bytes())
        .await
        .unwrap();
    read_head(&mut fast, "done").await;
    drop(live);
    drop(fast);
    server.stop().await;
}

// ---- HTTP/2 ----------------------------------------------------------------------------------

type H2Send = hyper::client::conn::http2::SendRequest<AxumBody>;

fn h2_limits() -> HttpLimits {
    HttpLimits {
        http2: true,
        ..limits()
    }
}

/// An h2 client (prior knowledge) and its connection task, which resolves when the connection
/// ends.
async fn h2_client(addr: SocketAddr) -> (H2Send, JoinHandle<()>) {
    let tcp = TcpStream::connect(addr).await.unwrap();
    let (send, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tcp))
            .await
            .unwrap();
    (
        send,
        tokio::spawn(async move {
            let _ = conn.await;
        }),
    )
}

fn h2_get(path: &str) -> Request {
    Request::builder()
        .uri(format!("http://test{path}"))
        .body(AxumBody::empty())
        .unwrap()
}

/// A hand-written h2 peer: it announces a zero initial stream window (so no DATA can ever be
/// sent), requests one path, acknowledges every SETTINGS and PING it receives, ignores GOAWAY
/// and never closes. What it saw, and when, is its report.
pub(super) struct ZeroWindowPeer {
    /// The HEADERS reply arrived.
    pub(super) saw_response_head: bool,
    /// Time of the first GOAWAY frame, from the request.
    pub(super) goaway_at: Option<Duration>,
    /// Time the server closed the TCP connection, from the request.
    pub(super) closed_at: Option<Duration>,
}

fn h2_frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut f = len.to_be_bytes()[1..].to_vec();
    f.push(ty);
    f.push(flags);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

impl ZeroWindowPeer {
    const SETTINGS: u8 = 4;
    const PING: u8 = 6;
    const GOAWAY: u8 = 7;
    const HEADERS: u8 = 1;
    const ACK: u8 = 1;

    async fn run(addr: SocketAddr, path: &str) -> Self {
        Self::run_on(TcpStream::connect(addr).await.unwrap(), path).await
    }

    /// The same peer over any stream (a paused-clock test uses an in-memory pipe).
    pub(super) async fn run_on<S>(mut s: S, path: &str) -> Self
    where
        S: AsyncReadExt + AsyncWriteExt + Unpin,
    {
        let mut hello = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        // SETTINGS_INITIAL_WINDOW_SIZE (4) = 0.
        hello.extend(h2_frame(Self::SETTINGS, 0, 0, &[0, 4, 0, 0, 0, 0]));
        // HEADERS (END_STREAM | END_HEADERS): GET, http, the path, an authority, as plain
        // HPACK literals.
        let mut block = vec![0x82, 0x86, 0x04, u8::try_from(path.len()).unwrap()];
        block.extend_from_slice(path.as_bytes());
        block.extend_from_slice(&[0x01, 4]);
        block.extend_from_slice(b"test");
        hello.extend(h2_frame(Self::HEADERS, 0x5, 1, &block));
        s.write_all(&hello).await.unwrap();
        let sent = tokio::time::Instant::now();
        let mut report = Self {
            saw_response_head: false,
            goaway_at: None,
            closed_at: None,
        };
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];
        let deadline = tokio::time::Instant::now() + GUARD;
        loop {
            // Whole frames out of the buffer first.
            while buf.len() >= 9 {
                let len =
                    usize::from(buf[0]) << 16 | usize::from(buf[1]) << 8 | usize::from(buf[2]);
                if buf.len() < 9 + len {
                    break;
                }
                let (ty, flags) = (buf[3], buf[4]);
                let payload = buf[9..9 + len].to_vec();
                buf.drain(..9 + len);
                match ty {
                    Self::SETTINGS if flags & Self::ACK == 0 => {
                        s.write_all(&h2_frame(Self::SETTINGS, Self::ACK, 0, &[]))
                            .await
                            .unwrap();
                    }
                    Self::PING if flags & Self::ACK == 0 => {
                        s.write_all(&h2_frame(Self::PING, Self::ACK, 0, &payload))
                            .await
                            .unwrap();
                    }
                    Self::GOAWAY => {
                        report.goaway_at.get_or_insert(sent.elapsed());
                    }
                    Self::HEADERS => report.saw_response_head = true,
                    _ => {}
                }
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, s.read(&mut chunk)).await {
                Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                Ok(_) => {
                    report.closed_at = Some(sent.elapsed());
                    return report;
                }
                Err(_) => return report,
            }
        }
    }
}

/// A stream held at zero window by a peer that acks every ping and ignores GOAWAY: a handler's
/// abort sends GOAWAY at the deadline and closes the connection one grace later, and the
/// stream's memory is freed before `ended` fires (R9, criterion 6).
#[tokio::test(flavor = "multi_thread")]
async fn an_aborted_h2_connection_with_a_zero_window_stream_is_closed_and_its_memory_freed() {
    let token = Arc::new(());
    let (ended, mut ended_rx) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/stuck",
        get({
            // A weak handle: the router never pins the token, only the response body does.
            let token = Arc::downgrade(&token);
            move |Extension(control): Extension<ConnectionControl>| {
                let held = token.upgrade();
                let ended = ended.clone();
                let token = token.clone();
                async move {
                    tokio::spawn(async move {
                        tokio::time::sleep(SHORT).await;
                        control.abort();
                        control.ended().await;
                        let _ = ended.send(token.strong_count());
                    });
                    Response::new(Endless::body(held, None, SLOW_DROP))
                }
            }
        }),
    );
    // The stall limit is far off: a zero h2 window is not a pending TCP write.
    let server = Server::start(router, h2_limits()).await;
    let peer = tokio::spawn(ZeroWindowPeer::run(server.addr, "/stuck"));

    let freed = tokio::time::timeout(GUARD, ended_rx.recv())
        .await
        .expect("ended never fired")
        .unwrap();
    assert_eq!(freed, 1, "the stream was still pinned when `ended` fired");
    let report = peer.await.unwrap();
    assert!(report.saw_response_head, "the stream was never started");
    let goaway = report.goaway_at.expect("no GOAWAY was sent");
    let closed = report.closed_at.expect("the connection was never closed");
    // The exact times are asserted under a paused clock (`bounds_paused`).
    let _ = (goaway, closed);
    assert_eq!(Arc::strong_count(&token), 1);
    server.stop().await;
}

/// An h2 connection with no open stream is closed after the idle limit; one with an open
/// stream is not.
#[tokio::test(flavor = "multi_thread")]
async fn an_idle_h2_connection_is_closed_but_one_with_an_open_stream_is_not() {
    let router = Router::new()
        .route("/quick", get(|| async { "ok" }))
        .route("/open", get(|| async { held(None) }));
    let server = Server::start(
        router,
        HttpLimits {
            h2_idle: SHORT,
            ..h2_limits()
        },
    )
    .await;

    // A connection with one stream that stays open (its body never ends).
    let (mut open_send, open_conn) = h2_client(server.addr).await;
    open_send.ready().await.unwrap();
    let _open = open_send.send_request(h2_get("/open")).await.unwrap();

    // A connection whose only stream finishes: idle.
    let (mut idle_send, idle_conn) = h2_client(server.addr).await;
    idle_send.ready().await.unwrap();
    let mut response = idle_send.send_request(h2_get("/quick")).await.unwrap();
    while let Some(frame) =
        std::future::poll_fn(|cx| Pin::new(response.body_mut()).poll_frame(cx)).await
    {
        frame.unwrap();
    }
    tokio::time::timeout(GUARD, idle_conn)
        .await
        .expect("the idle h2 connection was never closed")
        .unwrap();
    // The idle one is gone (its count drops a moment after its client sees the close); the
    // one with the open stream is the one left.
    tokio::time::timeout(GUARD, async {
        while server.stats.open() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the idle connection was never released");
    assert!(!open_conn.is_finished());
    drop(open_send);
    server.stop().await;
}

/// An h2 connection that never sends a request is closed at the first-request deadline.
#[tokio::test(flavor = "multi_thread")]
async fn an_h2_connection_that_sends_no_request_is_closed_at_the_first_request_deadline() {
    let server = Server::start(
        health(),
        HttpLimits {
            header_read_timeout: SHORT,
            ..h2_limits()
        },
    )
    .await;
    let (_send, conn) = h2_client(server.addr).await;
    tokio::time::timeout(GUARD, conn)
        .await
        .expect("the silent h2 connection was never closed")
        .unwrap();
    server.stop().await;
}

/// The loopback listener stays HTTP/1 (ADR 0008): an h2 preface gets an HTTP/1 answer or a close,
/// never an h2 SETTINGS frame.
#[tokio::test(flavor = "multi_thread")]
async fn h2_is_off_by_default() {
    let server = Server::start(health(), limits()).await;
    let mut tcp = TcpStream::connect(server.addr).await.unwrap();
    let mut hello = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    hello.extend_from_slice(&[0, 0, 0, 4, 0, 0, 0, 0, 0]);
    tcp.write_all(&hello).await.unwrap();
    // Until the server closes, or the hang guard.
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), tcp.read_to_end(&mut reply)).await;
    let is_h2_settings = reply.len() >= 9 && reply[3] == 4 && reply[0] == 0 && reply[1] == 0;
    assert!(
        !is_h2_settings,
        "an h2 SETTINGS frame came back on an http1-only listener: {reply:?}"
    );
    assert!(
        reply.is_empty() || reply.starts_with(b"HTTP/1."),
        "not an HTTP/1 answer: {reply:?}"
    );
    server.stop().await;
}

/// The reviewer's probe, on h1: `ended` must not fire before the response body is freed, seen from
/// a waiter on another OS thread (hyper drops its socket before the body, so the guard must be
/// released by the connection task after both).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_h1_ended_fires_only_after_the_response_body_is_freed() {
    let token = Arc::new(());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let weak = Arc::downgrade(&token);
    let router = Router::new().route(
        "/stuck",
        get(move |Extension(c): Extension<ConnectionControl>| {
            let held = weak.upgrade();
            let weak = weak.clone();
            let tx = tx.clone();
            async move {
                // The waiter lives on its own OS thread and runtime: no scheduler luck.
                let waiter = c.clone();
                std::thread::spawn(move || {
                    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        rt.block_on(waiter.ended());
                        let _ = tx.send(weak.strong_count());
                    }
                });
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    c.abort();
                });
                Response::new(Endless::body(held, None, SLOW_DROP))
            }
        }),
    );
    let server = Server::start(
        router,
        HttpLimits {
            write_stall: GUARD,
            ..limits()
        },
    )
    .await;
    let mut client = TcpStream::connect(server.addr).await.unwrap();
    client
        .write_all(get_request("/stuck").as_bytes())
        .await
        .unwrap();
    let mut b = [0u8; 16];
    let _ = client.read(&mut b).await.unwrap();
    let count = tokio::time::timeout(GUARD, rx.recv())
        .await
        .expect("ended never fired")
        .unwrap();
    assert_eq!(count, 1, "the body was still alive when `ended` fired");
    drop(client);
    server.stop().await;
}

// ---- HTTP/1 idle and graceful stop -----------------------------------------------------------

/// A stop lets a request in flight finish and then ends its connection, instead of waiting out
/// the grace period for a keep-alive connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_lets_a_response_in_flight_finish_and_does_not_wait_for_the_grace() {
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/slow",
        get(move || {
            let started = started_tx.clone();
            async move {
                let _ = started.send(());
                tokio::time::sleep(Duration::from_millis(500)).await;
                "finished"
            }
        }),
    );
    let grace = Duration::from_secs(20);
    let server = Server::start(router, HttpLimits { grace, ..limits() }).await;
    let mut client = TcpStream::connect(server.addr).await.unwrap();
    client
        .write_all(get_request("/slow").as_bytes())
        .await
        .unwrap();
    started_rx.recv().await.unwrap();
    server.stop.cancel();
    read_head(&mut client, "finished").await;
    tokio::time::timeout(GUARD, server.task)
        .await
        .unwrap()
        .unwrap();
    assert!(
        closed(client).await,
        "the connection stayed open after the stop"
    );
}

#[test]
fn the_connection_bounds_are_the_documented_ones() {
    assert_eq!(http::WRITE_STALL, Duration::from_secs(10));
    assert_eq!(http::H2_IDLE, Duration::from_secs(30));
    assert_eq!(http::ASSET_DEADLINE, Duration::from_secs(120));
    assert_eq!(http::ABORT_GRACE, GRACE);
    let d = HttpLimits::default();
    assert_eq!(d.write_stall, http::WRITE_STALL);
    assert_eq!(d.h2_idle, http::H2_IDLE);
    assert_eq!(d.asset_deadline, http::ASSET_DEADLINE);
    assert!(!d.http2, "h2 is off on the loopback listener");
    // ADR 0008 section 4, the values the SETTINGS and ping tests cannot see.
    assert_eq!(http::H2_MAX_PENDING_RESETS, 20);
    assert_eq!(http::H2_SEND_BUF, 400 * 1024);
    assert_eq!(http::H2_KEEP_ALIVE_INTERVAL, Duration::from_secs(20));
    assert_eq!(http::H2_KEEP_ALIVE_TIMEOUT, Duration::from_secs(10));
    assert_eq!(http::H2_MAX_STREAMS, 16);
    assert_eq!(http::H2_STREAM_WINDOW, 64 * 1024);
    assert_eq!(http::H2_CONNECTION_WINDOW, 256 * 1024);
    assert_eq!(http::H2_MAX_FRAME, 32 * 1024);
    assert_eq!(http::H2_MAX_HEADER_LIST, 16 * 1024);
}
