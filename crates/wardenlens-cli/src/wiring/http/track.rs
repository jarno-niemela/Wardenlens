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
        match self.peer {
            Some(peer) => {
                req.extensions_mut().insert(ConnectInfo(peer));
            }
            None => {
                req.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
            }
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
/// * an HTTP/2 connection with no open stream for `h2_idle`.
pub(super) async fn idle(
    mut rx: watch::Receiver<Activity>,
    first_request: Duration,
    h2_idle: Duration,
) {
    loop {
        let now = *rx.borrow_and_update();
        let wait = if now.requests == 0 {
            Some(first_request)
        } else if now.h2 && now.open == 0 {
            Some(h2_idle)
        } else {
            None
        };
        match wait {
            Some(limit) => {
                tokio::select! {
                    () = tokio::time::sleep(limit) => return,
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
