//! Adversarial tests for #344 round 2 (PR #400 at 4b2df84): the guard in the IO wrapper and the
//! kill of an upgraded socket, when the upgraded socket's owner is not polling it (a write-only
//! WebSocket waiting for frames from a camera that is down). Paused clock over in-memory pipes.

use std::io;
use std::sync::Mutex;

use axum::Router;
use axum::body::Body as AxumBody;
use axum::extract::Request;
use axum::http::{Response, StatusCode};
use axum::routing::get;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, DuplexStream};
use tokio::time::Instant;
use wardenlens_api::ConnectionControl;
use wardenlens_ingest::CancelToken;

use super::bounds::get_request;
use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const PIPE: usize = 4096;
const ABORT_GRACE: Duration = Duration::from_secs(1);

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
}

fn limits() -> HttpLimits {
    HttpLimits {
        max_connections: 1,
        header_read_timeout: HOUR * 10,
        write_stall: HOUR * 10,
        h2_idle: HOUR * 10,
        asset_deadline: HOUR * 10,
        grace: Duration::from_millis(200),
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
        }
    }

    fn connect(&self) -> DuplexStream {
        let (client, server) = tokio::io::duplex(PIPE);
        self.feed.send(server).unwrap();
        client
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

const UPGRADE: &[u8] =
    b"GET /up HTTP/1.1\r\nHost: test\r\nConnection: upgrade\r\nUpgrade: wltest\r\n\r\n";

/// An upgrade route whose owner writes `hi` and then waits for something else (`release`),
/// without polling the socket: a write-only stream whose source has gone quiet.
fn quiet_owner_router() -> (
    Router,
    mpsc::UnboundedReceiver<ConnectionControl>,
    oneshot::Sender<()>,
) {
    let (control_tx, control_rx) = mpsc::unbounded_channel();
    let (release, release_rx) = oneshot::channel::<()>();
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));
    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route(
            "/up",
            get(move |req: Request| {
                let control_tx = control_tx.clone();
                let release_rx = Arc::clone(&release_rx);
                async move {
                    if let Some(c) = req.extensions().get::<ConnectionControl>().cloned() {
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
                        if let Some(r) = release {
                            let _ = r.await;
                        }
                        drop(io);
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
    (router, control_rx, release)
}

/// `ConnectionControl::abort` promises that an upgraded socket "is shut down after one second".
/// An owner that is not polling the socket at that moment must not keep it, or its permit, open.
#[tokio::test(start_paused = true)]
async fn abort_closes_an_upgraded_socket_whose_owner_is_not_polling_it() {
    let (router, mut controls, release) = quiet_owner_router();
    let p = Paused::start(router, limits());
    let mut first = p.connect();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let control = controls.recv().await.unwrap();
    let at = Instant::now();
    control.abort();
    let mut rest = Vec::new();
    let closed = tokio::time::timeout(ABORT_GRACE * 60, first.read_to_end(&mut rest)).await;
    assert!(
        closed.is_ok(),
        "the upgraded socket was still open {:?} after the abort (permit held: open = {})",
        at.elapsed(),
        p.stats.open()
    );
    drop(release);
}

/// After an abort, the one permit must come back within the abort grace + 1 s even when the
/// upgraded socket's owner is idle.
#[tokio::test(start_paused = true)]
async fn abort_returns_the_permit_of_an_idle_upgraded_socket() {
    let (router, mut controls, release) = quiet_owner_router();
    let p = Paused::start(router, limits());
    let mut first = p.connect();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    controls.recv().await.unwrap().abort();
    let mut second = p.connect();
    second
        .write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    let served = tokio::time::timeout(
        ABORT_GRACE + Duration::from_secs(1),
        read_until(&mut second, "200 OK"),
    )
    .await;
    assert!(
        served.is_ok(),
        "the permit was not returned after the abort; open = {}",
        p.stats.open()
    );
    drop(release);
    drop(first);
}

/// "serve returns only after teardown": a stop past the grace must not return while an upgraded
/// socket (and its permit and open count) is still alive.
#[tokio::test(start_paused = true)]
async fn serve_does_not_return_while_an_idle_upgraded_socket_is_open() {
    let (router, _controls, release) = quiet_owner_router();
    let p = Paused::start(router, limits());
    let mut first = p.connect();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let stats = p.stats.clone();
    p.stop.cancel();
    tokio::time::timeout(HOUR, p.task)
        .await
        .expect("serve never returned")
        .unwrap();
    assert_eq!(
        stats.open(),
        0,
        "serve returned with an upgraded connection still open"
    );
    drop(release);
}

/// Same claim with an owner that does poll the socket (it reads): when serve returns the socket
/// must already be closed, not merely flagged for closing.
#[tokio::test(start_paused = true)]
async fn serve_returns_only_after_a_reading_upgraded_socket_is_dropped() {
    let router = Router::new().route(
        "/up",
        get(|req: Request| async move {
            let on = hyper::upgrade::on(req);
            tokio::spawn(async move {
                let Ok(up) = on.await else { return };
                let mut io = TokioIo::new(up);
                if io.write_all(b"hi").await.is_err() {
                    return;
                }
                let mut b = [0u8; 64];
                while matches!(io.read(&mut b).await, Ok(n) if n > 0) {}
                // Some async cleanup before the socket is dropped (a close frame, a log).
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                drop(io);
            });
            Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header("connection", "upgrade")
                .header("upgrade", "wltest")
                .body(AxumBody::empty())
                .unwrap_or_default()
        }),
    );
    let p = Paused::start(router, limits());
    let mut first = p.connect();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let stats = p.stats.clone();
    p.stop.cancel();
    tokio::time::timeout(HOUR, p.task)
        .await
        .expect("serve never returned")
        .unwrap();
    assert_eq!(
        stats.open(),
        0,
        "serve returned before the upgraded socket was dropped"
    );
}

/// The same, with no cleanup at all in the owner: it drops the socket as soon as its read fails.
#[tokio::test(start_paused = true)]
async fn serve_returns_only_after_a_reading_upgraded_socket_with_no_cleanup_is_dropped() {
    let router = Router::new().route(
        "/up",
        get(|req: Request| async move {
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
            Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header("connection", "upgrade")
                .header("upgrade", "wltest")
                .body(AxumBody::empty())
                .unwrap_or_default()
        }),
    );
    let p = Paused::start(router, limits());
    let mut first = p.connect();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    let stats = p.stats.clone();
    p.stop.cancel();
    tokio::time::timeout(HOUR, p.task)
        .await
        .expect("serve never returned")
        .unwrap();
    assert_eq!(
        stats.open(),
        0,
        "serve returned before the upgraded socket was dropped"
    );
}

/// A handler that aborts and still answers `101`: the upgraded socket (its owner reads) is
/// closed within the abort grace, measured from the abort.
#[tokio::test(start_paused = true)]
async fn an_abort_before_the_101_still_closes_the_upgraded_socket_within_the_grace() {
    let router = Router::new().route(
        "/up",
        get(|req: Request| async move {
            if let Some(c) = req.extensions().get::<ConnectionControl>() {
                c.abort();
            }
            let on = hyper::upgrade::on(req);
            tokio::spawn(async move {
                let Ok(up) = on.await else { return };
                let mut io = TokioIo::new(up);
                let mut b = [0u8; 64];
                while matches!(io.read(&mut b).await, Ok(n) if n > 0) {}
            });
            Response::builder()
                .status(StatusCode::SWITCHING_PROTOCOLS)
                .header("connection", "upgrade")
                .header("upgrade", "wltest")
                .body(AxumBody::empty())
                .unwrap_or_default()
        }),
    );
    let p = Paused::start(router, limits());
    let mut first = p.connect();
    let at = Instant::now();
    first.write_all(UPGRADE).await.unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(HOUR, first.read_to_end(&mut rest))
        .await
        .expect("never closed")
        .unwrap();
    assert!(at.elapsed() <= ABORT_GRACE, "closed at {:?}", at.elapsed());
    tokio::time::timeout(HOUR, async {
        while p.stats.open() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the permit never came back");
}
