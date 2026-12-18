//! What the accept loop knows about one connection's requests (#344): how many streams are
//! open, whether any request has arrived, and whether the peer speaks HTTP/2. The idle monitor
//! reads it; the service wrapper writes it and hands each request the connection's control
//! handle.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::Router;
use axum::body::Body as ResponseBody;
use axum::extract::ConnectInfo;
use hyper::Request;
use hyper::Response;
use hyper::Version;
use hyper::body::{Body, Frame, Incoming, SizeHint};
use hyper::service::Service;
use hyper_util::service::TowerToHyperService;
use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_api::ConnectionControl;

/// A connection's request activity.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Activity {
    /// Requests seen so far; zero until the first request head arrives.
    pub(super) requests: u64,
    /// Streams (requests whose response body has not ended or been dropped) open now.
    pub(super) open: usize,
    /// A request arrived over HTTP/2.
    pub(super) h2: bool,
    /// Writes of response `DATA` so far while no stream was open: the tail of a body that hyper
    /// has handed to h2 and h2 is still sending (#704, `watch`). Only its changes matter.
    pub(super) tail_writes: u64,
    /// When h2 wrote a keep-alive `PING` whose ack has not come (`watch`).
    pub(super) ping: Option<Instant>,
    /// When the stream last accepted a write, and when the last one that carried response
    /// `DATA`. Changes are silent (no wake-up): the keep-alive monitor reads them when its own
    /// timer fires.
    pub(super) wrote: Option<Instant>,
    pub(super) wrote_data: Option<Instant>,
    /// When a byte last came from the peer (silent, like `wrote`).
    pub(super) heard: Option<Instant>,
}

/// h2 wrote response `DATA` to the socket. While a stream is open the count of open streams
/// already says so; with none open this is the tail of a body, and the idle clock restarts.
pub(super) fn data_sent(tx: &ActivityTx) {
    tx.send_if_modified(|a| {
        let tail = a.h2 && a.open == 0;
        if tail {
            a.tail_writes = a.tail_writes.wrapping_add(1);
        }
        tail
    });
}

/// The stream accepted a write, `data` when it carried response `DATA`. Silent: nobody is woken,
/// see [`Activity::wrote`].
pub(super) fn written(tx: &ActivityTx, data: bool) {
    tx.send_if_modified(|a| {
        let now = Instant::now();
        a.wrote = Some(now);
        if data {
            a.wrote_data = Some(now);
        }
        false
    });
}

/// h2 wrote a keep-alive `PING` request. Starts the clock of [`unresponsive`] unless one runs.
pub(super) fn ping_sent(tx: &ActivityTx) {
    tx.send_modify(|a| {
        a.ping.get_or_insert_with(Instant::now);
    });
}

/// A byte arrived from the peer: it is there, which defers the verdict on an unanswered `PING`
/// but does not answer it (hyper sends no second `PING` while one is unanswered). Silent.
pub(super) fn peer_heard(tx: &ActivityTx) {
    tx.send_if_modified(|a| {
        a.heard = Some(Instant::now());
        false
    });
}

/// The ack of the `PING` came: the question is answered.
pub(super) fn ping_acked(tx: &ActivityTx) {
    tx.send_if_modified(|a| a.ping.take().is_some());
}

/// The shared writer of [`Activity`].
pub(super) type ActivityTx = Arc<watch::Sender<Activity>>;

/// A fresh tracker and the receiver for the idle monitor.
pub(super) fn tracker() -> (ActivityTx, watch::Receiver<Activity>) {
    let (tx, rx) = watch::channel(Activity::default());
    (Arc::new(tx), rx)
}

/// Counts one open stream until dropped.
struct OpenStream(ActivityTx);

impl OpenStream {
    fn open(tx: &ActivityTx, h2: bool) -> Self {
        tx.send_modify(|a| {
            a.requests = a.requests.saturating_add(1);
            a.open = a.open.saturating_add(1);
            a.h2 |= h2;
        });
        Self(Arc::clone(tx))
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0.send_modify(|a| a.open = a.open.saturating_sub(1));
    }
}

/// The response body with the stream's open-count held until the body ends or is dropped.
struct Tracked {
    inner: ResponseBody,
    _open: OpenStream,
}

