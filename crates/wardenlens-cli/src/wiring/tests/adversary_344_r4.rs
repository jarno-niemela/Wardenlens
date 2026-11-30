//! Adversarial tests for #344 round 4 (PR #400 at 2b03d2a): the terminal write stall forces the
//! guard's release from inside the socket's `poll_write`, while hyper's connection (h1) or the
//! connection's stream tasks (h2) still own the response body. `ConnectionControl::ended`
//! promises that it resolves only once "every stream task and response body of the connection is
//! gone", and the r2 ruling made the release follow the body's drop.
//!
//! The oracle is deterministic (no clock, no scheduler luck): the response body itself records,
//! in its `Drop`, whether the guard (open count, permit, `ended`) was already released at the
//! moment it is freed.

use std::io;
use std::pin::{Pin, pin};
use std::sync::Mutex;
use std::task::{Context, Poll, Waker};

use axum::Router;
use axum::body::{Body as AxumBody, Bytes};
use axum::extract::Extension;
use axum::http::Response;
use axum::routing::get;
use hyper::body::{Body, Frame};
use tokio::io::DuplexStream;
use wardenlens_api::ConnectionControl;
use wardenlens_ingest::CancelToken;

use super::bounds::get_request;
use super::*;

const HOUR: Duration = Duration::from_secs(3600);
const PIPE: usize = 4096;
const STALL: Duration = Duration::from_secs(10);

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
        write_stall: STALL,
        h2_idle: HOUR * 10,
        asset_deadline: HOUR * 10,
        grace: Duration::from_millis(200),
        http2: false,
    }
}

/// What the body saw when it was freed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AtDrop {
    /// `ConnectionStats::open()` at that moment (the guard's `Counted` is still alive iff 1).
    open: usize,
    /// `ConnectionControl::ended()` had already resolved.
    ended: bool,
}

/// 64 KiB chunks for ever; on drop, reports whether the guard was already released.
struct Witness {
    chunk: Bytes,
    stats: ConnectionStats,
    control: ConnectionControl,
    report: Arc<Mutex<Option<AtDrop>>>,
}

impl Body for Witness {
    type Data = Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        Poll::Ready(Some(Ok(Frame::data(self.chunk.clone()))))
    }
}

impl Drop for Witness {
    fn drop(&mut self) {
        let ended = {
            let mut fut = pin!(self.control.ended());
            fut.as_mut()
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_ready()
        };
        *self.report.lock().unwrap() = Some(AtDrop {
            open: self.stats.open(),
            ended,
        });
    }
}

fn witness_router(stats: &ConnectionStats, report: &Arc<Mutex<Option<AtDrop>>>) -> Router {
    let stats = stats.clone();
    let report = Arc::clone(report);
    Router::new().route(
        "/big",
        get(move |Extension(control): Extension<ConnectionControl>| {
            let stats = stats.clone();
            let report = Arc::clone(&report);
            async move {
                Response::new(AxumBody::new(Witness {
                    chunk: Bytes::from(vec![0u8; 64 * 1024]),
                    stats,
                    control,
                    report,
                }))
            }
        }),
    )
}

