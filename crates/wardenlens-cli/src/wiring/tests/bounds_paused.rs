//! The exact connection bounds of #344 under a paused clock (TEST-5): `http::serve` is driven
//! over in-memory pipes, with the limits injected, so every bound is asserted at its ticket value
//! and no test waits for real time. Real-socket tests (`bounds`) are hang guards only.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::Router;
use axum::body::Body as AxumBody;
use axum::extract::{Extension, Request};
use axum::http::{Response, StatusCode};
use axum::routing::get;
use hyper::body::Body;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, DuplexStream};
use tokio::time::Instant;
use wardenlens_api::ConnectionControl;
use wardenlens_ingest::CancelToken;

use super::bounds::{Endless, ZeroWindowPeer, get_request, held};
use super::*;

const STALL: Duration = Duration::from_secs(10);
const DEADLINE: Duration = Duration::from_secs(5);
const GRACE: Duration = Duration::from_secs(1);
/// Longer than any test runs on the virtual clock.
const HOUR: Duration = Duration::from_secs(3600);
const PIPE: usize = 4096;

/// Connections handed to `serve` by the test.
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

struct Paused {
    feed: mpsc::UnboundedSender<DuplexStream>,
    stats: ConnectionStats,
    stop: CancelToken,
    task: JoinHandle<()>,
    t0: Instant,
}

/// Limits that end nothing by themselves: each test shrinks the one it is about.
fn limits() -> HttpLimits {
    HttpLimits {
        max_connections: 1,
        header_read_timeout: HOUR * 10,
        write_stall: HOUR * 10,
        h2_idle: HOUR * 10,
        asset_deadline: HOUR * 10,
        grace: Duration::from_secs(20),
        http2: false,
    }
}

impl Paused {
    fn start(router: Router, limits: HttpLimits) -> Self {
        let (feed, rx) = mpsc::unbounded_channel();
        let stats = ConnectionStats::default();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            Pipes(rx),
            router,
            limits,
            stats.clone(),
            stop.clone(),
        ));
        Self {
            feed,
            stats,
            stop,
            task,
            t0: Instant::now(),
        }
    }

    /// A new client end; the server end is queued for the accept loop.
    fn connect(&self, buf: usize) -> DuplexStream {
        let (client, server) = tokio::io::duplex(buf);
        self.feed.send(server).unwrap();
        client
    }

    /// Waits (virtual time, in `step`s) until `open` connections are left; the time it took.
    async fn until_open(&self, open: usize, step: Duration) -> Duration {
        let from = Instant::now();
        tokio::time::timeout(HOUR * 2, async {
            while self.stats.open() != open {
                tokio::time::sleep(step).await;
            }
        })
        .await
        .expect("the open count never reached the expected value");
        from.elapsed()
    }

    async fn stop(self) -> Duration {
        let from = Instant::now();
        self.stop.cancel();
        tokio::time::timeout(HOUR, self.task)
            .await
            .expect("serve never returned")
            .unwrap();
        from.elapsed()
    }
}

async fn read_until<R: AsyncRead + Unpin>(s: &mut R, want: &str) {
    let mut seen = Vec::new();
    let mut b = [0u8; 1024];
    while !String::from_utf8_lossy(&seen).contains(want) {
        let n = s.read(&mut b).await.unwrap();
        assert!(n > 0, "closed before {want}");
        seen.extend_from_slice(&b[..n]);
    }
}

fn health() -> Router {
    Router::new().route("/health", get(|| async { "ok" }))
}

/// A second client on a one-permit server: when is it served?
async fn second_served_at(p: &Paused) -> Duration {
    let mut second = p.connect(PIPE);
    second
        .write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    read_until(&mut second, "200 OK").await;
    p.t0.elapsed()
}

// ---- the write stall ---------------------------------------------------------------------------

