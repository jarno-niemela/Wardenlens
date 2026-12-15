//! Shared stand-ins of the live route tests (#301, #500): the fake ports, the fake hub and the
//! rig over the public API only (`router` + `with_live`). Included by the live test files with
//! `#[path = "common/live.rs"] mod live;`, next to `mod common;`. Synthetic data only.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, Response, header};
use http_body_util::BodyExt as _;
use tokio::sync::mpsc;
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{
    ConnectionControl, ConnectionEnd, LiveSettings, ShutdownSignal, connection_control, with_live,
};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, DisplayName, Host, LinkStatus,
    ModelRef, RtspPath, StreamSet,
};
use wardenlens_core::live::{
    ClientClassifier, LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveLimits,
    LiveLimitsInput, LiveSource, LiveSubscription, Mode, Stream,
};
use wardenlens_core::storage::{
    MemorySegmentFiles, StorageSnapshot, StorageStatus, StorageStatusError,
};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

use super::common;

pub(crate) const LIVE: &str = "/api/v1/cameras/cam-a/live";
pub(crate) const MS: Duration = Duration::from_millis(1);
pub(crate) const INIT: &[u8] = b"\0\0\0\x10ftypisom\0\0\0\0";
/// A client on the loopback interface: class `Local`.
pub(crate) const LOCAL: &str = "127.0.0.1:50000";
/// A client on a public address: class `Remote`.
pub(crate) const REMOTE: &str = "203.0.113.9:50000";

// ---- fake ports -----------------------------------------------------------------------------

/// The token registry; a lookup takes `delay` of (paused) time, like a slow credential store.
#[derive(Default)]
pub(crate) struct Tokens {
    records: Mutex<HashMap<String, TokenRecord>>,
    delay: Duration,
}

impl TokenStore for Tokens {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let out = self.records.lock().unwrap().get(id.as_str()).cloned();
        let delay = self.delay;
        async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(out)
        }
    }
}

pub(crate) fn camera(id: &str, sub: bool) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(
            RtspPath::new("/main").unwrap(),
            sub.then(|| RtspPath::new("/sub").unwrap()),
        ),
    )
}

/// `cam-a` (with a sub stream); `get` takes `delay` of (paused) time, like a real index lookup.
#[derive(Clone)]
pub(crate) struct Dir {
    pub(crate) delay: Duration,
}

impl CameraDirectory for Dir {
    fn list(&self) -> impl Future<Output = Result<Vec<Camera>, DirectoryError>> + Send {
        std::future::ready(Ok(vec![camera("cam-a", true)]))
    }
    fn get(
        &self,
        id: &CameraId,
    ) -> impl Future<Output = Result<Option<Camera>, DirectoryError>> + Send {
        let found = (id.as_str() == "cam-a").then(|| camera("cam-a", true));
        let delay = self.delay;
        async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(found)
        }
    }
}

pub(crate) struct NoStatus;

impl CameraStatus for NoStatus {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(None)
    }
}

pub(crate) struct NoStorage;

impl StorageStatus for NoStorage {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(StorageSnapshot::initial()))
    }
}

// ---- the fake hub ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct HubInner {
    pub(crate) hang: AtomicBool,
    feeds: Mutex<Vec<mpsc::UnboundedSender<LiveItem>>>,
    open: AtomicUsize,
    calls: AtomicUsize,
}

#[derive(Clone, Default)]
pub(crate) struct Hub(pub(crate) Arc<HubInner>);

impl Hub {
    pub(crate) fn push(&self, n: usize, item: LiveItem) {
        self.0.feeds.lock().unwrap()[n].send(item).unwrap();
    }
    pub(crate) fn fragment(&self, n: usize, seq: u64) {
        self.push(n, LiveItem::Fragment(fragment(seq)));
    }
    /// Subscriptions alive now.
    pub(crate) fn open(&self) -> usize {
        self.0.open.load(Ordering::SeqCst)
    }
    /// Subscribe calls so far.
    pub(crate) fn calls(&self) -> usize {
        self.0.calls.load(Ordering::SeqCst)
    }
    /// Ends every subscription as the hub going away does.
    pub(crate) fn drop_feeds(&self) {
        self.0.feeds.lock().unwrap().clear();
    }
    /// Makes the next subscribes wait for ever (or not).
    pub(crate) fn hang(&self, on: bool) {
        self.0.hang.store(on, Ordering::SeqCst);
    }
}

