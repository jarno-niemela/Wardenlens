//! Adversarial tests for #344 (connection bounds, PR #400): the stop path past its grace, the
//! abort handle and `ended` on an upgraded connection, the HTTP/2 settings the h2 path announces,
//! and regression checks for HTTP/1 keep-alive, pipelining and the header timeout.
//!
//! A real clock is used only as a hang guard or as an upper bound; no branch depends on it.

#![expect(
    clippy::no_effect_underscore_binding,
    clippy::chunks_exact_to_as_chunks,
    clippy::doc_markdown,
    reason = "the adversary's file is kept verbatim as delivered; only these lint exemptions were added"
)]

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant as StdInstant;

use axum::Router;
use axum::body::{Body as AxumBody, Bytes};
use axum::extract::Request;
use axum::http::{Response, StatusCode};
use axum::routing::get;
use hyper::body::{Body, Frame};
use hyper_util::rt::TokioIo;
use wardenlens_api::ConnectionControl;
use wardenlens_ingest::CancelToken;

use super::*;

const SHORT: Duration = Duration::from_secs(1);
const GRACE: Duration = Duration::from_secs(1);
const GUARD: Duration = Duration::from_secs(30);

/// A 64 KiB chunk for ever; dropping it blocks `drop_delay` before releasing `_held`.
struct Endless {
    chunk: Bytes,
    drop_delay: Duration,
    _held: Option<Arc<()>>,
}

impl Endless {
    fn body(held: Option<Arc<()>>, drop_delay: Duration) -> AxumBody {
        AxumBody::new(Self {
            chunk: Bytes::from(vec![0u8; 64 * 1024]),
            drop_delay,
            _held: held,
        })
    }
}