/// A reader that never reads gets the permit back within stall + 1 s (and not before the stall).
#[tokio::test(start_paused = true)]
async fn a_reader_that_never_reads_returns_its_permit_within_stall_plus_one_second() {
    let router = health().route(
        "/big",
        get(|| async { Response::new(Endless::body(None, None, Duration::ZERO)) }),
    );
    let p = Paused::start(
        router,
        HttpLimits {
            write_stall: STALL,
            ..limits()
        },
    );
    let mut first = p.connect(PIPE);
    first
        .write_all(get_request("/big").as_bytes())
        .await
        .unwrap();
    let served = second_served_at(&p).await;
    assert!(served >= STALL, "served at {served:?}, before the stall");
    assert!(
        served <= STALL + Duration::from_secs(1),
        "the permit came back at {served:?}"
    );
    drop(first);
    p.stop().await;
}

// ---- the abort handle --------------------------------------------------------------------------

/// h1: a handler's abort at the deadline closes the connection within deadline + 1 s.
#[tokio::test(start_paused = true)]
async fn on_h1_an_abort_closes_the_connection_within_the_deadline_plus_one_second() {
    let router = health().route(
        "/stuck",
        get(|Extension(c): Extension<ConnectionControl>| async move {
            tokio::spawn(async move {
                tokio::time::sleep(DEADLINE).await;
                c.abort();
            });
            Response::new(Endless::body(None, None, Duration::ZERO))
        }),
    );
    let p = Paused::start(router, limits());
    let mut first = p.connect(PIPE);
    first
        .write_all(get_request("/stuck").as_bytes())
        .await
        .unwrap();
    let served = second_served_at(&p).await;
    assert!(served >= DEADLINE + GRACE, "closed at {served:?}, early");
    assert!(
        served <= DEADLINE + GRACE,
        "the connection closed at {served:?}"
    );
    drop(first);
    p.stop().await;
}

/// h2: a zero-window stream held by a peer that acks pings and ignores GOAWAY. GOAWAY at the
/// deadline, the hard close one grace later, the permit and the body freed.
#[tokio::test(start_paused = true)]
async fn on_h2_an_abort_sends_goaway_at_the_deadline_and_closes_within_one_second() {
    let token = Arc::new(());
    let weak = Arc::downgrade(&token);
    let (ended, mut ended_rx) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/stuck",
        get(move |Extension(c): Extension<ConnectionControl>| {
            let held = weak.upgrade();
            let ended = ended.clone();
            let weak = weak.clone();
            async move {
                tokio::spawn(async move {
                    tokio::time::sleep(DEADLINE).await;
                    c.abort();
                    c.ended().await;
                    let _ = ended.send(weak.strong_count());
                });
                Response::new(Endless::body(held, None, Duration::ZERO))
            }
        }),
    );
    let p = Paused::start(
        router,
        HttpLimits {
            http2: true,
            ..limits()
        },
    );
    let peer = tokio::spawn(ZeroWindowPeer::run_on(p.connect(64 * 1024), "/stuck"));
    let report = peer.await.unwrap();
    assert!(report.saw_response_head);
    let goaway = report.goaway_at.expect("no GOAWAY");
    let closed = report.closed_at.expect("never closed");
    assert!(goaway >= DEADLINE, "GOAWAY at {goaway:?}");
    assert!(goaway <= DEADLINE + Duration::from_millis(1), "{goaway:?}");
    assert!(closed >= DEADLINE + GRACE, "closed at {closed:?}, early");
    assert!(closed <= DEADLINE + GRACE, "closed at {closed:?}");
    assert_eq!(ended_rx.recv().await.unwrap(), 1, "body alive at `ended`");
    p.until_open(0, Duration::from_millis(10)).await;
    assert_eq!(Arc::strong_count(&token), 1);
    p.stop().await;
}

// ---- upgraded sockets ----------------------------------------------------------------------------

const UPGRADE: &[u8] =
    b"GET /up HTTP/1.1\r\nHost: test\r\nConnection: upgrade\r\nUpgrade: wltest\r\n\r\n";

/// What the `/up` handler hands to the test.
struct Upgraded {
    control: mpsc::UnboundedReceiver<ConnectionControl>,
    release: oneshot::Sender<()>,
    ended: Arc<AtomicBool>,
}