pub(crate) fn fragment(seq: u64) -> LiveFragment {
    let mut bytes = vec![0, 0, 0, 12, b'm', b'o', b'o', b'f'];
    bytes.extend_from_slice(&u32::try_from(seq).unwrap().to_be_bytes());
    LiveFragment::new(seq, seq * 3000, 3000, true, Bytes::from(bytes))
}

pub(crate) struct HubSub {
    init: LiveInit,
    rx: mpsc::UnboundedReceiver<LiveItem>,
    hub: Arc<HubInner>,
}

impl Drop for HubSub {
    fn drop(&mut self) {
        self.hub.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl LiveSubscription for HubSub {
    fn init(&self) -> &LiveInit {
        &self.init
    }
    async fn next(&mut self) -> LiveItem {
        self.rx
            .recv()
            .await
            .unwrap_or(LiveItem::End(LiveEndReason::SourceLost))
    }
}

impl LiveSource for Hub {
    type Subscription = HubSub;

    async fn subscribe(
        &self,
        _camera: &CameraId,
        _stream: Stream,
        _mode: Mode,
    ) -> Result<HubSub, LiveError> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        if self.0.hang.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        self.0.feeds.lock().unwrap().push(tx);
        self.0.open.fetch_add(1, Ordering::SeqCst);
        Ok(HubSub {
            init: LiveInit::new(
                "video/mp4; codecs=\"avc1.42001e\"".into(),
                Bytes::from_static(INIT),
                640,
                360,
            ),
            rx,
            hub: Arc::clone(&self.0),
        })
    }
}

// ---- the rig --------------------------------------------------------------------------------

pub(crate) struct Rig {
    pub(crate) app: Router,
    pub(crate) auth: Vec<String>,
    pub(crate) hub: Hub,
}

pub(crate) fn limits(f: impl FnOnce(&mut LiveLimitsInput)) -> LiveLimits {
    let mut input = LiveLimitsInput::default();
    f(&mut input);
    LiveLimits::new(input).unwrap()
}

/// `tokens` principals, a directory that takes `delay`, and the given classifier (`None`: the
/// default lists).
pub(crate) fn rig_classified(
    limits: LiveLimits,
    shutdown: ShutdownSignal,
    delay: Duration,
    tokens: usize,
    classifier: Option<ClientClassifier>,
) -> Rig {
    rig_built(limits, shutdown, delay, Duration::ZERO, tokens, classifier)
}

/// Like [`rig_classified`], with a credential lookup that takes `auth_delay` as well.
pub(crate) fn rig_built(
    limits: LiveLimits,
    shutdown: ShutdownSignal,
    delay: Duration,
    auth_delay: Duration,
    tokens: usize,
    classifier: Option<ClientClassifier>,
) -> Rig {
    let registry = Tokens {
        delay: auth_delay,
        ..Tokens::default()
    };
    let mut auth = Vec::new();
    for _ in 0..tokens {
        let token = Token::generate().unwrap();
        registry.records.lock().unwrap().insert(
            token.id().as_str().to_owned(),
            TokenRecord {
                digest: token.secret().digest(),
                revoked: false,
                role: Role::Viewer,
            },
        );
        auth.push(format!("Bearer {}", token.expose()));
    }
    let app = wardenlens_api::router(
        Arc::new(registry),
        Dir { delay },
        NoStatus,
        NoStorage,
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    let hub = Hub::default();
    let mut settings = LiveSettings::new(hub.clone(), limits, shutdown);
    if let Some(c) = classifier {
        settings = settings.with_classifier(c);
    }
    let app = with_live(app, settings);
    Rig { app, auth, hub }
}

/// A router with the API's own routes and one bearer token, and **no** live settings: the router
/// of a service that never called `with_live`. Returns the router and the token's header value.
pub(crate) fn bare_router() -> (Router, String) {
    let registry = Tokens::default();
    let token = Token::generate().unwrap();
    registry.records.lock().unwrap().insert(
        token.id().as_str().to_owned(),
        TokenRecord {
            digest: token.secret().digest(),
            revoked: false,
            role: Role::Viewer,
        },
    );
    let app = wardenlens_api::router(
        Arc::new(registry),
        Dir {
            delay: Duration::ZERO,
        },
        NoStatus,
        NoStorage,
        common::NoLister,
        MemorySegmentFiles::new(),
    );
    (app, format!("Bearer {}", token.expose()))
}

pub(crate) fn rig_full(
    limits: LiveLimits,
    shutdown: ShutdownSignal,
    delay: Duration,
    tokens: usize,
) -> Rig {
    rig_classified(limits, shutdown, delay, tokens, None)
}

pub(crate) fn rig_with(limits: LiveLimits) -> Rig {
    rig_full(limits, ShutdownSignal::never(), Duration::ZERO, 2)
}

/// A request from the loopback client.
pub(crate) fn request(method: Method, uri: &str, auth: Option<&str>) -> Request<Body> {
    request_from(method, uri, auth, LOCAL)
}

/// A request whose TCP peer, as the accept loop reports it, is `from`.
pub(crate) fn request_from(
    method: Method,
    uri: &str,
    auth: Option<&str>,
    from: &str,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    let mut req = b.body(Body::empty()).unwrap();
    let addr: SocketAddr = from.parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

impl Rig {
    pub(crate) async fn get(&self, uri: &str) -> Response<Body> {
        self.app
            .clone()
            .oneshot(request(Method::GET, uri, Some(&self.auth[0])))
            .await
            .unwrap()
    }

    /// A request of principal `who` from the TCP peer `from`, with no connection handle.
    pub(crate) async fn get_as(&self, who: usize, from: &str, uri: &str) -> Response<Body> {
        self.app
            .clone()
            .oneshot(request_from(Method::GET, uri, Some(&self.auth[who]), from))
            .await
            .unwrap()
    }

    /// A request of principal 0 from `from` (`None`: no peer address at all) with extra header
    /// lines, as raw bytes, and no connection handle.
    pub(crate) async fn get_raw(
        &self,
        uri: &str,
        from: Option<&str>,
        headers: &[(&str, &[u8])],
    ) -> Response<Body> {
        let mut b = Request::builder()
            .uri(uri)
            .header(header::AUTHORIZATION, &self.auth[0]);
        for (name, value) in headers {
            b = b.header(*name, *value);
        }
        let mut req = b.body(Body::empty()).unwrap();
        if let Some(from) = from {
            let addr: SocketAddr = from.parse().unwrap();
            req.extensions_mut().insert(ConnectInfo(addr));
        }
        self.app.clone().oneshot(req).await.unwrap()
    }

    /// A request on its own connection.
    pub(crate) async fn get_on_connection(&self, uri: &str) -> (Response<Body>, ConnectionEnd) {
        let (control, end) = connection_control(Duration::from_secs(120));
        (self.get_via(&control, 0, uri).await, end)
    }

    /// A request of principal `who` on the connection `control` belongs to.
    pub(crate) async fn get_via(
        &self,
        control: &ConnectionControl,
        who: usize,
        uri: &str,
    ) -> Response<Body> {
        let mut req = request(Method::GET, uri, Some(&self.auth[who]));
        req.extensions_mut().insert(control.clone());
        self.app.clone().oneshot(req).await.unwrap()
    }
}

pub(crate) async fn chunk(body: &mut Body) -> Option<Bytes> {
    body.frame().await.map(|f| f.unwrap().into_data().unwrap())
}

pub(crate) async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never: {what}");
}

/// Lets every ready task run (a bound on yields, not a clock).
pub(crate) async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

pub(crate) fn wlnd(code: u8) -> Bytes {
    Bytes::from(vec![0, 0, 0, 9, b'w', b'l', b'n', b'd', code])
}

/// The status of a second request of the same principal: `429` when a slot of a cap of one is
/// still held.
pub(crate) async fn second_status(rig: &Rig) -> axum::http::StatusCode {
    rig.get(LIVE).await.status()
}

pub(crate) fn one_per_principal() -> LiveLimits {
    limits(|l| {
        l.max_streams_per_principal = 1;
        l.remote_streams_per_principal = 1;
    })
}

/// Whether the connection was aborted, without letting time pass.
pub(crate) fn aborted_now(end: &mut ConnectionEnd) -> bool {
    let fut = end.aborted();
    let mut fut = std::pin::pin!(fut);
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    fut.as_mut().poll(&mut cx).is_ready()
}

/// Opens a stream on a connection and takes the init segment.
pub(crate) async fn opened(rig: &Rig) -> (Body, ConnectionEnd) {
    let (resp, end) = rig.get_on_connection(LIVE).await;
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    settle().await;
    (body, end)
}

/// The whole body of a refusal, as text.
pub(crate) async fn text(resp: Response<Body>) -> String {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}
