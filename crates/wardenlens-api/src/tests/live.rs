//! The live route over a fake hub (#301): the stream's shape, every query and refusal outcome,
//! the caps, the write, idle and stop ends and the release of the subscription and the slot.
//! Time is tokio's paused clock; waits are on conditions, never on real time.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::similar_names,
    clippy::trivially_copy_pass_by_ref,
    reason = "test fixtures over synthetic data; a panic is a failing test"
)]

use std::net::SocketAddr;
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt as _;
use tokio::sync::mpsc;
use tower::ServiceExt as _;
use wardenlens_core::camera::{Camera, CameraId, DisplayName, Host, ModelRef, RtspPath, StreamSet};
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveLimits, LiveLimitsInput,
    LiveSource, LiveSubscription, Mode, Stream,
};
use wardenlens_core::mp4box::{SliceSource, summarize};

use super::{FakeDirectory, FakeStatus, FakeStorage, FakeStore, body_string};
use crate::connection::{ConnectionEnd, connection_control};
use crate::token::Token;
use crate::{LIMITS, LiveSettings, ShutdownSignal, build, shutdown_channel, with_live};

// ---- a synthetic fMP4 -----------------------------------------------------------------------

fn mk_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len() + 8).unwrap();
    let mut v = size.to_be_bytes().to_vec();
    v.extend_from_slice(fourcc);
    v.extend_from_slice(payload);
    v
}

/// `ftyp` + `moov` with one video track at 90 kHz.
pub(super) fn init_segment() -> Vec<u8> {
    let mut mvhd = vec![0u8; 4];
    mvhd.extend_from_slice(&[0; 8]);
    mvhd.extend_from_slice(&90_000u32.to_be_bytes());
    mvhd.extend_from_slice(&[0xee; 4]);
    mvhd.extend_from_slice(&[0; 80]);
    let mut mdhd = vec![0u8; 4];
    mdhd.extend_from_slice(&[0; 8]);
    mdhd.extend_from_slice(&90_000u32.to_be_bytes());
    mdhd.extend_from_slice(&[0; 4]);
    let mut avc1 = vec![0u8; 78];
    avc1.extend_from_slice(&mk_box(b"avcC", &[1, 0x42, 0, 0x1e, 0xff, 0xe0, 0]));
    let mut stsd = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd.extend_from_slice(&mk_box(b"avc1", &avc1));
    let stbl = mk_box(b"stbl", &mk_box(b"stsd", &stsd));
    let mdia = mk_box(
        b"mdia",
        &[mk_box(b"mdhd", &mdhd), mk_box(b"minf", &stbl)].concat(),
    );
    let mut mehd = vec![1u8, 0, 0, 0];
    mehd.extend_from_slice(&[0xee; 8]);
    let moov = mk_box(
        b"moov",
        &[
            mk_box(b"mvhd", &mvhd),
            mk_box(b"trak", &mdia),
            mk_box(b"mvex", &mk_box(b"mehd", &mehd)),
        ]
        .concat(),
    );
    [mk_box(b"ftyp", b"isom\0\0\0\0isom"), moov].concat()
}

/// One live fragment of one sample: `moof` (`mfhd`, `traf`: `tfhd`, `tfdt` v1, `trun`) + `mdat`.
fn fragment_bytes(seq: u32, tfdt: u64, len: u32) -> Vec<u8> {
    let mut tfhd = 0x02_0000u32.to_be_bytes().to_vec();
    tfhd.extend_from_slice(&1u32.to_be_bytes());
    let mut tfdt_p = vec![1u8, 0, 0, 0];
    tfdt_p.extend_from_slice(&tfdt.to_be_bytes());
    let mut trun = 0x0000_0701u32.to_be_bytes().to_vec();
    trun.extend_from_slice(&1u32.to_be_bytes());
    trun.extend_from_slice(&0u32.to_be_bytes());
    trun.extend_from_slice(&3000u32.to_be_bytes());
    trun.extend_from_slice(&len.to_be_bytes());
    trun.extend_from_slice(&0x0200_0000u32.to_be_bytes());
    let mut mfhd = vec![0u8; 4];
    mfhd.extend_from_slice(&seq.to_be_bytes());
    let traf = [
        mk_box(b"tfhd", &tfhd),
        mk_box(b"tfdt", &tfdt_p),
        mk_box(b"trun", &trun),
    ]
    .concat();
    let mut moof = mk_box(
        b"moof",
        &[mk_box(b"mfhd", &mfhd), mk_box(b"traf", &traf)].concat(),
    );
    let offset = u32::try_from(moof.len() + 8).unwrap().to_be_bytes();
    // `trun` is the last box of the `moof`: its data offset sits 12 bytes after its header.
    let at = moof.len() - (8 + 4 + 4 + 4 + 12) + 8 + 8;
    moof[at..at + 4].copy_from_slice(&offset);
    [moof, mk_box(b"mdat", &vec![7u8; len as usize])].concat()
}