/// An upgrade route whose upgraded task writes `hi`, then holds the socket until released or
/// until its I/O fails.
fn upgrade_router() -> (Router, Upgraded) {
    let (control_tx, control) = mpsc::unbounded_channel();
    let (release, release_rx) = oneshot::channel::<()>();
    let release_rx = Arc::new(std::sync::Mutex::new(Some(release_rx)));
    let ended = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&ended);
    let router = health().route(
        "/up",
        get(move |req: Request| {
            let control_tx = control_tx.clone();
            let release_rx = Arc::clone(&release_rx);
            let seen = Arc::clone(&seen);
            async move {
                if let Some(c) = req.extensions().get::<ConnectionControl>().cloned() {
                    let watch = c.clone();
                    tokio::spawn(async move {
                        watch.ended().await;
                        seen.store(true, Ordering::SeqCst);
                    });
                    let _ = control_tx.send(c);
                }
                let on = hyper::upgrade::on(req);
                tokio::spawn(async move {
                    let Ok(up) = on.await else { return };
                    let mut io = TokioIo::new(up);
                    if io.write_all(b"hi").await.is_err() {
                        return;
                    }
                    let release = release_rx.lock().unwrap().take();
                    let mut b = [0u8; 64];
                    tokio::select! {
                        () = async { match release { Some(r) => { let _ = r.await; } None => std::future::pending().await } } => {}
                        () = async { while matches!(io.read(&mut b).await, Ok(n) if n > 0) {} } => {}
                    }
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
    (
        router,
        Upgraded {
            control,
            release,
            ended,
        },
    )
}

/// The upgraded socket keeps the one connection permit for its whole life: a second client is
/// not served while it is open and is served once it is dropped; `ended` follows the socket.
#[tokio::test(start_paused = true)]
async fn an_upgraded_socket_holds_the_connection_permit_until_it_is_dropped() {
    let (router, up) = upgrade_router();
    let p = Paused::start(router, limits());
    let mut first = p.connect(PIPE);
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let mut second = p.connect(PIPE);
    second
        .write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    let early = tokio::time::timeout(HOUR, read_until(&mut second, "200 OK")).await;
    assert!(
        early.is_err(),
        "a second client was served over a held permit"
    );
    assert_eq!(p.stats.open(), 1);
    assert!(!up.ended.load(Ordering::SeqCst), "`ended` fired at the 101");
    up.release.send(()).unwrap();
    tokio::time::timeout(HOUR, read_until(&mut second, "200 OK"))
        .await
        .expect("the permit never came back after the upgraded socket was dropped");
    assert!(up.ended.load(Ordering::SeqCst));
    drop(first);
    p.stop().await;
}

/// `abort` from the upgraded connection fails its I/O and closes the socket one grace later.
#[tokio::test(start_paused = true)]
async fn an_abort_closes_an_upgraded_socket_one_grace_later() {
    let (router, mut up) = upgrade_router();
    let p = Paused::start(router, limits());
    let mut first = p.connect(PIPE);
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let control = up.control.recv().await.unwrap();
    let at = Instant::now();
    control.abort();
    let mut rest = Vec::new();
    first.read_to_end(&mut rest).await.unwrap();
    let took = at.elapsed();
    assert!(took >= GRACE, "the socket was cut after {took:?}, early");
    assert!(took <= GRACE + Duration::from_millis(2), "{took:?}");
    assert_eq!(second_served_at(&p).await, p.t0.elapsed());
    assert!(up.ended.load(Ordering::SeqCst));
    p.stop().await;
}

/// A stop past its grace fails the I/O of an upgraded socket too (it is not hyper's to close any
/// more): serve returns at the grace and the client sees the end of the stream.
#[tokio::test(start_paused = true)]
async fn a_stop_past_the_grace_closes_an_upgraded_socket() {
    let (router, up) = upgrade_router();
    let grace = Duration::from_millis(200);
    let p = Paused::start(router, HttpLimits { grace, ..limits() });
    let mut first = p.connect(PIPE);
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let took = p.stop().await;
    assert_eq!(took, grace);
    let mut rest = Vec::new();
    tokio::time::timeout(HOUR, first.read_to_end(&mut rest))
        .await
        .expect("the upgraded socket stayed open after the stop")
        .unwrap();
    drop(up.release);
}

// ---- the asset deadline ------------------------------------------------------------------------

/// Only a response that started the asset deadline is cut, within the deadline + 1 s.
#[tokio::test(start_paused = true)]
async fn an_overdue_asset_response_is_cut_within_the_deadline_plus_one_second() {
    let router = health()
        .route(
            "/asset-slow",
            get(|Extension(c): Extension<ConnectionControl>| async move {
                held(Some(c.start_asset_deadline()))
            }),
        )
        .route("/live", get(|| async { held(None) }));
    let p = Paused::start(
        router,
        HttpLimits {
            max_connections: 4,
            asset_deadline: DEADLINE,
            ..limits()
        },
    );
    let mut live = p.connect(PIPE);
    live.write_all(get_request("/live").as_bytes())
        .await
        .unwrap();
    let mut slow = p.connect(PIPE);
    slow.write_all(get_request("/asset-slow").as_bytes())
        .await
        .unwrap();
    read_until(&mut slow, "\r\n\r\n").await;
    assert_eq!(p.stats.open(), 2);
    let took = p.until_open(1, Duration::from_millis(50)).await;
    assert!(took >= DEADLINE, "cut after {took:?}, early");
    assert!(
        took <= DEADLINE + GRACE + Duration::from_millis(50),
        "cut after {took:?}"
    );
    // The live response is exempt: it outlives many deadlines.
    tokio::time::sleep(HOUR).await;
    assert_eq!(p.stats.open(), 1);
    drop(live);
    p.stop().await;
}

// ---- h2 idle and the first request ---------------------------------------------------------------

type H2Send = hyper::client::conn::http2::SendRequest<AxumBody>;

async fn h2_client(pipe: DuplexStream) -> H2Send {
    let (send, conn) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(pipe))
            .await
            .unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    send
}

fn h2_get(path: &str) -> Request {
    Request::builder()
        .uri(format!("http://test{path}"))
        .body(AxumBody::empty())
        .unwrap()
}

fn h2_limits() -> HttpLimits {
    HttpLimits {
        http2: true,
        ..limits()
    }
}

/// No open stream for 30 s closes an h2 connection; an open stream holds it for ever.
#[tokio::test(start_paused = true)]
async fn an_h2_connection_with_no_open_stream_is_closed_after_thirty_seconds() {
    let router = health().route("/open", get(|| async { held(None) }));
    let p = Paused::start(
        router,
        HttpLimits {
            h2_idle: http::H2_IDLE,
            max_connections: 2,
            ..h2_limits()
        },
    );
    let mut open = h2_client(p.connect(PIPE)).await;
    open.ready().await.unwrap();
    let _stream = open.send_request(h2_get("/open")).await.unwrap();
    let mut idle = h2_client(p.connect(PIPE)).await;
    idle.ready().await.unwrap();
    let mut response = idle.send_request(h2_get("/health")).await.unwrap();
    while let Some(frame) =
        std::future::poll_fn(|cx| Pin::new(response.body_mut()).poll_frame(cx)).await
    {
        frame.unwrap();
    }
    let done = Instant::now();
    assert_eq!(p.stats.open(), 2);
    p.until_open(1, Duration::from_millis(100)).await;
    let took = done.elapsed();
    assert!(took >= http::H2_IDLE, "closed after {took:?}, early");
    assert!(took <= http::H2_IDLE + GRACE, "closed after {took:?}");
    // The connection with the open stream outlives many idle limits.
    tokio::time::sleep(HOUR).await;
    assert_eq!(p.stats.open(), 1);
    p.stop().await;
}

/// A connection that sends no request is closed at the first-request deadline.
#[tokio::test(start_paused = true)]
async fn an_h2_connection_that_sends_no_request_is_closed_at_the_header_timeout() {
    let p = Paused::start(
        health(),
        HttpLimits {
            header_read_timeout: http::HEADER_READ_TIMEOUT,
            ..h2_limits()
        },
    );
    let _send = h2_client(p.connect(PIPE)).await;
    p.until_open(1, Duration::from_millis(1)).await;
    let took = p.until_open(0, Duration::from_millis(100)).await;
    assert!(
        took >= http::HEADER_READ_TIMEOUT,
        "closed after {took:?}, early"
    );
    assert!(took <= http::HEADER_READ_TIMEOUT + GRACE, "{took:?}");
    p.stop().await;
}

/// The h2 idle bound does not apply to HTTP/1.
#[tokio::test(start_paused = true)]
async fn an_idle_h1_connection_is_not_closed_by_the_h2_idle_bound() {
    let p = Paused::start(
        health(),
        HttpLimits {
            h2_idle: DEADLINE,
            ..limits()
        },
    );
    let mut c = p.connect(PIPE);
    c.write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    read_until(&mut c, "ok").await;
    tokio::time::sleep(HOUR).await;
    assert_eq!(p.stats.open(), 1);
    c.write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    read_until(&mut c, "ok").await;
    p.stop().await;
}

// ---- the stop ----------------------------------------------------------------------------------

/// A stop lets a response in flight finish and returns long before the grace.
#[tokio::test(start_paused = true)]
async fn a_stop_lets_a_response_in_flight_finish_and_returns_before_the_grace() {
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
    let p = Paused::start(router, limits());
    let mut c = p.connect(PIPE);
    c.write_all(get_request("/slow").as_bytes()).await.unwrap();
    started_rx.recv().await.unwrap();
    let took = p.stop().await;
    read_until(&mut c, "finished").await;
    assert_eq!(took, Duration::from_millis(500));
}

/// A stop past the grace tears the connection down at the grace: serve returns then, with the
/// connection closed and what the handler held freed.
#[tokio::test(start_paused = true)]
async fn a_stop_past_the_grace_returns_at_the_grace_with_everything_closed() {
    let token = Arc::new(());
    let weak = Arc::downgrade(&token);
    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let router = Router::new().route(
        "/hang",
        get(move || {
            let held = weak.upgrade();
            let started = started_tx.clone();
            async move {
                let kept = held;
                let _ = started.send(());
                std::future::pending::<()>().await;
                drop(kept);
                "never"
            }
        }),
    );
    let grace = Duration::from_millis(200);
    let p = Paused::start(router, HttpLimits { grace, ..limits() });
    let mut c = p.connect(PIPE);
    c.write_all(get_request("/hang").as_bytes()).await.unwrap();
    started_rx.recv().await.unwrap();
    let stats = p.stats.clone();
    let took = p.stop().await;
    assert_eq!(took, grace);
    assert_eq!(stats.open(), 0);
    assert_eq!(Arc::strong_count(&token), 1);
    let mut rest = Vec::new();
    c.read_to_end(&mut rest).await.unwrap();
}

// ---- the h2 parameters ---------------------------------------------------------------------------

/// ADR 0008 section 4: what the h2 listener announces to a fresh peer, in full.
#[tokio::test(start_paused = true)]
async fn the_h2_listener_announces_every_adr_0008_section_4_limit() {
    let p = Paused::start(health(), h2_limits());
    let mut s = p.connect(64 * 1024);
    let mut hello = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    hello.extend_from_slice(&[0, 0, 0, 4, 0, 0, 0, 0, 0]);
    s.write_all(&hello).await.unwrap();
    let mut settings = std::collections::BTreeMap::new();
    let mut connection_window = None;
    let mut buf: Vec<u8> = Vec::new();
    while settings.is_empty() || connection_window.is_none() {
        let mut chunk = [0u8; 1024];
        let n = s.read(&mut chunk).await.unwrap();
        assert!(n > 0, "closed before the settings");
        buf.extend_from_slice(&chunk[..n]);
        while buf.len() >= 9 {
            let len = usize::from(buf[0]) << 16 | usize::from(buf[1]) << 8 | usize::from(buf[2]);
            if buf.len() < 9 + len {
                break;
            }
            let (ty, flags) = (buf[3], buf[4]);
            let payload: Vec<u8> = buf[9..9 + len].to_vec();
            buf.drain(..9 + len);
            if ty == 4 && flags & 1 == 0 {
                for pair in payload.as_chunks::<6>().0 {
                    settings.insert(
                        u16::from_be_bytes([pair[0], pair[1]]),
                        u32::from_be_bytes([pair[2], pair[3], pair[4], pair[5]]),
                    );
                }
            } else if ty == 8 {
                connection_window = Some(u32::from_be_bytes([
                    payload[0], payload[1], payload[2], payload[3],
                ]));
            }
        }
    }
    assert_eq!(settings.get(&3), Some(&16), "max concurrent streams");
    assert_eq!(settings.get(&4), Some(&(64 * 1024)), "stream window");
    assert_eq!(settings.get(&5), Some(&(32 * 1024)), "max frame size");
    assert_eq!(settings.get(&6), Some(&(16 * 1024)), "max header list size");
    // 256 KiB connection window = the 64 KiB default plus this increment.
    assert_eq!(connection_window, Some(256 * 1024 - 65_535));
    drop(s);
    p.stop().await;
}

/// ADR 0008 section 4: `keep_alive_interval` 20 s and `keep_alive_timeout` 10 s. A peer with an
/// open stream that never answers pings is pinged at 20 s and closed at 30 s.
#[tokio::test(start_paused = true)]
async fn an_h2_peer_that_does_not_answer_pings_is_closed_ten_seconds_after_the_first() {
    let router = health().route("/open", get(|| async { held(None) }));
    let p = Paused::start(router, h2_limits());
    let mut s = p.connect(64 * 1024);
    let mut hello = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    hello.extend_from_slice(&[0, 0, 0, 4, 0, 0, 0, 0, 0]);
    // HEADERS (END_STREAM | END_HEADERS): GET http /open test.
    let block: Vec<u8> = [&[0x82, 0x86, 0x04, 5][..], b"/open", &[0x01, 4], b"test"].concat();
    hello.extend_from_slice(&[0, 0, u8::try_from(block.len()).unwrap(), 1, 5, 0, 0, 0, 1]);
    hello.extend_from_slice(&block);
    s.write_all(&hello).await.unwrap();
    let t0 = Instant::now();
    let mut ping_at = None;
    let mut buf: Vec<u8> = Vec::new();
    let closed_at = loop {
        let mut chunk = [0u8; 1024];
        let n = s.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break t0.elapsed();
        }
        buf.extend_from_slice(&chunk[..n]);
        while buf.len() >= 9 {
            let len = usize::from(buf[0]) << 16 | usize::from(buf[1]) << 8 | usize::from(buf[2]);
            if buf.len() < 9 + len {
                break;
            }
            // The peer answers SETTINGS (so the handshake completes) and nothing else.
            if buf[3] == 4 && buf[4] & 1 == 0 {
                s.write_all(&[0, 0, 0, 4, 1, 0, 0, 0, 0]).await.unwrap();
            }
            if buf[3] == 6 && buf[4] & 1 == 0 {
                ping_at.get_or_insert(t0.elapsed());
            }
            buf.drain(..9 + len);
        }
    };
    let ping = ping_at.expect("the server never pinged");
    assert!(ping >= Duration::from_secs(20), "pinged at {ping:?}");
    assert!(ping <= Duration::from_secs(21), "pinged at {ping:?}");
    assert!(
        closed_at >= Duration::from_secs(30),
        "closed at {closed_at:?}"
    );
    assert!(
        closed_at <= Duration::from_secs(31),
        "closed at {closed_at:?}"
    );
    p.stop().await;
}
