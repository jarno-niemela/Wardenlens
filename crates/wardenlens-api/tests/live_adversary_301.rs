//! Adversary tests for the live fMP4 route (#301, ADR 0008 sections 4 and 7) over the public API
//! only: `router` + `with_live`, driven with `oneshot` on tokio's paused clock. Synthetic data only.
//! Slots are observed through the caps (a leaked slot turns the next request into `429`), the hub
//! subscriptions through the fake's own count.
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code"
)]
mod common;

use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt as _;
use tokio::sync::mpsc;
use tower::ServiceExt as _;
use wardenlens_api::token::Token;
use wardenlens_api::{
    ConnectionEnd, LiveSettings, ShutdownSignal, connection_control, shutdown_channel, with_live,
};
use wardenlens_core::camera::{
    Camera, CameraDirectory, CameraId, CameraStatus, DirectoryError, DisplayName, Host, LinkStatus,
    ModelRef, RtspPath, StreamSet,
};
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveLimits, LiveLimitsInput,
    LiveSource, LiveSubscription, Mode, Stream,
};
use wardenlens_core::storage::{
    MemorySegmentFiles, StorageSnapshot, StorageStatus, StorageStatusError,
};
use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
use wardenlens_core::user::Role;

const LIVE: &str = "/api/v1/cameras/cam-a/live";
const MS: Duration = Duration::from_millis(1);
const INIT: &[u8] = b"\0\0\0\x10ftypisom\0\0\0\0";

// ---- fake ports -----------------------------------------------------------------------------

#[derive(Default)]
struct Tokens(Mutex<HashMap<String, TokenRecord>>);

impl TokenStore for Tokens {
    fn find(
        &self,
        id: &TokenId,
    ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
        let out = self.0.lock().unwrap().get(id.as_str()).cloned();
        std::future::ready(Ok(out))
    }
}