pub(super) fn live_fragment(seq: u32) -> LiveFragment {
    let tfdt = u64::from(seq) * 3000;
    LiveFragment::new(
        u64::from(seq),
        tfdt,
        3000,
        true,
        Bytes::from(fragment_bytes(seq, tfdt, 4)),
    )
}

// ---- the fake hub ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct FakeInner {
    pub(crate) error: Mutex<Option<LiveError>>,
    pub(crate) hang: AtomicBool,
    /// The `LiveInit.mime` of the next subscription; the default when `None`.
    pub(crate) mime: Mutex<Option<String>>,
    pub(crate) feeds: Mutex<Vec<mpsc::UnboundedSender<LiveItem>>>,
    /// Subscriptions alive now.
    pub(crate) open: AtomicUsize,
    pub(crate) calls: Mutex<Vec<(String, Stream, Mode)>>,
    /// How long a subscribe takes before it answers (#504: a stream that starts after `L`).
    pub(in crate::tests) delay: Mutex<Duration>,
}

#[derive(Clone, Default)]
pub(crate) struct Fake(pub(crate) Arc<FakeInner>);

impl Fake {
    pub(super) fn push(&self, n: usize, item: LiveItem) {
        let feeds = self.0.feeds.lock().unwrap();
        feeds[n].send(item).unwrap();
    }
    pub(super) fn fragment(&self, n: usize, seq: u32) {
        self.push(n, LiveItem::Fragment(live_fragment(seq)));
    }
    pub(super) fn open(&self) -> usize {
        self.0.open.load(Ordering::SeqCst)
    }
    pub(crate) fn calls(&self) -> Vec<(String, Stream, Mode)> {
        self.0.calls.lock().unwrap().clone()
    }
}

pub(crate) struct FakeSub {
    init: LiveInit,
    rx: mpsc::UnboundedReceiver<LiveItem>,
    fake: Arc<FakeInner>,
}

impl Drop for FakeSub {
    fn drop(&mut self) {
        self.fake.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl LiveSubscription for FakeSub {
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

impl LiveSource for Fake {
    type Subscription = FakeSub;

    async fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> Result<FakeSub, LiveError> {
        self.0
            .calls
            .lock()
            .unwrap()
            .push((camera.as_str().to_owned(), stream, mode));
        let delay = *self.0.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if self.0.hang.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if let Some(e) = *self.0.error.lock().unwrap() {
            return Err(e);
        }
        let (tx, rx) = mpsc::unbounded_channel();
        self.0.feeds.lock().unwrap().push(tx);
        self.0.open.fetch_add(1, Ordering::SeqCst);
        Ok(FakeSub {
            init: LiveInit::new(
                self.0
                    .mime
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "video/mp4; codecs=\"avc1.42001e\"".into()),
                Bytes::from(init_segment()),
                640,
                360,
            ),
            rx,
            fake: Arc::clone(&self.0),
        })
    }
}

// ---- the rig --------------------------------------------------------------------------------

pub(super) fn camera(id: &str, sub: Option<&str>) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(
            RtspPath::new("/main").unwrap(),
            sub.map(|s| RtspPath::new(s).unwrap()),
        ),
    )
}

pub(crate) fn limits(f: impl FnOnce(&mut LiveLimitsInput)) -> LiveLimits {
    let mut input = LiveLimitsInput::default();
    f(&mut input);
    LiveLimits::new(input).unwrap()
}

pub(super) struct Rig {
    pub(super) app: Router,
    /// Two principals.
    pub(super) auth: [String; 2],
    pub(super) fake: Fake,
    pub(super) settings: LiveSettings,
}

