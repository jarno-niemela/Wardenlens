//! Adversarial tests for #344 round 3 (PR #400 at 81c0548): the write stall on an upgraded
//! socket whose owner keeps the socket after the error, and the kill of a real `TcpStream`.

#![expect(
    clippy::similar_names,
    reason = "the adversary's file is kept verbatim; only this exemption was added"
)]

use std::io;
use std::sync::Mutex;

use axum::Router;
use axum::body::Body as AxumBody;
use axum::extract::Request;
use axum::http::{Response, StatusCode};
use axum::routing::get;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, DuplexStream};
use wardenlens_api::ConnectionControl;
use wardenlens_ingest::CancelToken;

use super::bounds::get_request;
use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const PIPE: usize = 4096;
const STALL: Duration = Duration::from_secs(10);
/// Hang guard for the real-socket tests.
const GUARD: Duration = Duration::from_secs(30);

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

fn switching() -> Response<AxumBody> {
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header("connection", "upgrade")
        .header("upgrade", "wltest")
        .body(AxumBody::empty())
        .unwrap_or_default()
}

/// An upgrade owner that writes until the write fails, reports the error kind, and then keeps
/// the socket (it waits for `release`, e.g. the next frame from a camera) instead of dropping it.
fn keeps_socket_after_error_router() -> (
    Router,
    mpsc::UnboundedReceiver<io::ErrorKind>,
    oneshot::Sender<()>,
) {
    let (kinds_tx, kinds) = mpsc::unbounded_channel();
    let (release, release_rx) = oneshot::channel::<()>();
    let release_rx = Arc::new(Mutex::new(Some(release_rx)));
    let router = Router::new()
        .route("/health", get(|| async { "ok" }))
        .route(
            "/up",
            get(move |req: Request| {
                let kinds_tx = kinds_tx.clone();
                let release_rx = Arc::clone(&release_rx);
                async move {
                    let on = hyper::upgrade::on(req);
                    tokio::spawn(async move {
                        let Ok(up) = on.await else { return };
                        let mut io = TokioIo::new(up);
                        let chunk = vec![0u8; 64 * 1024];
                        let kind = loop {
                            if let Err(e) = io.write_all(&chunk).await {
                                break e.kind();
                            }
                        };
                        let _ = kinds_tx.send(kind);
                        let release = release_rx.lock().unwrap().take();
                        if let Some(r) = release {
                            let _ = r.await;
                        }
                        drop(io);
                    });
                    switching()
                }
            }),
        );
    (router, kinds, release)
}

/// Criteria 1-3: an upgraded connection whose peer never reads is *failed* at the write stall and
/// its permit comes back within the stall + 1 s, like a plain response. The stall must close the
/// connection, not merely fail one write and leave the socket (and the permit) to an owner that
/// does not drop it at once.
#[tokio::test(start_paused = true)]
async fn the_write_stall_returns_the_permit_of_an_upgraded_socket_whose_owner_keeps_it() {
    let (router, mut kinds, release) = keeps_socket_after_error_router();
    let (feed, rx) = mpsc::unbounded_channel();
    let stats = ConnectionStats::default();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        Pipes(rx),
        router,
        HttpLimits {
            write_stall: STALL,
            ..limits()
        },
        stats.clone(),
        stop.clone(),
    ));
    let (mut first, server) = tokio::io::duplex(PIPE);
    feed.send(server).unwrap();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "\r\n\r\n").await;
    // The first client never reads again.
    let kind = tokio::time::timeout(STALL * 3, kinds.recv())
        .await
        .expect("the upgraded write was never cut")
        .unwrap();
    assert_eq!(kind, io::ErrorKind::TimedOut);
    // The stall fired: within 1 s the permit must be back and a second client served.
    let (mut second, server) = tokio::io::duplex(PIPE);
    feed.send(server).unwrap();
    second
        .write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    let served =
        tokio::time::timeout(Duration::from_secs(1), read_until(&mut second, "200 OK")).await;
    assert!(
        served.is_ok(),
        "the stalled upgraded connection still holds its permit (open = {})",
        stats.open()
    );
    drop(release);
    drop(first);
    stop.cancel();
    let _ = tokio::time::timeout(HOUR, task).await;
}

/// The kill drops a real `TcpStream` held in the cell while the upgraded owner keeps its wrapper
/// and never polls it: the peer must see the connection end (EOF or reset, the client had sent
/// unread bytes) and the permit must come back. Real socket; the clock is a hang guard only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abort_closes_a_real_tcp_upgraded_socket_whose_owner_is_not_polling_it() {
    let (control_tx, mut controls) = mpsc::unbounded_channel::<ConnectionControl>();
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
                    switching()
                }
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stats = ConnectionStats::default();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        listener,
        router,
        limits(),
        stats.clone(),
        stop.clone(),
    ));
    let mut first = TcpStream::connect(addr).await.unwrap();
    first.write_all(UPGRADE).await.unwrap();
    read_until(&mut first, "hi").await;
    // Bytes the owner never reads: the close is a reset, which is fine, but it must happen.
    first.write_all(b"unread").await.unwrap();
    controls.recv().await.unwrap().abort();
    let mut b = [0u8; 64];
    let ended = tokio::time::timeout(GUARD, async {
        loop {
            match first.read(&mut b).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    })
    .await;
    assert!(ended.is_ok(), "the upgraded TCP socket was never closed");
    let mut second = TcpStream::connect(addr).await.unwrap();
    second
        .write_all(get_request("/health").as_bytes())
        .await
        .unwrap();
    tokio::time::timeout(GUARD, read_until(&mut second, "200 OK"))
        .await
        .expect("the permit never came back");
    drop(release);
    stop.cancel();
    tokio::time::timeout(GUARD, task)
        .await
        .expect("serve never returned")
        .unwrap();
    assert_eq!(stats.open(), 0);
}