impl Drop for Endless {
    fn drop(&mut self) {
        // Test-only: widens the window in which an early `ended` is visible.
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

fn limits() -> HttpLimits {
    HttpLimits {
        write_stall: SHORT,
        header_read_timeout: GUARD,
        h2_idle: GUARD,
        asset_deadline: GUARD,
        grace: Duration::from_secs(2),
        ..HttpLimits::default()
    }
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

    async fn stop(self) {
        self.stop.cancel();
        tokio::time::timeout(GUARD, self.task)
            .await
            .expect("the accept loop stops")
            .unwrap();
    }
}

async fn read_until(s: &mut TcpStream, want: &str) -> String {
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
    String::from_utf8_lossy(&seen).into_owned()
}

/// Reads until the peer closes; `false` if it is still open after `within`.
async fn closed_within(mut s: TcpStream, within: Duration) -> bool {
    tokio::time::timeout(within, async {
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

fn get_request(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nHost: test\r\n\r\n")
}

const UPGRADE: &[u8] =
    b"GET /up HTTP/1.1\r\nHost: test\r\nConnection: upgrade\r\nUpgrade: wltest\r\n\r\n";

fn switching() -> Response<AxumBody> {
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("connection", "upgrade")
        .header("upgrade", "wltest")
        .body(AxumBody::empty())
        .unwrap_or_default()
}

// ---- raw h2 -----------------------------------------------------------------------------------

const H2_SETTINGS: u8 = 4;
const H2_PING: u8 = 6;
const H2_HEADERS: u8 = 1;
const H2_WINDOW_UPDATE: u8 = 8;
const H2_ACK: u8 = 1;
const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

fn h2_frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut f = len.to_be_bytes()[1..].to_vec();
    f.push(ty);
    f.push(flags);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

fn h2_get_headers(path: &str) -> Vec<u8> {
    let mut block = vec![0x82, 0x86, 0x04, u8::try_from(path.len()).unwrap()];
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    h2_frame(H2_HEADERS, 0x5, 1, &block)
}

/// Splits whole frames off `buf`: `(type, flags, payload)`.
fn take_frames(buf: &mut Vec<u8>) -> Vec<(u8, u8, Vec<u8>)> {
    let mut out = Vec::new();
    while buf.len() >= 9 {
        let len = usize::from(buf[0]) << 16 | usize::from(buf[1]) << 8 | usize::from(buf[2]);
        if buf.len() < 9 + len {
            break;
        }
        out.push((buf[3], buf[4], buf[9..9 + len].to_vec()));
        buf.drain(..9 + len);
    }
    out
}

// ---- the stop past its grace ------------------------------------------------------------------

/// `serve` ends with `tasks.shutdown().await`, documented as "Whatever is left is aborted, which
/// closes those sockets", and `TaskSet::shutdown` as "aborts every task and waits until each has
/// dropped what it owned". But the grace `timeout` owns the `JoinSet` that `join_all` took, so a
/// timed-out grace drops it (abort only, no join) and `shutdown` joins an empty set: `serve`
/// returns while the connection task, its permit, its count and the handler's state are alive.
///
/// Current-thread runtime and `serve` awaited inline, so nothing else runs between the grace
/// running out and the assertions: the result is deterministic.
#[tokio::test]
async fn a_stop_past_the_grace_has_closed_every_connection_when_serve_returns() {
    let token = Arc::new(());
    let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
    let weak = Arc::downgrade(&token);
    let router = Router::new().route(
        "/hang",
        get(move || {
            let held = weak.upgrade();
            let started = started_tx.clone();
            async move {
                let _held = held;
                let _ = started.send(());
                std::future::pending::<()>().await;
                "never"
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = ConnectionStats::default();
    let stop = CancelToken::new();
    let (keep_tx, keep_rx) = oneshot::channel::<()>();
    let client = tokio::spawn(async move {
        let mut c = TcpStream::connect(addr).await.unwrap();
        c.write_all(get_request("/hang").as_bytes()).await.unwrap();
        let _ = keep_rx.await;
        drop(c);
    });
    let stopper = {
        let stop = stop.clone();
        tokio::spawn(async move {
            started_rx.recv().await.unwrap();
            stop.cancel();
        })
    };
    tokio::time::timeout(
        GUARD,
        http::serve(
            listener,
            router,
            HttpLimits {
                grace: Duration::from_millis(200),
                ..limits()
            },
            stats.clone(),
            stop,
        ),
    )
    .await
    .expect("serve returned");
    let open = stats.open();
    let pinned = Arc::strong_count(&token);
    let _ = keep_tx.send(());
    let _ = client.await;
    let _ = stopper.await;
    assert_eq!(
        open, 0,
        "serve returned with a connection still counted open"
    );
    assert_eq!(
        pinned, 1,
        "serve returned while a dropped connection's handler state was still alive"
    );
}

/// The same path on h2: a stop that runs out of grace aborts the connection task without
/// running its `exec.shutdown()`, so `ended` fires while the stream task (and the body it owns)
/// is still alive: the ordering ADR 0004's amendment states ("`ended()` resolves when the
/// connection task and its stream tasks are gone") does not hold on a stop.
#[tokio::test(flavor = "multi_thread")]
async fn on_a_stop_past_the_grace_ended_fires_only_after_the_h2_stream_body_is_freed() {
    let token = Arc::new(());
    let (ended_tx, mut ended_rx) = mpsc::unbounded_channel::<usize>();
    let (started_tx, mut started_rx) = mpsc::unbounded_channel::<()>();
    let weak = Arc::downgrade(&token);
    let router = Router::new().route(
        "/stuck",
        get(move |req: Request| {
            let held = weak.upgrade();
            let ended = ended_tx.clone();
            let started = started_tx.clone();
            let weak = weak.clone();
            let control = req.extensions().get::<ConnectionControl>().cloned();
            async move {
                if let Some(control) = control {
                    tokio::spawn(async move {
                        control.ended().await;
                        let _ = ended.send(weak.strong_count());
                    });
                }
                let _ = started.send(());
                Response::new(Endless::body(held, Duration::from_millis(300)))
            }
        }),
    );
    let server = Server::start(
        router,
        HttpLimits {
            http2: true,
            write_stall: GUARD,
            grace: Duration::from_millis(200),
            ..limits()
        },
    )
    .await;
    // A peer with a zero stream window that keeps reading and acking: no TCP stall.
    let addr = server.addr;
    let peer = tokio::spawn(async move {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let mut hello = PREFACE.to_vec();
        hello.extend(h2_frame(H2_SETTINGS, 0, 0, &[0, 4, 0, 0, 0, 0]));
        hello.extend(h2_get_headers("/stuck"));
        s.write_all(&hello).await.unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let _ = tokio::time::timeout(GUARD, async {
            loop {
                for (ty, flags, payload) in take_frames(&mut buf) {
                    if ty == H2_SETTINGS && flags & H2_ACK == 0 {
                        let _ = s.write_all(&h2_frame(H2_SETTINGS, H2_ACK, 0, &[])).await;
                    } else if ty == H2_PING && flags & H2_ACK == 0 {
                        let _ = s.write_all(&h2_frame(H2_PING, H2_ACK, 0, &payload)).await;
                    }
                }
                match s.read(&mut chunk).await {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => return,
                }
            }
        })
        .await;
    });
    tokio::time::timeout(GUARD, started_rx.recv())
        .await
        .expect("the handler ran")
        .unwrap();
    server.stop().await;
    let count = tokio::time::timeout(GUARD, ended_rx.recv())
        .await
        .expect("ended never fired")
        .unwrap();
    let _ = peer.await;
    assert_eq!(
        count, 1,
        "`ended` fired while the aborted stream's body was still alive"
    );
}

// ---- the abort handle and `ended` on an upgraded connection ------------------------------------

/// `ConnectionControl::ended` is documented as "Resolves once the connection task has ended and
/// its socket is closed". On an upgraded HTTP/1 connection hyper's connection future resolves at
/// the `101`, so `ended` fires while the upgraded socket is open and in use.
#[tokio::test(flavor = "multi_thread")]
async fn ended_does_not_resolve_while_an_upgraded_socket_is_still_open() {
    let (ended_tx, mut ended_rx) = mpsc::unbounded_channel::<()>();
    let router = Router::new().route(
        "/up",
        get(move |req: Request| {
            let ended = ended_tx.clone();
            async move {
                if let Some(control) = req.extensions().get::<ConnectionControl>().cloned() {
                    tokio::spawn(async move {
                        control.ended().await;
                        let _ = ended.send(());
                    });
                }
                let on = hyper::upgrade::on(req);
                tokio::spawn(async move {
                    let Ok(up) = on.await else { return };
                    let mut io = TokioIo::new(up);
                    if io.write_all(b"hi").await.is_err() {
                        return;
                    }
                    let mut b = [0u8; 64];
                    while matches!(io.read(&mut b).await, Ok(n) if n > 0) {}
                });
                switching()
            }
        }),
    );
    let server = Server::start(router, limits()).await;
    let mut client = TcpStream::connect(server.addr).await.unwrap();
    client.write_all(UPGRADE).await.unwrap();
    read_until(&mut client, "hi").await;
    // The upgraded socket is open and both ends hold it.
    let early = tokio::time::timeout(Duration::from_secs(2), ended_rx.recv()).await;
    drop(client);
    server.stop().await;
    assert!(
        early.is_err(),
        "`ended` resolved while the upgraded socket was still open"
    );
}

/// R9 and the `abort` doc: "on HTTP/1 the connection is closed". After an upgrade the accept
/// loop has already dropped its `ConnectionEnd`, so `abort` from the upgraded task is a no-op and
/// the socket stays open.
#[tokio::test(flavor = "multi_thread")]
async fn abort_from_an_upgraded_connection_closes_its_socket() {
    let router = Router::new().route(
        "/up",
        get(move |req: Request| async move {
            let control = req.extensions().get::<ConnectionControl>().cloned();
            let on = hyper::upgrade::on(req);
            tokio::spawn(async move {
                let Ok(up) = on.await else { return };
                let mut io = TokioIo::new(up);
                if io.write_all(b"hi").await.is_err() {
                    return;
                }
                if let Some(c) = control {
                    c.abort();
                }
                let mut b = [0u8; 64];
                while matches!(io.read(&mut b).await, Ok(n) if n > 0) {}
            });
            switching()
        }),
    );
    let server = Server::start(router, limits()).await;
    let mut client = TcpStream::connect(server.addr).await.unwrap();
    client.write_all(UPGRADE).await.unwrap();
    read_until(&mut client, "hi").await;
    let started = StdInstant::now();
    let closed = closed_within(client, GRACE + Duration::from_secs(4)).await;
    server.stop().await;
    assert!(
        closed,
        "an aborted upgraded connection was still open {:?} after the abort",
        started.elapsed()
    );
}

// ---- the h2 path's settings -------------------------------------------------------------------

/// ADR 0008 section 4 fixes the h2 parameters on `Builder::http2()`: `max_concurrent_streams`
/// 16 and `initial_stream_window_size` 64 KiB (the pre-auth memory bound of 128 MiB is computed
/// from them). The `http2` switch this PR adds serves h2 with hyper's defaults (200 streams,
/// 1 MiB windows).
#[tokio::test(flavor = "multi_thread")]
async fn the_h2_listener_announces_the_adr_0008_stream_and_window_limits() {
    let server = Server::start(
        Router::new().route("/health", get(|| async { "ok" })),
        HttpLimits {
            http2: true,
            ..limits()
        },
    )
    .await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    let mut hello = PREFACE.to_vec();
    hello.extend(h2_frame(H2_SETTINGS, 0, 0, &[]));
    s.write_all(&hello).await.unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let settings = tokio::time::timeout(GUARD, async {
        loop {
            for (ty, flags, payload) in take_frames(&mut buf) {
                if ty == H2_SETTINGS && flags & H2_ACK == 0 {
                    return payload;
                }
            }
            let n = s.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed before SETTINGS");
            buf.extend_from_slice(&chunk[..n]);
        }
    })
    .await
    .expect("no SETTINGS frame");
    let mut announced = std::collections::BTreeMap::new();
    for pair in settings.chunks_exact(6) {
        let id = u16::from_be_bytes([pair[0], pair[1]]);
        let value = u32::from_be_bytes([pair[2], pair[3], pair[4], pair[5]]);
        announced.insert(id, value);
    }
    drop(s);
    server.stop().await;
    assert_eq!(
        announced.get(&3),
        Some(&16),
        "SETTINGS_MAX_CONCURRENT_STREAMS: {announced:?}"
    );
    assert_eq!(
        announced.get(&4),
        Some(&65_536),
        "SETTINGS_INITIAL_WINDOW_SIZE: {announced:?}"
    );
}

// ---- coverage that should hold ---------------------------------------------------------------

/// An h2 peer that opens its windows wide and then never reads the socket fills the kernel
/// buffers: the write stall must close the connection and free the body (R3 on h2).
#[tokio::test(flavor = "multi_thread")]
async fn an_h2_peer_that_never_reads_the_socket_is_cut_by_the_write_stall() {
    let token = Arc::new(());
    let weak = Arc::downgrade(&token);
    let router = Router::new().route(
        "/big",
        get(move || {
            let held = weak.upgrade();
            async move { Response::new(Endless::body(held, Duration::ZERO)) }
        }),
    );
    let server = Server::start(
        router,
        HttpLimits {
            http2: true,
            ..limits()
        },
    )
    .await;
    let mut s = TcpStream::connect(server.addr).await.unwrap();
    let mut hello = PREFACE.to_vec();
    // INITIAL_WINDOW_SIZE = 2^31 - 1, and the connection window opened to the same.
    hello.extend(h2_frame(H2_SETTINGS, 0, 0, &[0, 4, 0x7f, 0xff, 0xff, 0xff]));
    hello.extend(h2_frame(
        H2_WINDOW_UPDATE,
        0,
        0,
        &(0x7fff_ffffu32 - 65_535).to_be_bytes(),
    ));
    hello.extend(h2_get_headers("/big"));
    s.write_all(&hello).await.unwrap();
    // From here on the peer reads nothing.
    tokio::time::timeout(GUARD, async {
        while server.stats.open() > 0 || Arc::strong_count(&token) > 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("an h2 connection whose peer never reads kept its permit");
    drop(s);
    server.stop().await;
}

/// Pipelined HTTP/1 requests in one write are all answered on the http1::Builder path.
#[tokio::test(flavor = "multi_thread")]
async fn pipelined_h1_requests_are_all_answered() {
    let router = Router::new()
        .route("/a", get(|| async { "alpha" }))
        .route("/b", get(|| async { "bravo" }));
    let server = Server::start(router, limits()).await;
    let mut c = TcpStream::connect(server.addr).await.unwrap();
    let both = format!("{}{}", get_request("/a"), get_request("/b"));
    c.write_all(both.as_bytes()).await.unwrap();
    let seen = read_until(&mut c, "bravo").await;
    assert!(seen.contains("alpha"));
    // Keep-alive: a third request on the same socket.
    c.write_all(get_request("/a").as_bytes()).await.unwrap();
    read_until(&mut c, "alpha").await;
    drop(c);
    server.stop().await;
}

/// A slow request head is still cut by the HTTP/1 header timeout (no regression from the
/// builder change), and the permit comes back.
#[tokio::test(flavor = "multi_thread")]
async fn a_partial_h1_head_is_closed_by_the_header_timeout() {
    let server = Server::start(
        Router::new().route("/a", get(|| async { "alpha" })),
        HttpLimits {
            header_read_timeout: SHORT,
            ..limits()
        },
    )
    .await;
    let mut c = TcpStream::connect(server.addr).await.unwrap();
    c.write_all(b"GET /a HTTP/1.1\r\nHost: te").await.unwrap();
    assert!(
        closed_within(c, GUARD).await,
        "a partial head was never closed"
    );
    tokio::time::timeout(GUARD, async {
        while server.stats.open() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("permit returned");
    server.stop().await;
}

/// Calling the abort handle twice, and after the connection ended, never panics and the second
/// connection on the server is untouched.
#[tokio::test(flavor = "multi_thread")]
async fn an_abort_after_the_connection_ended_is_harmless() {
    let (ctl_tx, mut ctl_rx) = mpsc::unbounded_channel::<ConnectionControl>();
    let router = Router::new().route(
        "/a",
        get(move |req: Request| {
            let tx = ctl_tx.clone();
            async move {
                if let Some(c) = req.extensions().get::<ConnectionControl>().cloned() {
                    let _ = tx.send(c);
                }
                "alpha"
            }
        }),
    );
    let server = Server::start(router, limits()).await;
    let mut first = TcpStream::connect(server.addr).await.unwrap();
    first.write_all(get_request("/a").as_bytes()).await.unwrap();
    read_until(&mut first, "alpha").await;
    let control = ctl_rx.recv().await.unwrap();
    drop(first);
    tokio::time::timeout(GUARD, control.ended())
        .await
        .expect("ended after the client closed");
    control.abort();
    control.abort();
    drop(control.start_asset_deadline());
    let mut second = TcpStream::connect(server.addr).await.unwrap();
    second
        .write_all(get_request("/a").as_bytes())
        .await
        .unwrap();
    read_until(&mut second, "alpha").await;
    drop(second);
    server.stop().await;
}