/// `cam-a` has a sub stream, `cam-b` has not.
pub(super) fn rig_with(limits: LiveLimits, shutdown: ShutdownSignal) -> Rig {
    let store = FakeStore::default();
    let tokens = [Token::generate().unwrap(), Token::generate().unwrap()];
    for t in &tokens {
        store.add(t, false);
    }
    rig_on(Arc::new(store), tokens, limits, shutdown)
}

/// The rig over a token store of the test's, whose tokens are `tokens`.
fn rig_on<S: wardenlens_core::token_store::TokenStore + Send + Sync + 'static>(
    store: Arc<S>,
    tokens: [Token; 2],
    limits: LiveLimits,
    shutdown: ShutdownSignal,
) -> Rig {
    let fake = Fake::default();
    let settings = LiveSettings::new(fake.clone(), limits, shutdown);
    let dir = FakeDirectory {
        cameras: vec![camera("cam-a", Some("/sub")), camera("cam-b", None)],
        ..FakeDirectory::default()
    };
    let app = build(
        store,
        dir,
        FakeStatus::default(),
        FakeStorage::default(),
        super::FakeLister::default(),
        wardenlens_core::storage::MemorySegmentFiles::new(),
        LIMITS,
    );
    Rig {
        app: with_live(app, settings.clone()),
        auth: tokens.map(|t| format!("Bearer {}", t.expose())),
        fake,
        settings,
    }
}

pub(super) fn rig() -> Rig {
    rig_with(
        LiveLimits::new(LiveLimitsInput::default()).unwrap(),
        ShutdownSignal::never(),
    )
}

/// The peer of a loopback client: class `Local`, as the accept loop's `ConnectInfo` says it.
fn peer(addr: &str) -> ConnectInfo<SocketAddr> {
    ConnectInfo(addr.parse().unwrap())
}

fn request(uri: &str, auth: Option<&str>) -> Request<Body> {
    request_from(uri, auth, "127.0.0.1:50000")
}

pub(super) fn request_from(uri: &str, auth: Option<&str>, from: &str) -> Request<Body> {
    let mut b = Request::builder().uri(uri);
    if let Some(a) = auth {
        b = b.header(header::AUTHORIZATION, a);
    }
    let mut req = b.body(Body::empty()).unwrap();
    req.extensions_mut().insert(peer(from));
    req
}

impl Rig {
    pub(super) async fn get(&self, uri: &str) -> Response<Body> {
        self.app
            .clone()
            .oneshot(request(uri, Some(&self.auth[0])))
            .await
            .unwrap()
    }

    /// `uri` as principal `who`, from a loopback peer.
    pub(super) async fn get_as(&self, who: usize, uri: &str) -> Response<Body> {
        self.app
            .clone()
            .oneshot(request(uri, Some(&self.auth[who])))
            .await
            .unwrap()
    }

    /// A stream request with the accept loop's connection handle attached.
    async fn get_on_connection(&self, uri: &str) -> (Response<Body>, ConnectionEnd) {
        let (control, end) = connection_control(Duration::from_secs(120));
        let mut req = request(uri, Some(&self.auth[0]));
        req.extensions_mut().insert(control);
        (self.app.clone().oneshot(req).await.unwrap(), end)
    }
}

pub(super) const LIVE: &str = "/api/v1/cameras/cam-a/live";

/// The next data chunk, `None` at the end of the body.
pub(super) async fn chunk(body: &mut Body) -> Option<Bytes> {
    body.frame().await.map(|f| f.unwrap().into_data().unwrap())
}