impl Body for Tracked {
    type Data = <ResponseBody as Body>::Data;
    type Error = <ResponseBody as Body>::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.get_mut().inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// The router, plus the control handle in each request's extensions and the open-stream count.
#[derive(Clone)]
pub(super) struct Tracking {
    inner: TowerToHyperService<Router>,
    control: ConnectionControl,
    activity: ActivityTx,
    peer: Option<SocketAddr>,
}

impl Tracking {
    pub(super) fn new(
        router: Router,
        control: ConnectionControl,
        activity: ActivityTx,
        peer: Option<SocketAddr>,
    ) -> Self {
        Self {
            inner: TowerToHyperService::new(router),
            control,
            activity,
            peer,
        }
    }
}

type Inner = TowerToHyperService<Router>;

impl Service<Request<Incoming>> for Tracking {
    type Response = Response<ResponseBody>;
    type Error = <Inner as Service<Request<Incoming>>>::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn call(&self, mut req: Request<Incoming>) -> Self::Future {
        let open = OpenStream::open(&self.activity, req.version() == Version::HTTP_2);
        // A client cannot forge the handle: the extension is set here, after parsing.
        req.extensions_mut().insert(self.control.clone());
        // The same for the peer (`axum`'s `ConnectInfo`, which the login reads): always the
        // socket's own address, never anything a request carried. No peer, no extension.
        if let Some(peer) = self.peer {
            req.extensions_mut().insert(ConnectInfo(peer));
        }
        let pending = self.inner.call(req);
        Box::pin(async move {
            let resp = pending.await?;
            Ok(resp.map(|inner| ResponseBody::new(Tracked { inner, _open: open })))
        })
    }
}

/// Resolves when the connection should be closed for idleness, and never otherwise:
///
/// * no request at all within `first_request` of the connection opening (the first-`HEADERS`
///   deadline of an HTTP/2 connection; HTTP/1 has its own header timeout);
/// * an HTTP/2 connection with no open stream for `h2_idle`, counted from the later of the last
///   stream's end and the last `DATA` write after it (#704: hyper ends a body when h2 has
///   buffered it, not when h2 has sent it; `watch` reports the sending).
pub(super) async fn idle(
    mut rx: watch::Receiver<Activity>,
    first_request: Duration,
    h2_idle: Duration,
) {
    // The clock restarts when the request activity changes, and only then: the keep-alive fields
    // of `Activity` (`ping`, `wrote`) change often and are not idleness.
    let mut seen = None;
    let mut deadline: Option<Instant> = None;
    loop {
        let now = *rx.borrow_and_update();
        let key = (now.requests, now.open, now.h2, now.tail_writes);
        if seen != Some(key) {
            seen = Some(key);
            let wait = if now.requests == 0 {
                Some(first_request)
            } else if now.h2 && now.open == 0 {
                Some(h2_idle)
            } else {
                None
            };
            deadline = wait.and_then(|limit| Instant::now().checked_add(limit));
        }
        match deadline {
            Some(at) => {
                tokio::select! {
                    () = tokio::time::sleep_until(at) => return,
                    changed = rx.changed() => if changed.is_err() {
                        std::future::pending::<()>().await;
                    },
                }
            }
            None => {
                if rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
    }
}

/// Resolves when an HTTP/2 peer has gone silent, and never otherwise (the keep-alive of ADR 0008
/// section 4, #704). hyper sends the `PING` every `keep_alive_interval`; this decides what an
/// unanswered one means. The peer is **dead** when `timeout` has passed since the latest of: the
/// `PING`'s write, any write the stream accepted, and any byte from the peer (only the `PING`'s
/// ack answers it, and ends the question); and, once response `DATA` has gone out, `tail` after
/// the last such write (the `PING` may sit behind that many bytes in the kernel's socket buffer
/// while the reader reads them steadily, and h2 has nothing left to write to show it). A write
/// pending too long is the write stall's, 10 s. hyper's own timeout cannot say any of this: a
/// `PING` queued behind the body of a slow but steady reader is acknowledged late for as long as
/// the buffers hold (about 10 s of the reader's rate, minutes for a modem), and hyper would cut a
/// connection that is delivering.
pub(super) async fn unresponsive(
    mut rx: watch::Receiver<Activity>,
    timeout: Duration,
    tail: Duration,
) {
    loop {
        let now = *rx.borrow_and_update();
        let due = match now.ping {
            Some(p) if now.h2 => [now.wrote, now.heard]
                .into_iter()
                .flatten()
                .fold(p, Instant::max)
                .checked_add(timeout)
                .into_iter()
                .chain(now.wrote_data.and_then(|d| d.checked_add(tail)))
                .max(),
            _ => None,
        };
        let Some(due) = due else {
            if rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
            continue;
        };
        if Instant::now() >= due {
            return;
        }
        tokio::select! {
            () = tokio::time::sleep_until(due) => {}
            changed = rx.changed() => if changed.is_err() {
                // No writer is left: the connection is ending anyway; the clock still runs.
                tokio::time::sleep_until(due).await;
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::timeout;

    const FIRST: Duration = Duration::from_secs(10);
    const IDLE: Duration = Duration::from_secs(30);

    fn monitor() -> (ActivityTx, tokio::task::JoinHandle<()>) {
        let (tx, rx) = tracker();
        (tx, tokio::spawn(idle(rx, FIRST, IDLE)))
    }

    async fn fires_within(h: &mut tokio::task::JoinHandle<()>, d: Duration) -> bool {
        timeout(d, h).await.is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_with_no_request_is_closed_at_the_first_request_deadline() {
        let (_tx, mut h) = monitor();
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn an_h2_connection_with_no_open_stream_is_closed_after_the_idle_limit() {
        let (tx, mut h) = monitor();
        drop(OpenStream::open(&tx, true));
        assert!(!fires_within(&mut h, Duration::from_millis(29_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_h2_stream_keeps_the_connection_for_ever() {
        let (tx, mut h) = monitor();
        let stream = OpenStream::open(&tx, true);
        assert!(!fires_within(&mut h, IDLE * 100).await);
        drop(stream);
        assert!(fires_within(&mut h, IDLE + Duration::from_millis(1)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn the_idle_clock_restarts_when_a_stream_closes() {
        let (tx, mut h) = monitor();
        let first = OpenStream::open(&tx, true);
        let second = OpenStream::open(&tx, true);
        drop(first);
        tokio::time::sleep(IDLE * 2).await;
        drop(second);
        assert!(!fires_within(&mut h, Duration::from_millis(29_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_h1_connection_is_left_to_hyper() {
        // A WebSocket upgrade ends its request and then idles for hours: not the monitor's call.
        let (tx, mut h) = monitor();
        drop(OpenStream::open(&tx, false));
        assert!(!fires_within(&mut h, IDLE * 1000).await);
    }

    #[tokio::test(start_paused = true)]
    async fn data_written_after_the_last_stream_ended_restarts_the_idle_clock() {
        let (tx, mut h) = monitor();
        drop(OpenStream::open(&tx, true));
        // A slow reader takes the tail of a body, a write every 20 s: never idle for 30 s.
        for _ in 0..5 {
            assert!(!fires_within(&mut h, Duration::from_secs(20)).await);
            data_sent(&tx);
        }
        // The last byte went out; now the clock runs out from the last write, not before.
        assert!(!fires_within(&mut h, Duration::from_millis(29_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn data_is_no_activity_on_h1_and_no_notification_while_a_stream_is_open() {
        let (tx, rx) = tracker();
        let mut rx = rx;
        drop(OpenStream::open(&tx, false));
        let _ = rx.borrow_and_update();
        data_sent(&tx);
        assert!(!rx.has_changed().unwrap(), "h1 data woke the monitor");
        let (tx, rx) = tracker();
        let mut rx = rx;
        let _open = OpenStream::open(&tx, true);
        let _ = rx.borrow_and_update();
        data_sent(&tx);
        assert!(
            !rx.has_changed().unwrap(),
            "a write woke the monitor mid-stream"
        );
    }

    const KEEP: Duration = Duration::from_secs(10);
    const TAIL: Duration = Duration::from_secs(30);

    fn watchdog(h2: bool) -> (ActivityTx, tokio::task::JoinHandle<()>) {
        let (tx, rx) = tracker();
        drop(OpenStream::open(&tx, h2));
        (tx, tokio::spawn(unresponsive(rx, KEEP, TAIL)))
    }

    #[tokio::test(start_paused = true)]
    async fn an_unanswered_ping_ends_the_connection_after_the_timeout_and_not_before() {
        let (tx, mut h) = watchdog(true);
        assert!(
            !fires_within(&mut h, IDLE * 10).await,
            "no PING, no verdict"
        );
        ping_sent(&tx);
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn the_ack_answers_the_ping() {
        let (tx, mut h) = watchdog(true);
        ping_sent(&tx);
        tokio::time::sleep(Duration::from_secs(9)).await;
        ping_acked(&tx);
        assert!(!fires_within(&mut h, IDLE * 10).await);
        // The next PING starts a fresh clock.
        ping_sent(&tx);
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_byte_from_the_peer_defers_the_verdict_and_does_not_answer_the_ping() {
        let (tx, mut h) = watchdog(true);
        ping_sent(&tx);
        tokio::time::sleep(Duration::from_secs(9)).await;
        peer_heard(&tx);
        assert!(tx.borrow().ping.is_some(), "a stray byte is no answer");
        // Ten seconds after that byte, and not before; then silence ends it, not 24 h.
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn bytes_from_the_peer_keep_deferring_while_they_come() {
        let (tx, mut h) = watchdog(true);
        ping_sent(&tx);
        for _ in 0..7 {
            assert!(!fires_within(&mut h, Duration::from_secs(9)).await);
            peer_heard(&tx);
        }
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn after_response_data_a_ping_gets_the_tail_not_ten_seconds() {
        // The last DATA went out at T; the PING (written at T too) sits behind the kernel's
        // buffer while the reader reads. Cut 30 s after T, not 10.
        let (tx, mut h) = watchdog(true);
        written(&tx, true);
        ping_sent(&tx);
        assert!(!fires_within(&mut h, Duration::from_millis(29_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn the_tail_is_for_data_not_for_other_writes() {
        let (tx, mut h) = watchdog(true);
        written(&tx, false);
        ping_sent(&tx);
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_data_write_does_not_shorten_a_newer_ping_clock() {
        let (tx, mut h) = watchdog(true);
        written(&tx, true);
        tokio::time::sleep(Duration::from_secs(100)).await;
        written(&tx, false);
        ping_sent(&tx);
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_that_progresses_defers_the_verdict_to_ten_seconds_after_it() {
        let (tx, mut h) = watchdog(true);
        ping_sent(&tx);
        // The PING sits behind a buffered body: writes keep being accepted every 9 s, a minute.
        for _ in 0..7 {
            assert!(!fires_within(&mut h, Duration::from_secs(9)).await);
            written(&tx, false);
        }
        // The writes stop: ten seconds after the last one, and not before.
        assert!(!fires_within(&mut h, Duration::from_millis(9_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_ping_on_a_connection_that_is_not_h2_is_no_verdict() {
        let (tx, mut h) = watchdog(false);
        ping_sent(&tx);
        assert!(!fires_within(&mut h, IDLE * 10).await);
    }

    #[tokio::test(start_paused = true)]
    async fn keep_alive_chatter_does_not_restart_the_idle_clock() {
        // `ping` and `wrote` change often; only requests, streams and DATA restart idleness.
        let (tx, mut h) = monitor();
        drop(OpenStream::open(&tx, true));
        for _ in 0..5 {
            assert!(!fires_within(&mut h, Duration::from_secs(5)).await);
            ping_sent(&tx);
            written(&tx, false);
            peer_heard(&tx);
            ping_acked(&tx);
        }
        assert!(!fires_within(&mut h, Duration::from_millis(4_999)).await);
        assert!(fires_within(&mut h, Duration::from_millis(2)).await);
    }

    #[test]
    fn the_open_count_never_underflows() {
        let (tx, _rx) = tracker();
        let s = OpenStream::open(&tx, false);
        tx.send_modify(|a| a.open = 0);
        drop(s);
        assert_eq!(tx.borrow().open, 0);
        assert_eq!(tx.borrow().requests, 1);
    }
}