fn camera(id: &str, sub: bool) -> Camera {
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
struct Dir {
    delay: Duration,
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

struct NoStatus;

impl CameraStatus for NoStatus {
    fn status(&self, _id: &CameraId) -> impl Future<Output = Option<LinkStatus>> + Send {
        std::future::ready(None)
    }
}

struct NoStorage;

impl StorageStatus for NoStorage {
    fn snapshot(&self) -> impl Future<Output = Result<StorageSnapshot, StorageStatusError>> + Send {
        std::future::ready(Ok(StorageSnapshot::initial()))
    }
}

// ---- the fake hub ---------------------------------------------------------------------------

#[derive(Default)]
struct HubInner {
    hang: AtomicBool,
    feeds: Mutex<Vec<mpsc::UnboundedSender<LiveItem>>>,
    open: AtomicUsize,
    calls: AtomicUsize,
}

#[derive(Clone, Default)]
struct Hub(Arc<HubInner>);

impl Hub {
    fn push(&self, n: usize, item: LiveItem) {
        self.0.feeds.lock().unwrap()[n].send(item).unwrap();
    }
    fn fragment(&self, n: usize, seq: u64) {
        self.push(n, LiveItem::Fragment(fragment(seq)));
    }
    fn open(&self) -> usize {
        self.0.open.load(Ordering::SeqCst)
    }
    fn calls(&self) -> usize {
        self.0.calls.load(Ordering::SeqCst)
    }
}

fn fragment(seq: u64) -> LiveFragment {
    let mut bytes = vec![0, 0, 0, 12, b'm', b'o', b'o', b'f'];
    bytes.extend_from_slice(&u32::try_from(seq).unwrap().to_be_bytes());
    LiveFragment::new(seq, seq * 3000, 3000, true, Bytes::from(bytes))
}

struct HubSub {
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

struct Rig {
    app: Router,
    auth: Vec<String>,
    hub: Hub,
}

fn limits(f: impl FnOnce(&mut LiveLimitsInput)) -> LiveLimits {
    let mut input = LiveLimitsInput::default();
    f(&mut input);
    LiveLimits::new(input).unwrap()
}

fn rig_full(limits: LiveLimits, shutdown: ShutdownSignal, delay: Duration, tokens: usize) -> Rig {
    let registry = Tokens::default();
    let mut auth = Vec::new();
    for _ in 0..tokens {
        let token = Token::generate().unwrap();
        registry.0.lock().unwrap().insert(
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
    let app = with_live(app, LiveSettings::new(hub.clone(), limits, shutdown));
    Rig { app, auth, hub }
}

fn rig_with(limits: LiveLimits) -> Rig {
    rig_full(limits, ShutdownSignal::never(), Duration::ZERO, 2)
}

fn request(method: Method, uri: &str, auth: Option<&str>) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    b.body(Body::empty()).unwrap()
}

impl Rig {
    async fn get(&self, uri: &str) -> Response<Body> {
        self.app
            .clone()
            .oneshot(request(Method::GET, uri, Some(&self.auth[0])))
            .await
            .unwrap()
    }

    async fn get_on_connection(&self, uri: &str) -> (Response<Body>, ConnectionEnd) {
        let (control, end) = connection_control(Duration::from_secs(120));
        let mut req = request(Method::GET, uri, Some(&self.auth[0]));
        req.extensions_mut().insert(control);
        (self.app.clone().oneshot(req).await.unwrap(), end)
    }
}

async fn chunk(body: &mut Body) -> Option<Bytes> {
    body.frame().await.map(|f| f.unwrap().into_data().unwrap())
}

async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never: {what}");
}

/// Lets every ready task run (a bound on yields, not a clock).
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

fn wlnd(code: u8) -> Bytes {
    Bytes::from(vec![0, 0, 0, 9, b'w', b'l', b'n', b'd', code])
}

/// A second request of the same principal: `429` when a slot of a cap of one is still held.
async fn second_status(rig: &Rig) -> StatusCode {
    let resp = rig.get(LIVE).await;
    resp.status()
}

fn one_per_principal() -> LiveLimits {
    limits(|l| {
        l.max_streams_per_principal = 1;
        l.remote_streams_per_principal = 1;
    })
}

// ---- write timeout with a silent camera (ADR 0008 section 4 R9, ticket criterion 3) ----------

/// The peer took the init segment, then stopped reading: fragment 1 sits in the pump's one-slot
/// channel, untaken. The camera then sends nothing more (a stalled camera, e.g. a flaky one).
/// ADR 0008 section 4 R9: "the permit and the pinned memory are freed within `write_timeout + 1 s`
/// even while the camera is stalled"; section 7: "a fragment the peer does not accept in that
/// time ends the connection". The connection must be aborted at the write timeout.
#[tokio::test(start_paused = true)]
async fn a_reader_that_stops_while_the_camera_is_silent_is_aborted_at_the_write_timeout() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    // The fragment goes into the channel; the peer never takes it. The camera then falls silent.
    rig.hub.fragment(0, 1);
    settle().await;
    // Advance in 1 s steps until the abort (bounded at 400 s), to report when it really comes.
    let mut secs = 0u32;
    while secs < 400 {
        if tokio::time::timeout(Duration::ZERO, end.aborted())
            .await
            .is_ok()
        {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        settle().await;
        secs += 1;
    }
    assert!(
        secs <= 6,
        "a fragment untaken by the peer with the camera silent aborted the connection only after \
         {secs} s (write_timeout 5 s, idle_media 60 s), hub subscriptions open: {}",
        rig.hub.open()
    );
    drop(body);
}

// ---- the request timeout and the subscribe wait ------------------------------------------------

/// `live.sub_start_secs` may be 30 (its documented maximum), which equals the API's 30 s request
/// timeout. Any time spent before the subscribe (here a 1 ms directory lookup) makes the outer
/// timeout fire first, so the client gets `408` without `Retry-After` instead of the documented
/// `503` with `Retry-After: 5`.
#[tokio::test(start_paused = true)]
async fn sub_start_at_its_maximum_answers_503_retry_after_not_408() {
    let rig = rig_full(
        limits(|l| l.sub_start_secs = 30),
        ShutdownSignal::never(),
        MS,
        1,
    );
    rig.hub.0.hang.store(true, Ordering::SeqCst);
    let resp = rig.get(LIVE).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
}

// ---- End while a write is blocked ---------------------------------------------------------------

/// The hub ends the cursor (`lagged`) while the pump is blocked writing to a stalled peer. After
/// the write timeout the pump has given up on the peer; the hub cursor it never read the end of is
/// then still held through the connection grace (the ticket: "an ended cursor keeps its
/// `max_subscribers` slot until it is dropped").
#[tokio::test(start_paused = true)]
async fn an_end_queued_behind_a_stalled_write_releases_the_cursor_at_the_write_timeout() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    rig.hub.fragment(0, 1);
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    tokio::time::sleep(Duration::from_secs(5) + MS).await;
    tokio::time::timeout(MS, end.aborted())
        .await
        .expect("aborted at the write timeout");
    settle().await;
    assert_eq!(
        rig.hub.open(),
        0,
        "an ended hub cursor is held while the pump waits for the connection to end"
    );
    drop((resp, end));
}

// ---- slot and subscription leaks ---------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_client_gone_during_the_subscribe_wait_frees_its_slot() {
    let rig = rig_with(one_per_principal());
    rig.hub.0.hang.store(true, Ordering::SeqCst);
    let app = rig.app.clone();
    let auth = rig.auth[0].clone();
    let call = tokio::spawn(async move {
        app.oneshot(request(Method::GET, LIVE, Some(&auth)))
            .await
            .unwrap()
    });
    until("subscribe called", || rig.hub.calls() == 1).await;
    call.abort();
    let _ = call.await;
    rig.hub.0.hang.store(false, Ordering::SeqCst);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_response_dropped_before_its_body_is_polled_frees_everything() {
    let rig = rig_with(one_per_principal());
    for _ in 0..5 {
        let resp = rig.get(LIVE).await;
        assert_eq!(resp.status(), StatusCode::OK);
        drop(resp);
        until("released", || rig.hub.open() == 0).await;
        settle().await;
    }
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn an_end_before_any_fragment_gives_init_then_wlnd_and_frees_the_slot() {
    let rig = rig_with(one_per_principal());
    let resp = rig.get(LIVE).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(1));
    assert!(chunk(&mut body).await.is_none());
    until("released", || rig.hub.open() == 0).await;
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

#[tokio::test(start_paused = true)]
async fn a_hub_that_goes_away_mid_stream_ends_source_lost_and_frees_the_slot() {
    let rig = rig_with(one_per_principal());
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    rig.hub.fragment(0, 1);
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    // The hub drops the sender: the fake's cursor ends `source_lost`.
    rig.hub.0.feeds.lock().unwrap().clear();
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(3));
    assert!(chunk(&mut body).await.is_none());
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The stop fires while media is queued for a reader that keeps reading: the next thing the
/// reader gets must be `wlnd` 5, not more fragments. The pump's `select!` is unbiased, so each
/// round picks the stop or the next fragment at random; 32 rounds make a lost race all but certain
/// to show (a pass by luck has probability below 2^-32 per round when the race is lost half the
/// time). Counted over the rounds, not timed.
#[tokio::test(start_paused = true)]
async fn a_fired_stop_is_the_next_thing_a_reader_gets_even_with_media_queued() {
    let mut late = Vec::new();
    for round in 0..32u32 {
        let (trigger, signal) = shutdown_channel();
        let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
        let resp = rig.get(LIVE).await;
        let mut body = resp.into_body();
        assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
        settle().await;
        // No await between these: the pump sees the media and the stop at the same time.
        for seq in 1..=8 {
            rig.hub.fragment(0, seq);
        }
        trigger.fire();
        let mut extra = 0usize;
        loop {
            let c = chunk(&mut body).await.unwrap();
            if c == wlnd(5) {
                break;
            }
            extra += 1;
        }
        assert!(chunk(&mut body).await.is_none(), "bytes after wlnd");
        if extra > 0 {
            late.push((round, extra));
        }
        until("released", || rig.hub.open() == 0).await;
        settle().await;
        assert_eq!(second_status(&rig).await, StatusCode::OK);
    }
    assert!(
        late.is_empty(),
        "fragments were streamed after the stop fired, (round, fragments): {late:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_during_the_subscribe_wait_holds_no_slot_afterwards() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    rig.hub.0.hang.store(true, Ordering::SeqCst);
    let app = rig.app.clone();
    let auth = rig.auth[0].clone();
    let call = tokio::spawn(async move {
        app.oneshot(request(Method::GET, LIVE, Some(&auth)))
            .await
            .unwrap()
    });
    until("subscribe called", || rig.hub.calls() == 1).await;
    trigger.fire();
    let resp = call.await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    rig.hub.0.hang.store(false, Ordering::SeqCst);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

// ---- framing over many fragments ----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_long_stream_is_init_then_every_fragment_in_order_then_one_wlnd() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let resp = rig.get(LIVE).await;
    let mut want = INIT.to_vec();
    for seq in 1..=500u64 {
        rig.hub.fragment(0, seq);
        want.extend_from_slice(&fragment(seq).bytes);
    }
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    // Items after the end must never reach the client.
    rig.hub.fragment(0, 501);
    want.extend_from_slice(&wlnd(2));
    let mut body = resp.into_body();
    let mut got = Vec::new();
    let mut frames = 0usize;
    while let Some(c) = chunk(&mut body).await {
        got.extend_from_slice(&c);
        frames += 1;
    }
    assert_eq!(got, want);
    assert_eq!(frames, 1 + 500 + 1, "one fragment per body frame");
    until("released", || rig.hub.open() == 0).await;
}

// ---- caps under concurrency ----------------------------------------------------------------------

/// Sixteen requests from two principals, each on its own OS thread and runtime, released together
/// by a barrier: the caps (5 global, 3 per principal) admit exactly 5, never more.
#[test]
fn concurrent_requests_at_the_cap_never_overshoot() {
    for _round in 0..50 {
        let rig = {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            let _g = rt.enter();
            rig_full(
                limits(|l| {
                    l.max_streams = 5;
                    l.max_streams_per_principal = 3;
                    l.remote_streams = 2;
                    l.remote_streams_per_principal = 1;
                }),
                ShutdownSignal::never(),
                Duration::ZERO,
                2,
            )
        };
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let (tx, rx) = std::sync::mpsc::channel();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let stop_rx = Arc::new(Mutex::new(stop_rx));
        let mut threads = Vec::new();
        for i in 0..16usize {
            let app = rig.app.clone();
            let auth = rig.auth[i % 2].clone();
            let barrier = Arc::clone(&barrier);
            let tx = tx.clone();
            let stop_rx = Arc::clone(&stop_rx);
            threads.push(std::thread::spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                rt.block_on(async move {
                    let req = request(Method::GET, LIVE, Some(&auth));
                    barrier.wait();
                    let resp = app.oneshot(req).await.unwrap();
                    let status = resp.status();
                    tx.send((i % 2, status)).unwrap();
                    // Keep an admitted stream (and its pump on this runtime) open until told.
                    let _ = stop_rx.lock().unwrap().recv();
                    drop(resp);
                });
            }));
        }
        drop(tx);
        let mut per = [0usize; 2];
        for _ in 0..16 {
            let (who, status) = rx
                .recv_timeout(Duration::from_secs(60))
                .expect("hang guard");
            match status {
                StatusCode::OK => per[who] += 1,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {}
                other => panic!("unexpected {other}"),
            }
        }
        for _ in 0..16 {
            let _ = stop_tx.send(());
        }
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(per[0] + per[1], 5, "global cap of 5: {per:?}");
        assert!(per.iter().all(|&n| n <= 3), "per-principal cap 3: {per:?}");
    }
}

// ---- methods and HEAD ------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn every_method_but_get_is_405_or_401_and_subscribes_nothing() {
    let rig = rig_with(one_per_principal());
    let methods = [
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
        Method::from_bytes(b"PROPFIND").unwrap(),
    ];
    for m in methods {
        let with = rig
            .app
            .clone()
            .oneshot(request(m.clone(), LIVE, Some(&rig.auth[0])))
            .await
            .unwrap();
        assert_eq!(with.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
        assert_eq!(with.headers()[header::ALLOW], "GET", "{m}");
        let without = rig
            .app
            .clone()
            .oneshot(request(m.clone(), LIVE, None))
            .await
            .unwrap();
        assert_eq!(without.status(), StatusCode::UNAUTHORIZED, "{m}");
        let cam_b = rig
            .app
            .clone()
            .oneshot(request(
                m.clone(),
                "/api/v1/cameras/cam-a/live?stream=main",
                Some(&rig.auth[0]),
            ))
            .await
            .unwrap();
        assert_eq!(cam_b.status(), StatusCode::METHOD_NOT_ALLOWED, "{m}");
    }
    assert_eq!(rig.hub.calls(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

// ---- query edge cases -----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn query_edge_cases_are_400_and_take_no_slot() {
    let long_ok_len = format!("{LIVE}?x={}", "y".repeat(254));
    let cases = [
        "?stream=main;mode=all",
        "?stream=main%26mode=all",
        "?stream=main&&mode=all",
        "?&stream=main",
        "?=main",
        "?stream==main",
        "?stream=main=",
        "?stream=+main",
        "?stream=main+",
        "?stream=%20main",
        "?mode=%00",
        "?stream=main&mode=all&stream=sub",
        "?stream=sub&STREAM=sub",
        "?stream%3Dmain",
        "?mode=keyframes&mode=keyframes",
        "?stream=m%61in",
        "?access_token=abc",
    ];
    let rig = rig_with(one_per_principal());
    for q in cases {
        let resp = rig.get(&format!("{LIVE}{q}")).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{q}");
    }
    let resp = rig.get(&long_ok_len).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(rig.hub.calls(), 0);
    // The bare `?` is the defaults.
    let resp = rig.get(&format!("{LIVE}?")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers()["wardenlens-live-stream"], "sub");
}
