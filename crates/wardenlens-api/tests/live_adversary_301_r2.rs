//! Round-2 adversary tests for the live fMP4 pump (#301): the per-chunk write deadline, the final
//! `wlnd` wait and shutdown while a write is blocked. Paused clock, synthetic data only.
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

/// Whether the connection was aborted, without letting time pass.
fn aborted_now(end: &mut ConnectionEnd) -> bool {
    let fut = end.aborted();
    let mut fut = std::pin::pin!(fut);
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    fut.as_mut().poll(&mut cx).is_ready()
}

const WT: Duration = Duration::from_secs(5);

/// Opens a stream on a connection and takes the init segment.
async fn opened(rig: &Rig) -> (Body, ConnectionEnd) {
    let (resp, end) = rig.get_on_connection(LIVE).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    assert_eq!(chunk(&mut body).await.unwrap().as_ref(), INIT);
    settle().await;
    (body, end)
}

// ---- the per-chunk deadline --------------------------------------------------------------------

/// Fragment 1 is taken 1 ms before its deadline; fragment 2 arrives exactly at that (old)
/// deadline. Fragment 2 gets a full write timeout of its own: no cut at the old deadline, a cut
/// at its own.
#[tokio::test(start_paused = true)]
async fn a_chunk_queued_exactly_at_the_previous_deadline_gets_a_full_timeout() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    tokio::time::sleep(MS).await;
    rig.hub.fragment(0, 2);
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut at the previous chunk's deadline"
    );
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut before fragment 2's own deadline"
    );
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "fragment 2 untaken past its deadline"
    );
    until("cursor released", || rig.hub.open() == 0).await;
    drop((body, end));
}

/// A reader that takes every chunk 1 ms before its deadline while the camera floods is slow but
/// never stalled: it must get every fragment, in order, and never be cut.
#[tokio::test(start_paused = true)]
async fn a_reader_always_just_in_time_is_never_cut_and_misses_nothing() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (mut body, mut end) = opened(&rig).await;
    for seq in 1..=20 {
        rig.hub.fragment(0, seq);
    }
    settle().await;
    for seq in 1..=20 {
        tokio::time::sleep(WT.saturating_sub(MS)).await;
        settle().await;
        assert!(!aborted_now(&mut end), "cut before fragment {seq} was due");
        assert_eq!(chunk(&mut body).await.unwrap(), fragment(seq).bytes);
        settle().await;
    }
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(2));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
    until("released", || rig.hub.open() == 0).await;
}

/// Fragment 2 waits behind an untaken fragment 1; fragment 1 is taken at 4 s. Fragment 2 is then
/// queued at 4 s and must be cut at 9 s, neither at fragment 1's deadline (5 s) nor later.
#[tokio::test(start_paused = true)]
async fn a_chunk_that_waited_for_room_is_timed_from_when_it_was_queued() {
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    rig.hub.fragment(0, 2);
    settle().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(
        !aborted_now(&mut end),
        "cut before fragment 2's own deadline"
    );
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "fragment 2 was not cut at its deadline"
    );
    drop((body, end));
}