/// Yields until `cond` holds; fails after a bound of yields (a condition, not a clock).
pub(super) async fn until(what: &str, cond: impl Fn() -> bool) {
    for _ in 0..1000 {
        if cond() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never: {what}");
}

pub(super) fn wlnd(code: u8) -> Bytes {
    Bytes::from(vec![0, 0, 0, 9, b'w', b'l', b'n', b'd', code])
}

const MS: Duration = Duration::from_millis(1);

// ---- the stream -----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_body_is_the_init_segment_then_fragments_that_parse_then_wlnd() {
    let rig = rig();
    let resp = rig.get(&format!("{LIVE}?stream=main&mode=keyframes")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    assert_eq!(h[header::CONTENT_TYPE], "video/mp4; codecs=\"avc1.42001e\"");
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert_eq!(h["wardenlens-live-stream"], "main");
    assert_eq!(h["wardenlens-live-mode"], "keyframes");
    assert!(
        h.get(header::CONTENT_LENGTH).is_none(),
        "a stream has no length"
    );
    let mut body = resp.into_body();
    let init = chunk(&mut body).await.unwrap();
    assert_eq!(init.as_ref(), init_segment().as_slice());
    let mut all = init.to_vec();
    for seq in 1..=3u32 {
        rig.fake.fragment(0, seq);
        let c = chunk(&mut body).await.unwrap();
        assert_eq!(c, live_fragment(seq).bytes, "one fragment per body frame");
        all.extend_from_slice(&c);
    }
    // Init and fragments are a file `core::mp4box` accepts, with three samples.
    let summary = summarize(&mut SliceSource(&all)).unwrap();
    assert_eq!(summary.frame_count, 3);
    rig.fake.push(0, LiveItem::End(LiveEndReason::Restarted));
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(1));
    assert!(chunk(&mut body).await.is_none(), "a clean end after wlnd");
    until("slot released", || {
        rig.settings.open_streams() == 0 && rig.fake.open() == 0
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_subscription_is_dropped_at_the_first_end_before_the_client_reads() {
    let rig = rig();
    let resp = rig.get(LIVE).await;
    assert_eq!(rig.fake.open(), 1);
    // Nobody reads: the init chunk fills the one-slot channel, so the `wlnd` write is blocked.
    rig.fake.push(0, LiveItem::End(LiveEndReason::Lagged));
    until("subscription dropped at the end", || rig.fake.open() == 0).await;
    assert_eq!(
        rig.settings.open_streams(),
        1,
        "the slot lives until the write is done"
    );
    let mut body = resp.into_body();
    assert_eq!(
        chunk(&mut body).await.unwrap().as_ref(),
        init_segment().as_slice()
    );
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(2));
    assert!(chunk(&mut body).await.is_none());
    until("slot released", || rig.settings.open_streams() == 0).await;
}

#[tokio::test(start_paused = true)]
async fn a_client_that_goes_away_frees_the_subscription_and_the_slot() {
    let rig = rig();
    let resp = rig.get(LIVE).await;
    assert_eq!((rig.fake.open(), rig.settings.open_streams()), (1, 1));
    // Let the pump send the init segment and wait for the next fragment: the body is then dropped
    // while the pump is idle, so only the body's closing can wake it.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(rig.fake.open(), 1);
    drop(resp);
    until("released", || {
        rig.fake.open() == 0 && rig.settings.open_streams() == 0
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_service_stop_ends_the_stream_with_wlnd_5_and_releases() {
    let (trigger, signal) = shutdown_channel();
    let rig = rig_with(LiveLimits::new(LiveLimitsInput::default()).unwrap(), signal);
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    trigger.fire();
    assert_eq!(chunk(&mut body).await.unwrap(), wlnd(5));
    assert!(chunk(&mut body).await.is_none());
    until("released", || {
        rig.fake.open() == 0 && rig.settings.open_streams() == 0
    })
    .await;
}

// ---- the idle bound -------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn no_media_for_the_idle_bound_ends_source_lost_exactly_then() {
    let rig = rig();
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    let early =
        tokio::time::timeout(Duration::from_secs(60).saturating_sub(MS), chunk(&mut body)).await;
    assert!(early.is_err(), "ended before live.idle_media_secs");
    assert_eq!(rig.fake.open(), 1);
    assert_eq!(
        tokio::time::timeout(2 * MS, chunk(&mut body))
            .await
            .unwrap()
            .unwrap(),
        wlnd(3)
    );
    assert!(chunk(&mut body).await.is_none());
    until("released", || {
        rig.fake.open() == 0 && rig.settings.open_streams() == 0
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_idle_bound_follows_the_configured_value() {
    let rig = rig_with(limits(|l| l.idle_media_secs = 20), ShutdownSignal::never());
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    let early =
        tokio::time::timeout(Duration::from_secs(20).saturating_sub(MS), chunk(&mut body)).await;
    assert!(early.is_err());
    assert_eq!(
        tokio::time::timeout(2 * MS, chunk(&mut body))
            .await
            .unwrap()
            .unwrap(),
        wlnd(3)
    );
}

// ---- the write timeout ----------------------------------------------------------------------

/// A stream whose client reads nothing: the init chunk fills the one-slot channel and the next
/// fragment's write is stuck from time zero.
async fn stalled(rig: &Rig, uri: &str) -> (Response<Body>, Option<ConnectionEnd>) {
    let out = if uri.is_empty() {
        (rig.get(LIVE).await, None)
    } else {
        let (resp, end) = rig.get_on_connection(uri).await;
        (resp, Some(end))
    };
    rig.fake.fragment(0, 1);
    out
}

#[tokio::test(start_paused = true)]
async fn a_stalled_client_is_dropped_at_the_write_timeout_and_the_subscription_released() {
    let rig = rig();
    let (resp, _) = stalled(&rig, "").await;
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
    assert_eq!(
        (rig.fake.open(), rig.settings.open_streams()),
        (1, 1),
        "cut early"
    );
    tokio::time::sleep(2 * MS).await;
    until("released after the write timeout", || {
        rig.fake.open() == 0 && rig.settings.open_streams() == 0
    })
    .await;
    // What the client had been given is still there, then the body ends without `wlnd`.
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    assert!(chunk(&mut body).await.is_none());
}

#[tokio::test(start_paused = true)]
async fn the_write_timeout_follows_the_configured_value() {
    let rig = rig_with(
        limits(|l| l.write_timeout_secs = 1),
        ShutdownSignal::never(),
    );
    let (_resp, _) = stalled(&rig, "").await;
    tokio::time::sleep(Duration::from_secs(1).saturating_sub(MS)).await;
    assert_eq!(rig.fake.open(), 1);
    tokio::time::sleep(2 * MS).await;
    until("released", || rig.fake.open() == 0).await;
}

#[tokio::test(start_paused = true)]
async fn a_client_that_keeps_reading_is_never_cut() {
    let rig = rig();
    let resp = rig.get(LIVE).await;
    let mut body = resp.into_body();
    for seq in 1..=4u32 {
        // Each wait is just under the write timeout, and the total is far over it.
        tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
        rig.fake.fragment(0, seq);
        assert!(chunk(&mut body).await.is_some(), "cut at fragment {seq}");
    }
    assert_eq!(rig.fake.open(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stalled_write_aborts_the_connection_and_the_slot_waits_for_its_end() {
    let rig = rig();
    let (resp, mut end) = {
        let (r, e) = stalled(&rig, LIVE).await;
        (r, e.unwrap())
    };
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
    let none = tokio::time::timeout(Duration::ZERO, end.aborted()).await;
    assert!(none.is_err(), "aborted before the write timeout");
    tokio::time::sleep(2 * MS).await;
    tokio::time::timeout(MS, end.aborted())
        .await
        .expect("no abort at the write timeout");
    // The connection is not gone yet: the slot is kept, the hub cursor is not (R9 keeps only the cap).
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        (rig.fake.open(), rig.settings.open_streams()),
        (0, 1),
        "the cursor is held, or the slot released before the end"
    );
    drop(end);
    until("released once the connection ended", || {
        rig.fake.open() == 0 && rig.settings.open_streams() == 0
    })
    .await;
    drop(resp);
}

#[tokio::test(start_paused = true)]
async fn an_accept_loop_that_never_reports_the_end_cannot_hold_the_slot_for_ever() {
    let rig = rig();
    let (_resp, end) = stalled(&rig, LIVE).await;
    let _end = end.unwrap();
    tokio::time::sleep(Duration::from_secs(5 + 5).saturating_sub(MS)).await;
    assert_eq!(rig.settings.open_streams(), 1);
    tokio::time::sleep(2 * MS).await;
    until("released after the grace", || {
        rig.fake.open() == 0 && rig.settings.open_streams() == 0
    })
    .await;
}

// ---- query, camera and stream -----------------------------------------------------------------

/// `(uri, status, the subscribe call a success makes)`.
type Case = (String, u16, Option<(&'static str, Stream, Mode)>);

#[tokio::test(start_paused = true)]
async fn every_query_and_camera_outcome() {
    use Mode::{All, Keyframes};
    use Stream::{Main, Sub};
    let long = format!("{LIVE}?stream={}", "m".repeat(260));
    let table: Vec<Case> = vec![
        (LIVE.into(), 200, Some(("cam-a", Sub, All))),
        (
            "/api/v1/cameras/cam-b/live".into(),
            200,
            Some(("cam-b", Main, All)),
        ),
        (
            format!("{LIVE}?stream=main"),
            200,
            Some(("cam-a", Main, All)),
        ),
        (format!("{LIVE}?stream=sub"), 200, Some(("cam-a", Sub, All))),
        (
            format!("{LIVE}?mode=keyframes"),
            200,
            Some(("cam-a", Sub, Keyframes)),
        ),
        (
            format!("{LIVE}?mode=keyframes&stream=main"),
            200,
            Some(("cam-a", Main, Keyframes)),
        ),
        (
            "/api/v1/cameras/cam-b/live?stream=main".into(),
            200,
            Some(("cam-b", Main, All)),
        ),
        ("/api/v1/cameras/cam-b/live?stream=sub".into(), 404, None),
        ("/api/v1/cameras/nope/live".into(), 404, None),
        ("/api/v1/cameras/nope/live?stream=sub".into(), 404, None),
        ("/api/v1/cameras/Not_A_Slug/live".into(), 400, None),
        (format!("{LIVE}?stream="), 400, None),
        (format!("{LIVE}?stream=Sub"), 400, None),
        (format!("{LIVE}?stream=%73ub"), 400, None),
        (format!("{LIVE}?stream=hd"), 400, None),
        (format!("{LIVE}?mode="), 400, None),
        (format!("{LIVE}?mode=KEYFRAMES"), 400, None),
        (format!("{LIVE}?mode=none"), 400, None),
        (format!("{LIVE}?stream"), 400, None),
        (format!("{LIVE}?stream=main&"), 400, None),
        (format!("{LIVE}?camera=cam-a"), 400, None),
        (format!("{LIVE}?token=x"), 400, None),
        (format!("{LIVE}?stream=main&stream=main"), 400, None),
        (format!("{LIVE}?mode=all&mode=all"), 400, None),
        (long, 400, None),
    ];
    for (uri, status, call) in table {
        let rig = rig();
        let resp = rig.get(&uri).await;
        assert_eq!(resp.status().as_u16(), status, "{uri}");
        let want: Vec<_> = call
            .into_iter()
            .map(|(c, s, m)| (c.to_owned(), s, m))
            .collect();
        assert_eq!(rig.fake.calls(), want, "{uri}");
        if status == 200 {
            assert_eq!(rig.settings.open_streams(), 1, "{uri}");
        } else {
            assert_eq!(
                rig.settings.open_streams(),
                0,
                "a refusal held a slot: {uri}"
            );
            let body = body_string(resp).await;
            assert!(body.starts_with("{\"error\":"), "{uri}: {body}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn the_served_stream_is_named_in_the_headers_whatever_the_default() {
    let rig = rig();
    for (uri, stream, mode) in [
        (LIVE, "sub", "all"),
        ("/api/v1/cameras/cam-b/live", "main", "all"),
        (
            "/api/v1/cameras/cam-a/live?stream=main&mode=keyframes",
            "main",
            "keyframes",
        ),
    ] {
        let resp = rig.get(uri).await;
        assert_eq!(resp.headers()["wardenlens-live-stream"], stream, "{uri}");
        assert_eq!(resp.headers()["wardenlens-live-mode"], mode, "{uri}");
    }
}

#[tokio::test(start_paused = true)]
async fn every_subscribe_failure_has_its_own_answer() {
    let table: [(LiveError, u16, &str, bool); 6] = [
        (LiveError::NoSuchCamera, 404, "not_found", false),
        (LiveError::NoSuchStream, 404, "not_found", false),
        (LiveError::CodecUnsupported, 422, "codec_unsupported", false),
        (
            LiveError::BFramesUnsupported,
            422,
            "b_frames_unsupported",
            false,
        ),
        (LiveError::SourceUnavailable, 503, "unavailable", true),
        (LiveError::ShuttingDown, 503, "unavailable", true),
    ];
    for (error, status, code, retry) in table {
        let rig = rig();
        *rig.fake.0.error.lock().unwrap() = Some(error);
        let resp = rig.get(LIVE).await;
        assert_eq!(resp.status().as_u16(), status, "{error}");
        assert_eq!(
            resp.headers().contains_key(header::RETRY_AFTER),
            retry,
            "{error}"
        );
        if retry {
            assert_eq!(resp.headers()[header::RETRY_AFTER], "5", "{error}");
        }
        assert_eq!(
            body_string(resp).await,
            format!("{{\"error\":\"{code}\"}}"),
            "{error}"
        );
        assert_eq!(rig.settings.open_streams(), 0, "{error}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_source_with_no_media_is_503_after_sub_start_secs_exactly() {
    let rig = rig();
    rig.fake.0.hang.store(true, Ordering::SeqCst);
    let (app, auth) = (rig.app.clone(), rig.auth[0].clone());
    let call = tokio::spawn(async move { app.oneshot(request(LIVE, Some(&auth))).await.unwrap() });
    tokio::time::sleep(Duration::from_secs(8).saturating_sub(MS)).await;
    assert!(!call.is_finished(), "answered before live.sub_start_secs");
    assert_eq!(rig.settings.open_streams(), 1, "the wait holds the slot");
    tokio::time::sleep(2 * MS).await;
    let resp = call.await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
    assert_eq!(rig.settings.open_streams(), 0);
}

// ---- caps -----------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_per_principal_cap_is_429_then_the_global_cap_503_and_a_refusal_holds_nothing() {
    let rig = rig_with(
        limits(|l| {
            l.max_streams = 3;
            l.max_streams_per_principal = 2;
            l.remote_streams = 2;
            l.remote_streams_per_principal = 1;
        }),
        ShutdownSignal::never(),
    );
    let get = |who: usize| {
        let app = rig.app.clone();
        let auth = rig.auth[who].clone();
        async move { app.oneshot(request(LIVE, Some(&auth))).await.unwrap() }
    };
    let a1 = get(0).await;
    let a2 = get(0).await;
    assert_eq!((a1.status(), a2.status()), (StatusCode::OK, StatusCode::OK));
    let over = get(0).await;
    assert_eq!(over.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(over.headers()[header::RETRY_AFTER], "5");
    assert_eq!(rig.settings.open_streams(), 2);
    // Another principal still has room, up to the global cap.
    let b1 = get(1).await;
    assert_eq!(b1.status(), StatusCode::OK);
    let full = get(1).await;
    assert_eq!(full.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(full.headers()[header::RETRY_AFTER], "5");
    // The first principal is at its own cap before the global one is looked at.
    assert_eq!(get(0).await.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(rig.settings.open_streams(), 3);
    assert_eq!(rig.fake.open(), 3, "a refusal subscribed");
    // A closed stream gives its slot back to both caps.
    drop(a1);
    until("slot back", || rig.settings.open_streams() == 2).await;
    assert_eq!(get(0).await.status(), StatusCode::OK);
    drop((a2, b1));
}

// ---- access ---------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_viewer_may_watch_and_nobody_else_may() {
    let rig = rig();
    // The fake store's tokens are viewers.
    assert_eq!(rig.get(LIVE).await.status(), StatusCode::OK);
    let none = rig.app.clone().oneshot(request(LIVE, None)).await.unwrap();
    assert_eq!(none.status(), StatusCode::UNAUTHORIZED);
    let bad = rig
        .app
        .clone()
        .oneshot(request(LIVE, Some("Bearer garbage")))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        rig.fake.calls().len(),
        1,
        "an unauthenticated request subscribed"
    );
}

#[tokio::test(start_paused = true)]
async fn head_and_other_methods_are_405_and_take_nothing() {
    let rig = rig();
    for method in [Method::HEAD, Method::POST, Method::PUT, Method::DELETE] {
        let mut req = request(LIVE, Some(&rig.auth[0]));
        *req.method_mut() = method.clone();
        let resp = rig.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{method}");
        if method == Method::HEAD {
            assert_eq!(resp.headers()[header::ALLOW], "GET");
        }
    }
    assert_eq!(rig.fake.calls().len(), 0);
    assert_eq!(rig.settings.open_streams(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_router_without_live_settings_refuses_with_503() {
    let store = FakeStore::default();
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let dir = FakeDirectory {
        cameras: vec![camera("cam-a", None)],
        ..FakeDirectory::default()
    };
    let app = build(
        Arc::new(store),
        dir,
        FakeStatus::default(),
        FakeStorage::default(),
        super::FakeLister::default(),
        wardenlens_core::storage::MemorySegmentFiles::new(),
        LIMITS,
    );
    let auth = format!("Bearer {}", token.expose());
    let resp = app.oneshot(request(LIVE, Some(&auth))).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[test]
fn the_live_row_is_a_viewer_media_get_whose_head_is_refused() {
    use crate::access::{Access, Csrf, Head, ROUTES};
    let row = ROUTES
        .iter()
        .find(|r| r.path == "/api/v1/cameras/{id}/live")
        .unwrap();
    assert_eq!(row.method, Method::GET);
    assert_eq!(
        (row.access, row.csrf, row.head),
        (Access::Viewer, Csrf::Always, Head::Reject)
    );
    assert!(row.touches);
}

#[tokio::test(start_paused = true)]
async fn an_unsendable_content_type_is_500_and_holds_nothing() {
    let rig = rig();
    *rig.fake.0.mime.lock().unwrap() = Some("video/mp4;\ncodecs=x".into());
    let resp = rig.get(LIVE).await;
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    until("subscription dropped", || rig.fake.open() == 0).await;
    assert_eq!(rig.settings.open_streams(), 0);
}

/// The write timeout is measured on the chunk the peer has not taken, not on the camera: with the
/// camera silent the abort still comes at the timeout (and not before), and the hub cursor is
/// released then while the slot waits for the connection's end.
#[tokio::test(start_paused = true)]
async fn an_untaken_chunk_is_cut_at_the_write_timeout_while_the_camera_is_silent() {
    let rig = rig();
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    // One fragment queued and never taken; the camera says nothing more.
    rig.fake.fragment(0, 1);
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
    assert!(
        tokio::time::timeout(Duration::ZERO, end.aborted())
            .await
            .is_err(),
        "cut early"
    );
    tokio::time::sleep(2 * MS).await;
    tokio::time::timeout(MS, end.aborted())
        .await
        .expect("not cut at the write timeout");
    until("cursor released", || rig.fake.open() == 0).await;
    assert_eq!(
        rig.settings.open_streams(),
        1,
        "the slot waits for the connection end"
    );
    drop(end);
    until("slot released", || rig.settings.open_streams() == 0).await;
    drop(body);
}

/// A chunk the peer takes in time clears the deadline: a silent camera afterwards never aborts
/// before the idle bound.
#[tokio::test(start_paused = true)]
async fn a_taken_chunk_with_a_silent_camera_is_never_cut() {
    let rig = rig();
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    rig.fake.fragment(0, 1);
    assert!(chunk(&mut body).await.is_some());
    let cut = tokio::time::timeout(Duration::from_secs(30), end.aborted()).await;
    assert!(cut.is_err(), "a taken chunk was cut");
    assert_eq!(rig.fake.open(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_final_chunk_the_peer_does_not_take_is_cut_at_the_write_timeout() {
    let rig = rig();
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    rig.fake.push(0, LiveItem::End(LiveEndReason::Lagged));
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
    assert!(
        tokio::time::timeout(Duration::ZERO, end.aborted())
            .await
            .is_err()
    );
    tokio::time::sleep(2 * MS).await;
    tokio::time::timeout(MS, end.aborted())
        .await
        .expect("not cut");
    drop((resp, end));
}

#[tokio::test(start_paused = true)]
async fn the_subscribe_wait_is_clamped_below_the_request_timeout() {
    let rig = rig_with(limits(|l| l.sub_start_secs = 30), ShutdownSignal::never());
    rig.fake.0.hang.store(true, Ordering::SeqCst);
    let (app, auth) = (rig.app.clone(), rig.auth[0].clone());
    let call = tokio::spawn(async move { app.oneshot(request(LIVE, Some(&auth))).await.unwrap() });
    tokio::time::sleep(Duration::from_secs(25).saturating_sub(MS)).await;
    assert!(!call.is_finished());
    tokio::time::sleep(2 * MS).await;
    let resp = call.await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[header::RETRY_AFTER], "5");
}

/// Only the `wlnd` is untaken (the init segment was read): the end is a chunk like the others, so
/// the peer that does not take it is cut at the write timeout too.
#[tokio::test(start_paused = true)]
async fn an_untaken_wlnd_alone_is_cut_at_the_write_timeout() {
    let rig = rig();
    let (resp, mut end) = rig.get_on_connection(LIVE).await;
    let mut body = resp.into_body();
    assert!(chunk(&mut body).await.is_some());
    rig.fake.push(0, LiveItem::End(LiveEndReason::Lagged));
    tokio::time::sleep(Duration::from_secs(5).saturating_sub(MS)).await;
    assert!(
        tokio::time::timeout(Duration::ZERO, end.aborted())
            .await
            .is_err()
    );
    tokio::time::sleep(2 * MS).await;
    tokio::time::timeout(MS, end.aborted())
        .await
        .expect("an untaken wlnd was not cut");
    drop(body);
}

pub(in crate::tests) mod revalidation;