async fn body_freed(report: &Arc<Mutex<Option<AtDrop>>>) -> AtDrop {
    tokio::time::timeout(HOUR, async {
        loop {
            if let Some(r) = *report.lock().unwrap() {
                return r;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the stalled response body was never freed")
}

/// h1: a reader that never reads is cut by the write stall. The body must be freed while the
/// guard is still held (the release follows the body's drop, as on every other path).
#[tokio::test(start_paused = true)]
async fn on_h1_the_write_stall_releases_the_guard_only_after_the_response_body_is_freed() {
    let stats_slot = ConnectionStats::default();
    let report = Arc::new(Mutex::new(None));
    // The stats handed to `serve` must be the ones the body reads.
    let (feed, rx) = mpsc::unbounded_channel();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        Pipes(rx),
        witness_router(&stats_slot, &report),
        limits(),
        stats_slot.clone(),
        stop.clone(),
    ));
    let (mut client, server) = tokio::io::duplex(PIPE);
    feed.send(server).unwrap();
    client
        .write_all(get_request("/big").as_bytes())
        .await
        .unwrap();
    // From here on the client never reads.
    let seen = body_freed(&report).await;
    assert_eq!(
        seen,
        AtDrop {
            open: 1,
            ended: false
        },
        "the stall released the permit / fired `ended` while the response body was still alive"
    );
    drop(client);
    stop.cancel();
    let _ = tokio::time::timeout(HOUR, task).await;
}

fn frame(ty: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap();
    let mut f = len.to_be_bytes()[1..].to_vec();
    f.push(ty);
    f.push(flags);
    f.extend_from_slice(&stream.to_be_bytes());
    f.extend_from_slice(payload);
    f
}

/// h2: a peer that opens every flow-control window and then never reads the TCP stream: the
/// server's socket write stalls. The stream task owns the body; it must be freed before the
/// guard is released (`ended` promises every stream task and body is gone).
#[tokio::test(start_paused = true)]
async fn on_h2_the_write_stall_releases_the_guard_only_after_the_stream_body_is_freed() {
    let stats = ConnectionStats::default();
    let report = Arc::new(Mutex::new(None));
    let (feed, rx) = mpsc::unbounded_channel();
    let stop = CancelToken::new();
    let task = tokio::spawn(http::serve(
        Pipes(rx),
        witness_router(&stats, &report),
        HttpLimits {
            http2: true,
            ..limits()
        },
        stats.clone(),
        stop.clone(),
    ));
    let (mut client, server) = tokio::io::duplex(PIPE);
    feed.send(server).unwrap();
    let mut hello = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    // SETTINGS_INITIAL_WINDOW_SIZE = 2^31 - 1.
    hello.extend(frame(4, 0, 0, &[0, 4, 0x7f, 0xff, 0xff, 0xff]));
    // Connection window to the maximum.
    let inc: u32 = 0x7fff_ffff - 65_535;
    hello.extend(frame(8, 0, 0, &inc.to_be_bytes()));
    let path = "/big";
    let mut block = vec![0x82, 0x86, 0x04, u8::try_from(path.len()).unwrap()];
    block.extend_from_slice(path.as_bytes());
    block.extend_from_slice(&[0x01, 4]);
    block.extend_from_slice(b"test");
    hello.extend(frame(1, 0x5, 1, &block));
    client.write_all(&hello).await.unwrap();
    // From here on the client never reads.
    let seen = body_freed(&report).await;
    assert_eq!(
        seen,
        AtDrop {
            open: 1,
            ended: false
        },
        "the stall released the permit / fired `ended` while the h2 stream body was still alive"
    );
    drop(client);
    stop.cancel();
    let _ = tokio::time::timeout(HOUR, task).await;
}

/// Control: the same h1 body cut by a handler-free stop past the grace keeps the r2 order (the
/// body is freed before the release). Shows the oracle accepts the correct order.
#[tokio::test(start_paused = true)]
async fn control_a_stop_past_the_grace_frees_the_body_before_the_release() {
    let stats = ConnectionStats::default();
    let report = Arc::new(Mutex::new(None));
    let (feed, stats2, stop, task) = {
        let (feed, rx) = mpsc::unbounded_channel();
        let stop = CancelToken::new();
        let task = tokio::spawn(http::serve(
            Pipes(rx),
            witness_router(&stats, &report),
            HttpLimits {
                write_stall: HOUR * 10,
                ..limits()
            },
            stats.clone(),
            stop.clone(),
        ));
        (feed, stats.clone(), stop, task)
    };
    let (mut client, server) = tokio::io::duplex(PIPE);
    feed.send(server).unwrap();
    client
        .write_all(get_request("/big").as_bytes())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(stats2.open(), 1);
    stop.cancel();
    let _ = tokio::time::timeout(HOUR, task).await;
    let seen = body_freed(&report).await;
    assert_eq!(
        seen,
        AtDrop {
            open: 1,
            ended: false
        }
    );
    drop(client);
}