/// The deadline is cleared when the chunk was taken; a silent camera afterwards ends the stream at
/// the idle bound with `wlnd` 3, delivered to the reader, never by an abort.
#[tokio::test(start_paused = true)]
async fn a_silent_camera_after_a_taken_chunk_ends_at_the_idle_bound_with_wlnd() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    let got = tokio::time::timeout(Duration::from_secs(61), chunk(&mut body))
        .await
        .expect("no end at the idle bound");
    assert_eq!(got.unwrap(), wlnd(3));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end), "a reader that kept up was aborted");
    settle().await;
    assert_eq!(rig.hub.open(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The minimum write timeout (1 s) at its edges.
#[tokio::test(start_paused = true)]
async fn the_minimum_write_timeout_cuts_at_one_second_and_not_before() {
    let rig = rig_with(limits(|l| l.write_timeout_secs = 1));
    let (body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1).saturating_sub(MS)).await;
    settle().await;
    assert!(!aborted_now(&mut end));
    tokio::time::sleep(2 * MS).await;
    settle().await;
    assert!(aborted_now(&mut end));
    drop((body, end));
}

// ---- the final wlnd ----------------------------------------------------------------------------

/// The wlnd taken 1 ms before its deadline: a clean end, no abort, everything freed at once.
#[tokio::test(start_paused = true)]
async fn a_wlnd_taken_just_in_time_ends_cleanly_without_an_abort() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Restarted));
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(1));
    assert!(chunk(&mut body).await.is_none());
    settle().await;
    assert!(!aborted_now(&mut end));
    assert_eq!(rig.hub.open(), 0);
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The wlnd waited behind an untaken fragment taken at 4 s: the wlnd is queued at 4 s and the
/// reader that takes it at 8.999 s gets a clean end (its deadline is its own, not the fragment's).
#[tokio::test(start_paused = true)]
async fn a_wlnd_that_waited_for_room_has_its_own_deadline() {
    let rig = rig_with(one_per_principal());
    let (mut body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(chunk(&mut body).await.unwrap(), fragment(1).bytes);
    settle().await;
    tokio::time::sleep(WT.saturating_sub(MS)).await;
    settle().await;
    assert!(!aborted_now(&mut end), "cut before the wlnd's own deadline");
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(2));
    assert!(chunk(&mut body).await.is_none());
    assert!(!aborted_now(&mut end));
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
}

/// The peer goes away while the pump waits for it to take the final wlnd: the slot is free at once,
/// without waiting for the write timeout and without an abort.
#[tokio::test(start_paused = true)]
async fn a_peer_gone_during_the_final_wlnd_wait_frees_the_slot_at_once() {
    let rig = rig_with(one_per_principal());
    let (body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    drop(body);
    settle().await;
    let t = tokio::time::Instant::now();
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    assert_eq!(
        tokio::time::Instant::now(),
        t,
        "the slot waited on the clock"
    );
    assert!(!aborted_now(&mut end), "a peer that left was aborted");
}

// ---- shutdown while a write is blocked ---------------------------------------------------------

/// The stop fires while the pump is blocked sending fragment 2 behind an untaken fragment 1 and the
/// reader never reads again: the connection is still cut at fragment 1's deadline and the cursor
/// released; the slot comes back once the connection ends.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_blocked_write_to_a_stalled_reader_still_cuts_at_the_deadline() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.fragment(0, 1);
    rig.hub.fragment(0, 2);
    settle().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    trigger.fire();
    settle().await;
    tokio::time::sleep(Duration::from_secs(4) + MS).await;
    settle().await;
    assert!(
        aborted_now(&mut end),
        "a stalled reader outlived the deadline after a stop"
    );
    assert_eq!(rig.hub.open(), 0);
    drop(end);
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    drop(body);
}

/// The stop fires while fragment 2 waits behind fragment 1; the reader then resumes. It gets at
/// most what the pump had already committed (fragments 1 and 2), then wlnd 5, then nothing.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_blocked_write_then_a_resumed_reader_gets_wlnd_5() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (mut body, mut end) = opened(&rig).await;
    for seq in 1..=5 {
        rig.hub.fragment(0, seq);
    }
    settle().await;
    trigger.fire();
    settle().await;
    let mut got = Vec::new();
    loop {
        let c = chunk(&mut body).await.unwrap();
        if c == wlnd(5) {
            break;
        }
        got.push(c);
    }
    assert!(chunk(&mut body).await.is_none(), "bytes after wlnd");
    assert!(got.len() <= 2, "{} fragments after the stop", got.len());
    assert!(!aborted_now(&mut end));
    settle().await;
    assert_eq!(rig.hub.open(), 0);
}

/// A stop while the pump waits for the final wlnd to be taken by a stalled reader: still cut at
/// the wlnd's deadline, never held longer.
#[tokio::test(start_paused = true)]
async fn a_stop_during_the_final_wlnd_wait_is_still_bounded_by_the_write_timeout() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_full(one_per_principal(), signal, Duration::ZERO, 1);
    let (body, mut end) = opened(&rig).await;
    rig.hub.push(0, LiveItem::End(LiveEndReason::Lagged));
    settle().await;
    trigger.fire();
    tokio::time::sleep(WT + MS).await;
    settle().await;
    assert!(aborted_now(&mut end));
    drop(end);
    settle().await;
    assert_eq!(second_status(&rig).await, StatusCode::OK);
    drop(body);
}
