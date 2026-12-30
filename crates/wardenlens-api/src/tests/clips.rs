//! Clip and recap route tests (#308, ADR 0008 section 10): fake lister, fake events, in-memory
//! segment files. Synthetic fMP4 built by hand; every expected number is worked out in a comment.
//! No real clock and no sleeps: the wall clock is an atomic, timeouts run on paused tokio time.

#![expect(
    clippy::arithmetic_side_effects,
    clippy::similar_names,
    clippy::trivially_copy_pass_by_ref,
    clippy::as_conversions,
    reason = "test code over synthetic data; a panic is a failing test"
)]

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::num::NonZeroU16;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, Response, StatusCode, header};
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;
use wardenlens_core::camera::{Camera, CameraId, DisplayName, Host, ModelRef, RtspPath, StreamSet};
use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventEnd, EventFilter, EventId, EventKind, EventLimit,
    EventListError, EventLister, EventPage, EventParts, EventSource, EventSources, FilterReason,
    Verdict,
};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{SliceSource, fragment_table, init_fields};
use wardenlens_core::recording::SegmentRecord;
use wardenlens_core::storage::{
    IndexedSegment, OpenedSegment, SegmentCursor, SegmentFiles, SegmentId, SegmentListError,
    SegmentLister, SegmentOpenError, SegmentPage, Tier,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};

use super::{FakeDirectory, FakeStatus, FakeStorage, FakeStore, body_string};
use crate::token::Token;
use crate::{ClipSettings, LIMITS, Limits, build, with_clips};

// ---- synthetic fMP4 --------------------------------------------------------------------------

const AVCC_A: &[u8] = &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0xaa];
const AVCC_B: &[u8] = &[1, 0x42, 0, 0x0a, 0xff, 0xe1, 0xbb];
/// One second at 90 kHz.
const S: u64 = 90_000;
/// The first segment's start, a whole second.
const T0: i64 = 1_700_000_000_000;
/// The wall clock of the tests: five minutes after `T0`. The window of a recap (600 s) then reaches
/// back before `T0`, and the open-segment bound (240 s) starts at `T0 + 60 s`.
const NOW: i64 = T0 + 300_000;
const IDLE: Duration = Duration::from_secs(5);

/// `(duration ticks, sample bytes, is sync)`.
type Sample = (u32, u32, bool);

fn mk_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = u32::try_from(payload.len() + 8).unwrap();
    let mut v = size.to_be_bytes().to_vec();
    v.extend_from_slice(fourcc);
    v.extend_from_slice(payload);
    v
}

fn init(avcc: &[u8]) -> Vec<u8> {
    let mut mvhd = vec![0u8; 4];
    mvhd.extend_from_slice(&[0; 8]);
    mvhd.extend_from_slice(&90_000u32.to_be_bytes());
    mvhd.extend_from_slice(&[0xee; 4]); // duration, patched by the route
    mvhd.extend_from_slice(&[0; 80]);
    let mut mdhd = vec![0u8; 4];
    mdhd.extend_from_slice(&[0; 8]);
    mdhd.extend_from_slice(&90_000u32.to_be_bytes());
    mdhd.extend_from_slice(&[0; 4]);
    let mut avc1 = vec![0u8; 78];
    avc1.extend_from_slice(&mk_box(b"avcC", avcc));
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

fn trun(samples: &[Sample]) -> Vec<u8> {
    let mut p = 0x0000_0701u32.to_be_bytes().to_vec();
    p.extend_from_slice(&u32::try_from(samples.len()).unwrap().to_be_bytes());
    p.extend_from_slice(&0u32.to_be_bytes());
    for (d, n, sync) in samples {
        p.extend_from_slice(&d.to_be_bytes());
        p.extend_from_slice(&n.to_be_bytes());
        let flags: u32 = if *sync { 0x0200_0000 } else { 0x0101_0000 };
        p.extend_from_slice(&flags.to_be_bytes());
    }
    mk_box(b"trun", &p)
}

fn fragment(seq: u32, base: u64, samples: &[Sample], tag: u8) -> Vec<u8> {
    let total: u32 = samples.iter().map(|s| s.1).sum();
    let mut tfhd = 0x02_0000u32.to_be_bytes().to_vec();
    tfhd.extend_from_slice(&1u32.to_be_bytes());
    let mut tfdt = vec![1u8, 0, 0, 0];
    tfdt.extend_from_slice(&base.to_be_bytes());
    let mut mfhd = vec![0u8; 4];
    mfhd.extend_from_slice(&seq.to_be_bytes());
    let traf = [
        mk_box(b"tfhd", &tfhd),
        mk_box(b"tfdt", &tfdt),
        trun(samples),
    ]
    .concat();
    let mut m = mk_box(
        b"moof",
        &[mk_box(b"mfhd", &mfhd), mk_box(b"traf", &traf)].concat(),
    );
    let data_offset = u32::try_from(m.len() + 8).unwrap().to_be_bytes();
    let at = (0..m.len() - 16)
        .find(|p| &m[*p..*p + 4] == b"trun")
        .unwrap();
    m[at + 12..at + 16].copy_from_slice(&data_offset);
    [m, mk_box(b"mdat", &vec![tag; total as usize])].concat()
}

/// A one-second fragment: a keyframe sample then a delta sample of `body` bytes in total.
fn second(body: u32) -> Vec<Sample> {
    vec![(45_000, body / 2, true), (45_000, body - body / 2, false)]
}

/// A segment of `n` one-second fragments, each filled with its 1-based number as the tag.
fn seg(avcc: &[u8], n: u64) -> Vec<u8> {
    let mut out = init(avcc);
    for i in 0..n {
        let tag = u8::try_from((i + 1) % 251).unwrap();
        out.extend_from_slice(&fragment(
            u32::try_from(i + 1).unwrap(),
            i * S,
            &second(100),
            tag,
        ));
    }
    out
}

/// A segment from explicit `(tfdt, samples)` fragments.
fn seg_of(avcc: &[u8], frags: &[(u64, Vec<Sample>)]) -> Vec<u8> {
    let mut out = init(avcc);
    for (i, (base, samples)) in frags.iter().enumerate() {
        out.extend_from_slice(&fragment(
            u32::try_from(i + 1).unwrap(),
            *base,
            samples,
            u8::try_from((i + 1) % 251).unwrap(),
        ));
    }
    out
}

fn rfc(ms: i64) -> String {
    let text = UnixMs::new(ms).unwrap().to_utc_text();
    format!("{}.{:03}Z", text.trim_end_matches('Z'), ms.rem_euclid(1000))
}

// ---- fakes -----------------------------------------------------------------------------------

/// A handle that counts itself as open until dropped and can serve altered bytes.
struct MemFile {
    cur: Cursor<Arc<[u8]>>,
    open: Arc<AtomicUsize>,
    /// Reads at or after this offset come back with byte 4 of the read flipped (a file that
    /// changed under the plan).
    sabotage_from: Arc<AtomicU64>,
}

impl Drop for MemFile {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Read for MemFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let at = self.cur.position();
        let n = self.cur.read(buf)?;
        if at >= self.sabotage_from.load(Ordering::SeqCst) && n > 4 {
            buf[4] ^= 1;
        }
        Ok(n)
    }
}

impl Seek for MemFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.cur.seek(pos)
    }
}

/// A file of the fake: its tier and bytes.
type FileRow = (Tier, Arc<[u8]>);

struct Files {
    rows: Mutex<HashMap<u64, FileRow>>,
    /// An error to return for an id instead of the file.
    fail: Mutex<HashMap<u64, SegmentOpenError>>,
    archive_up: std::sync::atomic::AtomicBool,
    open: Arc<AtomicUsize>,
    opened_total: AtomicUsize,
    /// The most handles open at once.
    peak_open: AtomicUsize,
    sabotage_from: Arc<AtomicU64>,
}

impl Files {
    fn new() -> Self {
        Self {
            rows: Mutex::default(),
            fail: Mutex::default(),
            archive_up: std::sync::atomic::AtomicBool::new(true),
            open: Arc::default(),
            opened_total: AtomicUsize::new(0),
            peak_open: AtomicUsize::new(0),
            sabotage_from: Arc::new(AtomicU64::new(u64::MAX)),
        }
    }

    fn open_handles(&self) -> usize {
        self.open.load(Ordering::SeqCst)
    }
}

struct SharedFiles(Arc<Files>);

impl SegmentFiles for SharedFiles {
    type Handle = MemFile;

    fn open_segment(&self, id: SegmentId) -> Result<OpenedSegment<MemFile>, SegmentOpenError> {
        let f = &self.0;
        if let Some(e) = f.fail.lock().unwrap().get(&id.as_u64()) {
            return Err(*e);
        }
        let Some((tier, bytes)) = f.rows.lock().unwrap().get(&id.as_u64()).cloned() else {
            return Err(SegmentOpenError::NotFound);
        };
        if tier == Tier::Archive && !f.archive_up.load(Ordering::SeqCst) {
            return Err(SegmentOpenError::ArchiveUnavailable);
        }
        let now_open = f.open.fetch_add(1, Ordering::SeqCst) + 1;
        f.peak_open.fetch_max(now_open, Ordering::SeqCst);
        f.opened_total.fetch_add(1, Ordering::SeqCst);
        OpenedSegment::from_handle(
            MemFile {
                cur: Cursor::new(bytes),
                open: Arc::clone(&f.open),
                sabotage_from: Arc::clone(&f.sabotage_from),
            },
            tier,
        )
    }
}

/// A listing with the index's overlap rule (`started < to`, `ended > from`), `(started, id)` order
/// and a numeric cursor.
#[derive(Default)]
struct ClipLister {
    segs: Mutex<Vec<IndexedSegment>>,
    calls: Mutex<Vec<(i64, i64, usize)>>,
    fail: Mutex<Option<SegmentListError>>,
    /// The most rows a page holds, whatever the limit asked (0: no cap).
    page_cap: AtomicUsize,
    /// Answer every row of the camera whatever the range (an index that lists segments the
    /// planner then skips).
    unfiltered: std::sync::atomic::AtomicBool,
}

struct SharedLister(Arc<ClipLister>);

impl SegmentLister for SharedLister {
    fn list(
        &self,
        camera: &CameraId,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
        cursor: Option<&SegmentCursor>,
    ) -> impl Future<Output = Result<SegmentPage, SegmentListError>> + Send {
        let l = &self.0;
        l.calls
            .lock()
            .unwrap()
            .push((from.as_unix_millis(), to.as_unix_millis(), limit));
        let out = if let Some(e) = *l.fail.lock().unwrap() {
            Err(e)
        } else {
            let (f, t) = (from.as_unix_millis(), to.as_unix_millis());
            let mut rows: Vec<IndexedSegment> = l
                .segs
                .lock()
                .unwrap()
                .iter()
                .filter(|s| {
                    l.unfiltered.load(Ordering::SeqCst) && s.record.camera == *camera
                        || s.record.camera == *camera
                            && s.record.started_at_ms.as_i64() < t
                            && Timestamp::from(s.record.started_at_ms).as_unix_millis()
                                + i64::try_from(s.record.duration_ms).unwrap()
                                > f
                })
                .cloned()
                .collect();
            rows.sort_by_key(|s| (s.record.started_at_ms.as_i64(), s.id.as_u64()));
            let skip = cursor.map_or(0, |c| c.as_token().parse::<usize>().unwrap());
            let cap = match l.page_cap.load(Ordering::SeqCst) {
                0 => limit,
                c => c.min(limit),
            };
            let page: Vec<_> = rows.iter().skip(skip).take(cap).cloned().collect();
            let next = (skip + page.len() < rows.len())
                .then(|| SegmentCursor::from_token((skip + page.len()).to_string()));
            Ok(SegmentPage::new(page, next))
        };
        std::future::ready(out)
    }
}

/// `(camera, kinds, from)` of a listing.
type EventCall = (Option<String>, Vec<EventKind>, Option<i64>);

#[derive(Default)]
struct ClipEvents {
    events: Mutex<Vec<Event>>,
    /// `(camera, kinds, from)` of every listing.
    calls: Mutex<Vec<EventCall>>,
    /// The most events a page holds (0: no cap).
    page_cap: AtomicUsize,
    fail: std::sync::atomic::AtomicBool,
}

struct SharedEvents(Arc<ClipEvents>);

impl EventLister for SharedEvents {
    fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> impl Future<Output = Result<EventPage, EventListError>> + Send {
        let e = &self.0;
        e.calls.lock().unwrap().push((
            filter.camera().map(|c| c.as_str().to_owned()),
            filter.kinds().to_vec(),
            filter.from().map(UnixMs::as_i64),
        ));
        let mut rows: Vec<Event> = e
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|ev| filter.camera().is_none_or(|c| c == ev.camera()))
            .filter(|ev| filter.kinds().is_empty() || filter.kinds().contains(&ev.kind()))
            .filter(|ev| match (filter.from(), ev.ended_at()) {
                (Some(f), Some(end)) => end >= f,
                _ => true,
            })
            .cloned()
            .collect();
        rows.sort_by_key(|ev| std::cmp::Reverse((ev.started_at(), ev.id().get())));
        let skip = cursor.map_or(0, |c| c.as_token().parse::<usize>().unwrap());
        let cap = match e.page_cap.load(Ordering::SeqCst) {
            0 => limit.get(),
            c => c.min(limit.get()),
        };
        if e.fail.load(Ordering::SeqCst) {
            return std::future::ready(Err(EventListError::Failed));
        }
        let page: Vec<_> = rows.iter().skip(skip).take(cap).cloned().collect();
        let next = (skip + page.len() < rows.len())
            .then(|| EventCursor::from_token((skip + page.len()).to_string()).unwrap());
        std::future::ready(Ok(EventPage::new(page, next)))
    }

    fn get(
        &self,
        _id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send {
        std::future::ready(Ok(None))
    }
}

struct TestClock(Arc<AtomicI64>);

impl Clock for TestClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_unix_millis(self.0.load(Ordering::SeqCst))
    }
}

fn camera(id: &str) -> Camera {
    Camera::new(
        CameraId::new(id).unwrap(),
        DisplayName::new("Synthetic Cam").unwrap(),
        ModelRef::new("acme", "model-1").unwrap(),
        Host::new("192.0.2.10").unwrap(),
        NonZeroU16::new(554).unwrap(),
        StreamSet::new(RtspPath::new("/main").unwrap(), None),
    )
}

struct Env {
    app: Router,
    auth: String,
    files: Arc<Files>,
    lister: Arc<ClipLister>,
    events: Arc<ClipEvents>,
    now: Arc<AtomicI64>,
    store: Arc<FakeStore>,
}

fn env_with(limits: Limits, clip: ClipLimits, with_events: bool) -> Env {
    let store = Arc::new(FakeStore::default());
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let files = Arc::new(Files::new());
    let lister = Arc::new(ClipLister::default());
    let events = Arc::new(ClipEvents::default());
    let now = Arc::new(AtomicI64::new(NOW));
    let directory = FakeDirectory {
        cameras: vec![camera("cam-1")],
        ..FakeDirectory::default()
    };
    let app = build(
        Arc::clone(&store),
        directory,
        FakeStatus::default(),
        FakeStorage::default(),
        SharedLister(Arc::clone(&lister)),
        SharedFiles(Arc::clone(&files)),
        limits,
    );
    let mut settings = ClipSettings::new(clip, Arc::new(TestClock(Arc::clone(&now))));
    if with_events {
        settings = settings.with_events(SharedEvents(Arc::clone(&events)));
    }
    Env {
        app: with_clips(app, settings),
        auth: format!("Bearer {}", token.expose()),
        files,
        lister,
        events,
        now,
        store,
    }
}

fn env() -> Env {
    env_with(
        Limits {
            download_idle: IDLE,
            ..LIMITS
        },
        ClipLimits::default(),
        true,
    )
}

impl Env {
    /// Registers a segment of camera `cam-1`: row and file.
    fn put(&self, id: u64, tier: Tier, start: i64, bytes: Vec<u8>, duration_ms: u64) {
        let rec = SegmentRecord::new(
            CameraId::new("cam-1").unwrap(),
            UnixMs::new(start).unwrap(),
            duration_ms,
            u64::try_from(bytes.len()).unwrap(),
            30,
        );
        self.lister
            .segs
            .lock()
            .unwrap()
            .push(IndexedSegment::new(SegmentId::new(id), tier, rec));
        self.files
            .rows
            .lock()
            .unwrap()
            .insert(id, (tier, Arc::from(bytes)));
    }

    fn put_event(&self, id: u64, kind: EventKind, start: i64, end: EventEnd) {
        self.put_judged(id, kind, start, end, Verdict::None);
    }

    fn put_judged(&self, id: u64, kind: EventKind, start: i64, end: EventEnd, verdict: Verdict) {
        let ev = Event::new(EventParts {
            id: EventId::new(id).unwrap(),
            camera: CameraId::new("cam-1").unwrap(),
            kind,
            sources: EventSources::of(EventSource::Onvif),
            started_at: UnixMs::new(start).unwrap(),
            end,
            updated_at: UnixMs::new(start).unwrap(),
            verdict,
        })
        .unwrap();
        self.events.events.lock().unwrap().push(ev);
    }

    fn closed(&self, id: u64, kind: EventKind, start: i64, end: i64, why: EndReason) {
        self.put_event(
            id,
            kind,
            start,
            EventEnd::Closed {
                at: UnixMs::new(end).unwrap(),
                reason: why,
            },
        );
    }

    async fn send(&self, method: Method, uri: &str, auth: bool) -> Response<Body> {
        let mut b = Request::builder().method(method).uri(uri);
        if auth {
            b = b.header(header::AUTHORIZATION, &self.auth);
        }
        self.app
            .clone()
            .oneshot(b.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    async fn get(&self, uri: &str) -> Response<Body> {
        self.send(Method::GET, uri, true).await
    }

    async fn clip(&self, from: i64, to: i64) -> Response<Body> {
        self.get(&format!(
            "/api/v1/cameras/cam-1/clip?from={}&to={}",
            rfc(from),
            rfc(to)
        ))
        .await
    }

    async fn recap(&self) -> Response<Body> {
        self.get("/api/v1/cameras/cam-1/recap").await
    }

    fn lister_calls(&self) -> usize {
        self.lister.calls.lock().unwrap().len()
    }
}

async fn bytes_of(resp: Response<Body>) -> Vec<u8> {
    resp.into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec()
}

fn hdr<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// What a clip body holds: the walked table plus each fragment's `mfhd` number and `mdat` tag.
struct Parsed {
    /// `(tfdt, first sample sync, mfhd seq, mdat tag)` per fragment.
    frags: Vec<(u64, bool, u32, u8)>,
    /// The `mvhd` duration the init carries.
    mvhd_ticks: u32,
    init_len: usize,
}

fn parse(body: &[u8]) -> Parsed {
    let t = fragment_table(&mut SliceSource(body), None).unwrap();
    let init_len = usize::try_from(t.init_len).unwrap();
    let f = init_fields(&body[..init_len]).unwrap();
    let at = f.mvhd_duration_offset;
    let mvhd_ticks = u32::from_be_bytes(body[at..at + 4].try_into().unwrap());
    let frags = t
        .fragments
        .iter()
        .map(|e| {
            let o = usize::try_from(e.offset).unwrap();
            let seq_at = o + usize::try_from(e.seq_offset).unwrap();
            let seq = u32::from_be_bytes(body[seq_at..seq_at + 4].try_into().unwrap());
            let tag = body[o + usize::try_from(e.moof_len).unwrap() + 8];
            (e.tfdt, e.first_sample_sync, seq, tag)
        })
        .collect();
    Parsed {
        frags,
        mvhd_ticks,
        init_len,
    }
}

async fn error_code(resp: Response<Body>) -> (StatusCode, String) {
    let status = resp.status();
    let doc: serde_json::Value = serde_json::from_str(&body_string(resp).await).unwrap();
    (status, doc["error"].as_str().unwrap().to_owned())
}

// ---- the clip route --------------------------------------------------------------------------

#[tokio::test]
async fn a_range_over_two_segments_is_one_fmp4_starting_at_a_keyframe() {
    let e = env();
    // A: 4 fragments [T0, T0+4 s), B: 3 fragments [T0+4 s, T0+7 s).
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    e.put(2, Tier::Hot, T0 + 4_000, seg(AVCC_A, 3), 3_000);
    // 3.5 s .. 5.5 s: the fragment containing 3.5 s is A's fourth [3 s, 4 s), then B's first two
    // [4, 5) and [5, 6).
    let resp = e.clip(T0 + 3_500, T0 + 5_500).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    assert_eq!(hdr(&h, "content-type"), Some("video/mp4"));
    assert_eq!(
        hdr(&h, "wardenlens-clip-start-ms"),
        Some(&*(T0 + 3_000).to_string())
    );
    assert_eq!(
        hdr(&h, "wardenlens-clip-end-ms"),
        Some(&*(T0 + 6_000).to_string())
    );
    // Segment map: A's first included fragment is at clip time 0 (wall T0+3 s), B's at 1000 ms.
    assert_eq!(
        hdr(&h, "wardenlens-clip-segment-map"),
        Some(&*format!("0@{},1000@{}", T0 + 3_000, T0 + 4_000))
    );
    assert!(h.get("wardenlens-clip-truncated").is_none());
    assert!(h.get("content-disposition").is_none());
    assert_eq!(hdr(&h, "x-content-type-options"), Some("nosniff"));
    let body = bytes_of(resp).await;
    assert_eq!(hdr(&h, "content-length"), Some(&*body.len().to_string()));
    let p = parse(&body);
    // Contiguous re-based tfdt from 0, mfhd 1, 2, 3, mdat tags of A's 4th and B's 1st, 2nd.
    assert_eq!(
        p.frags,
        vec![(0, true, 1, 4), (S, true, 2, 1), (2 * S, true, 3, 2)]
    );
    assert_eq!(u64::from(p.mvhd_ticks), 3 * S);
    assert!(p.init_len > 0);
}

#[tokio::test]
async fn a_range_with_no_recording_is_404() {
    let e = env();
    // Nothing indexed at all.
    assert_eq!(e.clip(T0, T0 + 5_000).await.status(), StatusCode::NOT_FOUND);
    // Two segments with a gap; both ends inside the gap: nothing to cut.
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    e.put(2, Tier::Hot, T0 + 10_000, seg(AVCC_A, 2), 2_000);
    let resp = e.clip(T0 + 4_000, T0 + 8_000).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(body_string(resp).await, r#"{"error":"not_found"}"#);
    // An earlier range with a recording is served (the fixture works).
    assert_eq!(e.clip(T0, T0 + 2_000).await.status(), StatusCode::OK);
}

/// Every bad query, with its status and code; none of them reaches the index or opens a file.
#[tokio::test]
async fn bad_queries_are_400_before_any_io() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    let (f, t) = (rfc(T0), rfc(T0 + 2_000));
    let long = "a".repeat(300);
    let table: Vec<(String, &str)> = vec![
        // Missing or malformed times.
        (format!("to={t}"), "invalid_time"),
        (format!("from={f}"), "invalid_time"),
        (String::new(), "invalid_time"),
        (format!("from=yesterday&to={t}"), "invalid_time"),
        (format!("from={f}&to=2023-13-01T00:00:00Z"), "invalid_time"),
        (format!("from=&to={t}"), "invalid_time"),
        // `+` is a space in a query: an unencoded offset is malformed.
        (
            "from=2023-11-14T22:13:20+01:00&to=2023-11-14T22:13:22Z".to_owned(),
            "invalid_time",
        ),
        // Range order: equal, reversed.
        (format!("from={f}&to={f}"), "empty_range"),
        (format!("from={t}&to={f}"), "empty_range"),
        // A `from` at or after now (`to` is clamped to now first).
        (
            format!("from={}&to={}", rfc(NOW + 1_000), rfc(NOW + 9_000)),
            "empty_range",
        ),
        (
            format!("from={}&to={}", rfc(NOW), rfc(NOW + 9_000)),
            "empty_range",
        ),
        // 301 s: one second over the 300 s cap (never truncated).
        (
            format!("from={}&to={}", rfc(T0 - 1_000), rfc(T0 + 300_000)),
            "span_too_long",
        ),
        (
            format!("from={}&to={}", rfc(T0 - 600_000), rfc(T0)),
            "span_too_long",
        ),
        // Unknown and duplicate keys, a bad `download`.
        (format!("from={f}&to={t}&max_ms=5"), "unknown_param"),
        (format!("from={f}&from={f}&to={t}"), "duplicate_param"),
        (format!("from={f}&to={t}&to={t}"), "duplicate_param"),
        (format!("from={f}&to={t}&download=2"), "invalid_download"),
        (format!("from={f}&to={t}&download="), "invalid_download"),
        (
            format!("from={f}&to={t}&download=1&download=1"),
            "duplicate_param",
        ),
        // A query over 256 bytes.
        (format!("from={f}&to={t}&x={long}"), "query_too_long"),
    ];
    for (query, code) in table {
        let resp = e.get(&format!("/api/v1/cameras/cam-1/clip?{query}")).await;
        let (status, got) = error_code(resp).await;
        assert_eq!(
            (status, got.as_str()),
            (StatusCode::BAD_REQUEST, code),
            "{query}"
        );
    }
    assert_eq!(e.lister_calls(), 0, "no listing for a refused query");
    assert_eq!(e.files.opened_total.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_span_cap_is_inclusive_and_to_is_clamped_to_now() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    // Exactly 300 s is allowed.
    assert_eq!(e.clip(T0, T0 + 300_000).await.status(), StatusCode::OK);
    // `to` in the future is clamped to now (T0 + 300 s) before the span check: the span is then
    // 300 s, not 3600 s, so it is accepted, and the index sees the clamped `to`.
    let resp = e.clip(T0, NOW + 3_600_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let calls = e.lister.calls.lock().unwrap().clone();
    assert_eq!(calls.last().map(|c| (c.0, c.1)), Some((T0, NOW)));
}

#[tokio::test]
async fn the_download_flag_adds_an_attachment_disposition() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    let q = format!("from={}&to={}", rfc(T0), rfc(T0 + 2_000));
    for (extra, attachment) in [("", false), ("&download=0", false), ("&download=1", true)] {
        let resp = e
            .get(&format!("/api/v1/cameras/cam-1/clip?{q}{extra}"))
            .await;
        assert_eq!(resp.status(), StatusCode::OK, "{extra}");
        let want = attachment.then_some(r#"attachment; filename="clip.mp4""#);
        assert_eq!(hdr(resp.headers(), "content-disposition"), want, "{extra}");
        let _ = bytes_of(resp).await;
    }
}

#[tokio::test]
async fn auth_method_camera_and_head_rules() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    let q = format!("from={}&to={}", rfc(T0), rfc(T0 + 2_000));
    for route in ["clip", "recap"] {
        let uri = format!("/api/v1/cameras/cam-1/{route}?{q}");
        let resp = e.send(Method::GET, &uri, false).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{route}");
        assert_eq!(body_string(resp).await, super::UNAUTHORIZED_BODY);
        // HEAD is 405 for a caller with a token, and never opens a stream.
        let resp = e.send(Method::HEAD, &uri, true).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{route}");
        let allow = hdr(resp.headers(), "allow").map(str::to_owned);
        assert_eq!(allow.as_deref(), Some("GET"), "{route}");
        // POST is 405 too.
        let resp = e.send(Method::POST, &uri, true).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{route}");
        // A malformed camera id is 400, an unknown one 404.
        let resp = e.get(&format!("/api/v1/cameras/BAD/{route}?{q}")).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{route}");
        let resp = e.get(&format!("/api/v1/cameras/nosuch/{route}?{q}")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{route}");
    }
    assert_eq!(e.lister_calls(), 0);
    assert_eq!(e.files.opened_total.load(Ordering::SeqCst), 0);
    assert!(e.events.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_route_table_has_a_viewer_media_row_for_each_route() {
    use crate::access::{Access, Csrf, Head, ROUTES, Resolved, resolve};
    for path in ["/api/v1/cameras/{id}/clip", "/api/v1/cameras/{id}/recap"] {
        let Resolved::Row(r) = resolve(ROUTES, &Method::GET, path) else {
            panic!("{path} has no GET row");
        };
        assert_eq!(
            (r.access, r.csrf, r.head),
            (Access::Viewer, Csrf::Always, Head::Reject),
            "{path}"
        );
    }
}

// ---- storage ports ---------------------------------------------------------------------------

#[tokio::test]
async fn archive_tier_segments_are_served_and_an_unavailable_archive_is_503() {
    let e = env();
    e.put(1, Tier::Archive, T0, seg(AVCC_A, 3), 3_000);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let p = parse(&bytes_of(resp).await);
    assert_eq!(p.frags.len(), 3);
    // The archive goes away: 503 as `/recordings/{id}/file` answers, with no `Retry-After`.
    e.files.archive_up.store(false, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(resp.headers().get(header::RETRY_AFTER).is_none());
    assert_eq!(body_string(resp).await, r#"{"error":"unavailable"}"#);
    assert_eq!(e.files.open_handles(), 0);
}

/// Every way the port can fail to open a segment, and the index to list: the status the route
/// gives (the same mapping as the recordings download), and nothing left open.
#[tokio::test]
async fn port_failures_map_like_the_recordings_download() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    let open_errors = [
        (SegmentOpenError::NotFound, StatusCode::NOT_FOUND, None),
        (
            SegmentOpenError::ArchiveUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            None,
        ),
        (
            SegmentOpenError::IndexUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("5"),
        ),
        (
            SegmentOpenError::Io {
                kind: io::ErrorKind::PermissionDenied,
            },
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
    ];
    for (err, status, retry) in open_errors {
        e.files.fail.lock().unwrap().insert(1, err);
        let resp = e.clip(T0, T0 + 3_000).await;
        assert_eq!(resp.status(), status, "{err:?}");
        assert_eq!(hdr(resp.headers(), "retry-after"), retry, "{err:?}");
    }
    e.files.fail.lock().unwrap().clear();
    let list_errors = [
        (
            SegmentListError::Unavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            Some("5"),
        ),
        (
            SegmentListError::Failed,
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
        (
            SegmentListError::InvalidCursor,
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
        ),
    ];
    for (err, status, retry) in list_errors {
        *e.lister.fail.lock().unwrap() = Some(err);
        let resp = e.clip(T0, T0 + 3_000).await;
        assert_eq!(resp.status(), status, "{err:?}");
        assert_eq!(hdr(resp.headers(), "retry-after"), retry, "{err:?}");
    }
    assert_eq!(e.files.open_handles(), 0);
}

// ---- refusals of the planner -----------------------------------------------------------------

#[tokio::test]
async fn planner_refusals_have_their_statuses() {
    // No fragment starts with a sync sample: 422, never an undecodable clip.
    let e = env();
    let delta = vec![(0, vec![(90_000u32, 100u32, false)])];
    e.put(1, Tier::Hot, T0, seg_of(AVCC_A, &delta), 1_000);
    let (status, code) = error_code(e.clip(T0, T0 + 1_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "no_sync_start")
    );

    // A clip over `clip.max_bytes` is 413 before any byte (16 MiB is the smallest cap).
    let small = ClipLimits::new(300, 16 * 1024 * 1024, 20_000).unwrap();
    let e = env_with(LIMITS, small, true);
    let big = vec![(0, vec![(90_000u32, 17 * 1024 * 1024u32, true)])];
    e.put(1, Tier::Hot, T0, seg_of(AVCC_A, &big), 1_000);
    let (status, code) = error_code(e.clip(T0, T0 + 1_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, "clip_too_large")
    );

    // More than `clip.max_fragments`: 1001 fragments of 0.1 s against a cap of 1000.
    let few = ClipLimits::new(300, 512 * 1024 * 1024, 1_000).unwrap();
    let e = env_with(LIMITS, few, true);
    let frags: Vec<(u64, Vec<Sample>)> = (0..1_001)
        .map(|i| (i * 9_000, vec![(9_000u32, 10u32, true)]))
        .collect();
    e.put(1, Tier::Hot, T0, seg_of(AVCC_A, &frags), 101_000);
    let (status, code) = error_code(e.clip(T0, T0 + 120_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "too_many_fragments")
    );

    // One fragment over the per-fragment buffer bound (32 MiB) is refused before any byte, even
    // when `clip.max_bytes` would allow it.
    let wide = ClipLimits::new(300, 128 * 1024 * 1024, 20_000).unwrap();
    let e = env_with(LIMITS, wide, true);
    let huge = vec![(0, vec![(90_000u32, 33 * 1024 * 1024u32, true)])];
    e.put(1, Tier::Hot, T0, seg_of(AVCC_A, &huge), 1_000);
    let (status, code) = error_code(e.clip(T0, T0 + 1_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "fragment_too_large")
    );
    assert_eq!(e.files.open_handles(), 0, "a refused clip holds no handle");

    // A segment the box walk cannot read: 422.
    let e = env();
    let mut junk = seg(AVCC_A, 2);
    junk[4] = b'x'; // the ftyp fourcc
    e.put(1, Tier::Hot, T0, junk, 2_000);
    let (status, code) = error_code(e.clip(T0, T0 + 2_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment")
    );
}

#[tokio::test]
async fn a_codec_change_ends_the_clip_with_the_header() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    e.put(2, Tier::Hot, T0 + 2_000, seg(AVCC_B, 2), 2_000);
    let resp = e.clip(T0, T0 + 4_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-truncated"),
        Some("codec_change")
    );
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 2);
}

#[tokio::test]
async fn more_than_32_segments_are_cut_at_the_32nd_with_the_header() {
    let e = env();
    for i in 0..40u64 {
        let start = T0 + i64::try_from(i).unwrap() * 1_000;
        e.put(i + 1, Tier::Hot, start, seg(AVCC_A, 1), 1_000);
    }
    let resp = e.clip(T0, T0 + 40_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-truncated"),
        Some("max_segments")
    );
    let body = bytes_of(resp).await;
    assert_eq!(parse(&body).frags.len(), 32);
    // The 33rd is opened to find out there is more; the 34th and later never are.
    assert!(e.files.opened_total.load(Ordering::SeqCst) <= 33);
    assert_eq!(
        e.files.open_handles(),
        0,
        "every handle is closed after the body"
    );
}

#[tokio::test]
async fn the_open_segment_header_needs_the_range_to_reach_the_bound() {
    // Recorded up to T0 + 3 s. The index has no row for the open segment after it.
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    // Now is 100 s after the data and the request ends there: the end is inside the open-segment
    // bound (240 s) of now and the clip is shorter than asked.
    e.now.store(T0 + 100_000, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 90_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-truncated"),
        Some("open_segment")
    );
    let _ = bytes_of(resp).await;
    // Data that ends exactly where the request does is complete, not cut by an open segment.
    let resp = e.clip(T0, T0 + 3_000).await;
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    let _ = bytes_of(resp).await;
    // The same request when now is far later: the data is missing, not in an open segment.
    e.now.store(T0 + 1_000_000, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 90_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    let _ = bytes_of(resp).await;
    // A clip that is not shorter than asked never carries it, however recent.
    e.now.store(T0 + 100_000, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 2_500).await;
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    let _ = bytes_of(resp).await;
}

// ---- streaming, idle timeout and the cap -----------------------------------------------------

/// A segment of `n` one-second fragments of about `body` bytes each.
fn fat(n: u64, body: u32) -> Vec<u8> {
    let frags: Vec<(u64, Vec<Sample>)> = (0..n).map(|i| (i * S, second(body))).collect();
    seg_of(AVCC_A, &frags)
}

#[tokio::test]
async fn the_body_is_sent_in_bounded_chunks() {
    let e = env();
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    let mut resp = e.clip(T0, T0 + 3_000).await;
    let (mut total, mut biggest) = (0usize, 0usize);
    while let Some(frame) = resp.body_mut().frame().await {
        let data = frame.unwrap().into_data().unwrap();
        total += data.len();
        biggest = biggest.max(data.len());
    }
    // Each fragment is about 300 kB; no chunk is above the 64 KiB read size.
    assert!(total > 900_000, "{total}");
    assert!(biggest <= 64 * 1024, "{biggest}");
}

/// Lets every ready task, and one round trip of the blocking pool, run.
async fn settle() {
    for _ in 0..5 {
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
}

async fn advance_until(step: Duration, mut done: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if done() {
            return;
        }
        tokio::time::advance(step).await;
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        tokio::task::yield_now().await;
    }
    panic!("the condition never held");
}

#[tokio::test(start_paused = true)]
async fn a_slow_reader_is_dropped_after_the_idle_timeout_and_counts_against_the_cap() {
    let e = env_with(
        Limits {
            download_idle: IDLE,
            clip_max_concurrent: 1,
            clip_max_concurrent_per_principal: 2,
            ..LIMITS
        },
        ClipLimits::default(),
        true,
    );
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    let mut first = e.clip(T0, T0 + 3_000).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(e.files.open_handles(), 1);
    // The one clip slot is taken: a second clip is refused, and the refusal opens nothing. A
    // recordings download is not: clips have a permit class of their own (#395).
    let second = e.clip(T0, T0 + 3_000).await;
    assert_eq!(second.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(hdr(second.headers(), "retry-after"), Some("5"));
    assert_eq!(e.files.open_handles(), 1);
    let dl = e.get("/api/v1/recordings/1/file").await;
    assert_eq!(dl.status(), StatusCode::OK);
    drop(dl);
    for _ in 0..10 {
        settle().await;
    }
    assert_eq!(e.files.open_handles(), 1);
    // The reader never polls: the pump drops the handle after the idle timeout.
    advance_until(IDLE, || e.files.open_handles() == 0).await;
    // The client sees a true prefix and then an error, never a clean end.
    let mut got = 0usize;
    let mut failed = false;
    while let Some(frame) = first.body_mut().frame().await {
        match frame {
            Ok(f) => got += f.into_data().unwrap().len(),
            Err(_) => failed = true,
        }
    }
    assert!(failed, "a cut clip ends in an error");
    assert!(got > 0 && got < 900_000, "{got}");
    // The slot is free again once the pump has ended.
    let mut served = None;
    for _ in 0..10_000 {
        let resp = e.clip(T0, T0 + 1_000).await;
        if resp.status() == StatusCode::OK {
            served = Some(resp);
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(served.is_some(), "the cut clip freed its slot");
}

#[tokio::test(start_paused = true)]
async fn a_reader_just_under_the_idle_timeout_is_not_cut() {
    let e = env();
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    let mut resp = e.clip(T0, T0 + 3_000).await;
    let len: usize = hdr(resp.headers(), "content-length")
        .unwrap()
        .parse()
        .unwrap();
    let mut got = 0usize;
    while let Some(frame) = resp.body_mut().frame().await {
        got += frame.unwrap().into_data().unwrap().len();
        // Pause just under the timeout. Paused time auto-advances only once the pump is idle with
        // its timer armed, so the pump has blocked on the next chunk before time moves, and it
        // observes the elapsed pause before the next read. A timeout shorter than the pause fires.
        tokio::time::sleep(IDLE.checked_sub(Duration::from_millis(1)).unwrap()).await;
    }
    assert_eq!(got, len);
}

#[tokio::test]
async fn a_segment_that_changes_after_planning_aborts_the_body_without_padding() {
    let e = env();
    let bytes = fat(3, 1_000);
    // The second fragment starts after the init and the first fragment.
    let table = fragment_table(&mut SliceSource(&bytes), None).unwrap();
    let second_at = table.fragments[1].offset;
    e.put(1, Tier::Hot, T0, bytes, 3_000);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let len: usize = hdr(resp.headers(), "content-length")
        .unwrap()
        .parse()
        .unwrap();
    // The file changes under the plan, before the pump reads it (the pump task has not run yet on
    // this single-threaded runtime).
    e.files.sabotage_from.store(second_at, Ordering::SeqCst);
    let mut body = resp.into_body();
    let (mut got, mut failed) = (0usize, false);
    while let Some(frame) = body.frame().await {
        match frame {
            Ok(f) => got += f.into_data().unwrap().len(),
            Err(_) => failed = true,
        }
    }
    assert!(failed, "the changed fragment ends the body in an error");
    // The init and the first fragment were delivered; the changed one never is, and nothing pads.
    assert!(got > 0 && got < len, "{got} of {len}");
    assert_eq!(e.files.open_handles(), 0);
}

// ---- recap -----------------------------------------------------------------------------------

#[tokio::test]
async fn recap_without_an_event_is_404_and_without_a_lister_503() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 8), 8_000);
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "no_qualifying_event")
    );
    assert_eq!(e.lister_calls(), 0, "no event, no listing of segments");
    // No events port was given to the router: fail closed.
    let bare = env_with(LIMITS, ClipLimits::default(), false);
    let resp = bare.recap().await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn recap_covers_two_seconds_before_the_start_to_the_end() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 8), 8_000);
    // Event [T0 + 4.2 s, T0 + 5.2 s]. From 2 s before its start: T0 + 2.2 s, in the fragment
    // [2 s, 3 s); the end T0 + 5.2 s is in [5 s, 6 s). Fragments 2, 3, 4, 5 (tags 3 to 6).
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_200,
        T0 + 5_200,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers().clone();
    assert_eq!(
        hdr(&h, "wardenlens-clip-start-ms"),
        Some(&*(T0 + 2_000).to_string())
    );
    assert_eq!(
        hdr(&h, "wardenlens-clip-end-ms"),
        Some(&*(T0 + 6_000).to_string())
    );
    assert!(h.get("wardenlens-clip-truncated").is_none());
    let p = parse(&bytes_of(resp).await);
    let tags: Vec<u8> = p.frags.iter().map(|f| f.3).collect();
    assert_eq!(tags, vec![3, 4, 5, 6]);
    assert_eq!(p.frags[0], (0, true, 1, 3));
    // The listing asked for this camera, every kind, from the window start (now - 600 s).
    let calls = e.events.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![(Some("cam-1".to_owned()), vec![], Some(NOW - 600_000))]
    );
}

#[tokio::test]
async fn recap_is_capped_at_30_seconds_and_says_so() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 80), 80_000);
    // A 60 s event from T0 + 4.2 s. The recap starts at T0 + 2.2 s and is cut at 30 s after that:
    // the range [2.2 s, 32.2 s) overlaps fragments 2 to 32 (31 of them); the cap cuts the end.
    e.closed(
        1,
        EventKind::Person,
        T0 + 4_200,
        T0 + 64_200,
        EndReason::MaxDuration,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-truncated"),
        Some("max_secs")
    );
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*(T0 + 2_000).to_string())
    );
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 31);
    // An event of exactly the cap (28 s + 2 s pre-roll = 30 s) is not marked.
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 80), 80_000);
    e.closed(
        1,
        EventKind::Person,
        T0 + 4_200,
        T0 + 32_200,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    let _ = bytes_of(resp).await;
}

#[tokio::test]
async fn recap_picks_the_latest_eligible_closed_event_inside_the_window() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 60), 60_000);
    // Newest first by start: an open event, a `restart`, an `abandoned`, then a `source_lost` at
    // T0 + 10 s, then a `stopped` at T0 + 5 s. The first eligible closed one wins.
    e.put_event(5, EventKind::Motion, T0 + 50_000, EventEnd::Open);
    e.closed(
        4,
        EventKind::Motion,
        T0 + 40_000,
        T0 + 41_000,
        EndReason::Restart,
    );
    e.closed(
        3,
        EventKind::Motion,
        T0 + 30_000,
        T0 + 31_000,
        EndReason::Abandoned,
    );
    e.closed(
        2,
        EventKind::Motion,
        T0 + 10_000,
        T0 + 11_000,
        EndReason::SourceLost,
    );
    e.closed(
        1,
        EventKind::Motion,
        T0 + 5_000,
        T0 + 6_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    // From 8 s: fragment [8, 9); to 11 s: fragment [11, 12) contains 11.000? The end is exclusive
    // so [8, 11) overlaps 8, 9, 10: start T0 + 8 s, end T0 + 11 s. (Event end 11.0 s sits on a
    // fragment boundary.)
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*(T0 + 8_000).to_string())
    );
    let _ = bytes_of(resp).await;
    // Only ineligible or open events: 404.
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 60), 60_000);
    e.put_event(3, EventKind::Motion, T0 + 50_000, EventEnd::Open);
    e.closed(
        2,
        EventKind::Motion,
        T0 + 40_000,
        T0 + 41_000,
        EndReason::Restart,
    );
    e.closed(
        1,
        EventKind::Motion,
        T0 + 30_000,
        T0 + 31_000,
        EndReason::Abandoned,
    );
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "no_qualifying_event")
    );
}

/// ADR 0017 section 7: a false alarm and an event that is being judged are passed over for an older eligible one, and are
/// `404` alone. The verdict is read when the recap is asked for, so a later `none` or `real` makes the event eligible.
#[tokio::test]
async fn recap_passes_over_filtered_and_pending_events_until_they_are_judged_otherwise() {
    let end = |at| EventEnd::Closed {
        at: UnixMs::new(at).unwrap(),
        reason: EndReason::Stopped,
    };
    let verdicts = FilterReason::ALL
        .map(Verdict::Filtered)
        .into_iter()
        .map(|v| (v, false))
        .chain([
            (Verdict::Pending, false),
            (Verdict::None, true),
            (Verdict::Real, true),
        ]);
    for (verdict, eligible) in verdicts {
        for query in ["", "?kind=motion"] {
            let uri = format!("/api/v1/cameras/cam-1/recap{query}");
            let e = env();
            e.put(1, Tier::Hot, T0, seg(AVCC_A, 60), 60_000);
            e.put_judged(2, EventKind::Motion, T0 + 30_000, end(T0 + 31_000), verdict);
            let resp = e.get(&uri).await;
            if eligible {
                assert_eq!(resp.status(), StatusCode::OK, "{verdict:?} alone");
                let _ = bytes_of(resp).await;
            } else {
                assert_eq!(
                    error_code(resp).await,
                    (StatusCode::NOT_FOUND, "no_qualifying_event".to_owned()),
                    "{verdict:?} alone"
                );
            }
            // With an older one that was never judged: the recap starts 2 s before the event it shows.
            e.put_event(1, EventKind::Motion, T0 + 10_000, end(T0 + 11_000));
            let starts = async |want: i64, what: &str| {
                let resp = e.get(&uri).await;
                assert_eq!(resp.status(), StatusCode::OK, "{verdict:?} {what}");
                assert_eq!(
                    hdr(resp.headers(), "wardenlens-clip-start-ms"),
                    Some(&*want.to_string()),
                    "{verdict:?} {what}"
                );
                let _ = bytes_of(resp).await;
            };
            let newer = T0 + 28_000;
            starts(if eligible { newer } else { T0 + 8_000 }, "with an older").await;
            for later in [Verdict::None, Verdict::Real] {
                e.events
                    .events
                    .lock()
                    .unwrap()
                    .retain(|ev| ev.id().get() != 2);
                e.put_judged(2, EventKind::Motion, T0 + 30_000, end(T0 + 31_000), later);
                starts(newer, "judged otherwise").await;
            }
        }
    }
}

#[tokio::test]
async fn recap_ignores_events_that_ended_before_the_window() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 20), 20_000);
    // Window is [now - 600 s, now]. Move now so the event (ended T0 + 6 s) ended 601 s ago.
    e.closed(
        1,
        EventKind::Motion,
        T0 + 5_000,
        T0 + 6_000,
        EndReason::Stopped,
    );
    e.now.store(T0 + 6_000 + 601_000, Ordering::SeqCst);
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "no_qualifying_event")
    );
    // At exactly 600 s it is still inside (the end is inclusive).
    e.now.store(T0 + 6_000 + 600_000, Ordering::SeqCst);
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    let _ = bytes_of(resp).await;
}

#[tokio::test]
async fn recap_kind_is_validated_through_the_event_kinds() {
    let e = env();
    // Every kind: 400 exactly for the kinds without an event code; the rest reach the lister.
    for kind in EventKind::ALL {
        let resp = e
            .get(&format!(
                "/api/v1/cameras/cam-1/recap?kind={}",
                kind.as_str()
            ))
            .await;
        let (status, code) = error_code(resp).await;
        if kind.event_code().is_none() {
            assert_eq!(
                (status, code.as_str()),
                (StatusCode::BAD_REQUEST, "invalid_kind"),
                "{kind:?}"
            );
        } else {
            assert_eq!(
                (status, code.as_str()),
                (StatusCode::NOT_FOUND, "no_qualifying_event"),
                "{kind:?}"
            );
        }
    }
    let calls = e.events.calls.lock().unwrap().clone();
    let asked: Vec<Vec<EventKind>> = calls.into_iter().map(|c| c.1).collect();
    let want: Vec<Vec<EventKind>> = EventKind::ALL
        .into_iter()
        .filter(|k| k.event_code().is_some())
        .map(|k| vec![k])
        .collect();
    assert_eq!(asked, want);
    // Everything else the query can get wrong.
    let thirty_three = "a".repeat(33);
    let table: Vec<(String, &str)> = vec![
        ("kind=nosuch".to_owned(), "invalid_kind"),
        ("kind=".to_owned(), "invalid_kind"),
        ("kind=Motion".to_owned(), "invalid_kind"),
        ("kind=motion%00".to_owned(), "invalid_kind"),
        ("kind=mo%0Ation".to_owned(), "invalid_kind"),
        (format!("kind={thirty_three}"), "invalid_kind"),
        ("kind=motion&kind=person".to_owned(), "duplicate_param"),
        ("kind=motion&kind=motion".to_owned(), "duplicate_param"),
        ("other=1".to_owned(), "unknown_param"),
        ("kind=motion&other=1".to_owned(), "unknown_param"),
        ("download=1".to_owned(), "unknown_param"),
        (
            format!("kind=motion&x={}", "a".repeat(300)),
            "query_too_long",
        ),
    ];
    for (query, code) in table {
        let resp = e.get(&format!("/api/v1/cameras/cam-1/recap?{query}")).await;
        let (status, got) = error_code(resp).await;
        assert_eq!(
            (status, got.as_str()),
            (StatusCode::BAD_REQUEST, code),
            "{query}"
        );
    }
}

#[tokio::test]
async fn recap_of_an_event_not_yet_indexed_is_425_or_404_by_age() {
    let e = env();
    // The event ended 30 s ago and no segment covers it yet (the open segment is not indexed).
    e.closed(
        1,
        EventKind::Motion,
        NOW - 40_000,
        NOW - 30_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::TOO_EARLY);
    assert_eq!(hdr(resp.headers(), "retry-after"), Some("5"));
    // Ended 250 s ago (outside the 240 s bound): the data is missing, not in an open segment.
    let e = env();
    e.closed(
        1,
        EventKind::Motion,
        NOW - 260_000,
        NOW - 250_000,
        EndReason::Stopped,
    );
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    // Ended 239 s ago: still inside the bound.
    let e = env();
    e.closed(
        1,
        EventKind::Motion,
        NOW - 250_000,
        NOW - 239_000,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::TOO_EARLY);
}

#[tokio::test]
async fn a_recap_pre_roll_in_an_earlier_codec_starts_at_the_events_own_segment() {
    let e = env();
    // A (codec A) [T0, T0 + 4 s), B (codec B) [T0 + 4 s, T0 + 8 s). The event starts at 4.5 s:
    // its pre-roll (2.5 s) lies in A, a different codec configuration, so the recap starts in B
    // at the fragment holding the event start, [4 s, 5 s).
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    e.put(2, Tier::Hot, T0 + 4_000, seg(AVCC_B, 4), 4_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_500,
        T0 + 6_500,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*(T0 + 4_000).to_string())
    );
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    // B's fragments [4,5), [5,6), [6,7): tags 1, 2, 3.
    let tags: Vec<u8> = parse(&bytes_of(resp).await)
        .frags
        .iter()
        .map(|f| f.3)
        .collect();
    assert_eq!(tags, vec![1, 2, 3]);
}

#[tokio::test]
async fn a_recap_whose_pre_roll_shares_the_codec_keeps_it() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    e.put(2, Tier::Hot, T0 + 4_000, seg(AVCC_A, 4), 4_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_500,
        T0 + 6_500,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    // Pre-roll from 2.5 s: A's fragment [2, 3) through B's [6, 7): 5 fragments.
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*(T0 + 2_000).to_string())
    );
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 5);
}

// ---- boundaries and the rest of the table ----------------------------------------------------

#[tokio::test]
async fn the_open_segment_bound_is_exclusive_at_exactly_240_seconds() {
    // A recap of an event that ended exactly 240 s ago is 404 (not 425); 1 ms later is 425.
    let e = env();
    e.closed(
        1,
        EventKind::Motion,
        NOW - 250_000,
        NOW - 240_000,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::NOT_FOUND);
    let e = env();
    e.closed(
        1,
        EventKind::Motion,
        NOW - 250_000,
        NOW - 239_999,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::TOO_EARLY);
    // The same bound for the header: a short clip whose `to` is exactly 240 s old has none.
    for (to_age, header) in [(240_000, None), (239_999, Some("open_segment"))] {
        let e = env();
        e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
        e.now.store(T0 + 90_000 + to_age, Ordering::SeqCst);
        let resp = e.clip(T0, T0 + 90_000).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            hdr(resp.headers(), "wardenlens-clip-truncated"),
            header,
            "{to_age}"
        );
        let _ = bytes_of(resp).await;
    }
}

/// A one-fragment segment whose fragment (`moof` + `mdat`) is exactly `total` bytes.
fn segment_with_fragment_of(total: u64) -> Vec<u8> {
    let probe = seg_of(AVCC_A, &[(0, vec![(90_000u32, 1000u32, true)])]);
    let t = fragment_table(&mut SliceSource(&probe), None).unwrap();
    let have = t.fragments[0].total_len().unwrap();
    let want = 1000 + (total - have);
    let bytes = seg_of(
        AVCC_A,
        &[(0, vec![(90_000u32, u32::try_from(want).unwrap(), true)])],
    );
    let t = fragment_table(&mut SliceSource(&bytes), None).unwrap();
    assert_eq!(t.fragments[0].total_len().unwrap(), total);
    bytes
}

#[tokio::test]
async fn a_fragment_of_exactly_the_buffer_bound_is_served_and_one_byte_more_is_not() {
    let wide = ClipLimits::new(300, 128 * 1024 * 1024, 20_000).unwrap();
    let cap = 32 * 1024 * 1024u64;
    let e = env_with(LIMITS, wide, true);
    e.put(1, Tier::Hot, T0, segment_with_fragment_of(cap), 1_000);
    let resp = e.clip(T0, T0 + 1_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(u64::try_from(bytes_of(resp).await.len()).unwrap() > cap);
    let e = env_with(LIMITS, wide, true);
    e.put(1, Tier::Hot, T0, segment_with_fragment_of(cap + 1), 1_000);
    let (status, code) = error_code(e.clip(T0, T0 + 1_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "fragment_too_large")
    );
}

#[tokio::test]
async fn the_index_is_paged_until_a_clip_has_what_it_can_use() {
    let e = env();
    for i in 0..40u64 {
        e.put(
            i + 1,
            Tier::Hot,
            T0 + i64::try_from(i).unwrap() * 1_000,
            seg(AVCC_A, 1),
            1_000,
        );
    }
    // The index answers 10 rows a page whatever the limit: the route follows the cursor.
    e.lister.page_cap.store(10, Ordering::SeqCst);
    let resp = e.clip(T0, T0 + 40_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-truncated"),
        Some("max_segments")
    );
    // Right after the head: the pump holds the 32 segments the plan uses; the 33rd, opened only to
    // learn there is more, is already closed.
    assert_eq!(e.files.open_handles(), 32);
    let map = hdr(resp.headers(), "wardenlens-clip-segment-map")
        .unwrap()
        .to_owned();
    assert_eq!(map.split(',').count(), 32);
    assert!(map.len() <= 1024, "{}", map.len());
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 32);
    // 4 pages of 10 cover the 33 rows wanted; the cursor of each is passed on.
    let calls = e.lister.calls.lock().unwrap().len();
    assert_eq!(calls, 4);
    // With few segments, one page is all it takes.
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    let _ = bytes_of(e.clip(T0, T0 + 2_000).await).await;
    assert_eq!(e.lister_calls(), 1);
}

#[tokio::test]
async fn recap_reads_a_bounded_number_of_event_pages() {
    // Ten ineligible events (newest) then an eligible one; pages of 2: the eligible event is on
    // page 6, past the 5 pages a recap reads, so it is not found; with 8 ineligible ones it is on
    // page 5 and is.
    for (ineligible, found) in [(10u64, false), (8, true), (0, true)] {
        let e = env();
        e.put(1, Tier::Hot, T0, seg(AVCC_A, 60), 60_000);
        e.events.page_cap.store(2, Ordering::SeqCst);
        e.closed(
            1,
            EventKind::Motion,
            T0 + 5_000,
            T0 + 6_000,
            EndReason::Stopped,
        );
        for i in 0..ineligible {
            let start = T0 + 10_000 + i64::try_from(i).unwrap() * 1_000;
            e.closed(
                100 + i,
                EventKind::Motion,
                start,
                start + 500,
                EndReason::Restart,
            );
        }
        let resp = e.recap().await;
        let want = if found {
            StatusCode::OK
        } else {
            StatusCode::NOT_FOUND
        };
        assert_eq!(resp.status(), want, "{ineligible} ineligible events first");
        let _ = bytes_of(resp).await;
    }
}

#[tokio::test]
async fn failing_directory_events_and_oversized_event_pages_are_500() {
    let e = env();
    e.events.fail.store(true, Ordering::SeqCst);
    assert_eq!(e.recap().await.status(), StatusCode::INTERNAL_SERVER_ERROR);
    // A directory that fails is 500 on both routes.
    let store = FakeStore::default();
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let app = build(
        Arc::new(store),
        FakeDirectory {
            fail: true,
            ..FakeDirectory::default()
        },
        FakeStatus::default(),
        FakeStorage::default(),
        SharedLister(Arc::default()),
        SharedFiles(Arc::new(Files::new())),
        LIMITS,
    );
    let app = with_clips(
        app,
        ClipSettings::new(
            ClipLimits::default(),
            Arc::new(TestClock(Arc::new(AtomicI64::new(NOW)))),
        ),
    );
    for route in ["clip", "recap"] {
        let req = Request::builder()
            .uri(format!("/api/v1/cameras/cam-1/{route}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", token.expose()))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "{route}");
    }
}

#[tokio::test]
async fn a_router_without_clip_settings_answers_503() {
    let store = FakeStore::default();
    let token = Token::generate().unwrap();
    store.add(&token, false);
    let app = build(
        Arc::new(store),
        FakeDirectory {
            cameras: vec![camera("cam-1")],
            ..FakeDirectory::default()
        },
        FakeStatus::default(),
        FakeStorage::default(),
        SharedLister(Arc::default()),
        SharedFiles(Arc::new(Files::new())),
        LIMITS,
    );
    for route in ["clip", "recap"] {
        let req = Request::builder()
            .uri(format!("/api/v1/cameras/cam-1/{route}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", token.expose()))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{route}");
    }
}

#[tokio::test]
async fn an_undecodable_query_is_a_400() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
    // Not UTF-8 after decoding: a 400 of ours, whichever code names it, and nothing is read.
    for query in ["from=%ff&to=%fe", "from=%C0%AF&to=x"] {
        let resp = e.get(&format!("/api/v1/cameras/cam-1/clip?{query}")).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{query}");
    }
    assert_eq!(e.lister_calls(), 0);
}

/// Every `ClipError` and the answer it gets: `None` is "no data" (404, or 425 for a recent
/// recap); the rest is `(status, code)`.
#[tokio::test]
async fn every_planner_error_has_its_answer() {
    use crate::clips::{Refusal, plan_refusal};
    use wardenlens_core::clip::ClipError;
    use wardenlens_core::mp4box::Mp4BoxError;
    let table: Vec<(ClipError, Option<(StatusCode, &str)>)> = vec![
        (ClipError::NoSegments, None),
        (ClipError::NoFragments, None),
        (
            ClipError::EmptyRange {
                from_ms: 2,
                to_ms: 1,
            },
            Some((StatusCode::BAD_REQUEST, "empty_range")),
        ),
        (
            ClipError::SpanTooLong {
                span_ms: 301_000,
                max_secs: 300,
            },
            Some((StatusCode::BAD_REQUEST, "span_too_long")),
        ),
        (
            ClipError::NoSyncStart,
            Some((StatusCode::UNPROCESSABLE_ENTITY, "no_sync_start")),
        ),
        (
            ClipError::TooManyFragments { max: 1000 },
            Some((StatusCode::UNPROCESSABLE_ENTITY, "too_many_fragments")),
        ),
        (
            ClipError::TooLarge { bytes: 2, max: 1 },
            Some((StatusCode::PAYLOAD_TOO_LARGE, "clip_too_large")),
        ),
        (
            ClipError::TfdtBackwards { segment: 0 },
            Some((StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment")),
        ),
        (
            ClipError::OutOfOrder { segment: 1 },
            Some((StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment")),
        ),
        (
            ClipError::BadTimescale { timescale: 1000 },
            Some((StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment")),
        ),
        (
            ClipError::DurationTooLarge,
            Some((StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment")),
        ),
        (
            ClipError::BadInit(Mp4BoxError::TruncatedBox("init")),
            Some((StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment")),
        ),
        (
            ClipError::MissingSegment { segment: 0 },
            Some((StatusCode::INTERNAL_SERVER_ERROR, "internal_error")),
        ),
        (
            ClipError::Changed {
                segment: 0,
                what: "tfdt",
            },
            Some((StatusCode::INTERNAL_SERVER_ERROR, "internal_error")),
        ),
    ];
    for (err, want) in table {
        match (plan_refusal(&err), want) {
            (Refusal::NoData, None) => {}
            (Refusal::Reply(r), Some((status, code))) => {
                let got = error_code(*r).await;
                assert_eq!((got.0, got.1.as_str()), (status, code), "{err:?}");
            }
            (_, _) => panic!("{err:?}: wrong kind of answer"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_reader_is_cut_at_the_idle_timeout_and_not_before() {
    let e = env();
    e.put(1, Tier::Hot, T0, fat(3, 300_000), 3_000);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    // Never read. Under paused time the clock only auto-advances once every task is idle and no
    // blocking read is in flight, so `sleep` returns only after the pump has finished its read and
    // armed its idle timer at t = 0 (a fixed `settle()` does not guarantee that: #519).
    tokio::time::sleep(IDLE.checked_sub(Duration::from_millis(1)).unwrap()).await;
    assert_eq!(
        e.files.open_handles(),
        1,
        "not cut a millisecond before the timeout"
    );
    tokio::time::sleep(Duration::from_millis(2)).await;
    assert_eq!(e.files.open_handles(), 0, "cut once the timeout has passed");
    drop(resp);
}
mod adversary_308_r1;

// ---- round 2 ---------------------------------------------------------------------------------

/// Segment [T0, T0 + 3 s) is indexed; the event starts at T0 + 4 s, in the open segment. The plan
/// would end before the event starts, so there is no data for the event: 425 while it is recent.
#[tokio::test]
async fn recap_of_an_event_after_the_last_indexed_segment_is_425_then_404() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    e.now.store(T0 + 10_000, Ordering::SeqCst);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_000,
        T0 + 6_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::TOO_EARLY);
    assert_eq!(hdr(resp.headers(), "retry-after"), Some("5"));
    // Older than the open-segment bound: the data is missing, 404.
    e.now.store(T0 + 6_000 + OPEN_BOUND + 1, Ordering::SeqCst);
    assert_eq!(e.recap().await.status(), StatusCode::NOT_FOUND);
    // An event that starts exactly where the indexed data ends has none either (the end is
    // exclusive); one millisecond inside it is served.
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    e.now.store(T0 + 10_000, Ordering::SeqCst);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 3_000,
        T0 + 4_000,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::TOO_EARLY);
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 3), 3_000);
    e.now.store(T0 + 10_000, Ordering::SeqCst);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 2_999,
        T0 + 4_000,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::OK);
}

const OPEN_BOUND: i64 = 240_000;

#[tokio::test]
async fn an_event_ahead_of_the_clock_is_425_not_400() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 8), 8_000);
    e.closed(
        1,
        EventKind::Motion,
        NOW + 10_000,
        NOW + 20_000,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::TOO_EARLY);
}

#[tokio::test]
async fn a_pre_roll_only_clip_of_the_first_codec_is_425() {
    // A [T0, T0 + 4 s) in codec A; B is not indexed. The event starts at 4.5 s: the pre-roll is
    // only A, which ends before the event: no data for the event itself.
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    e.now.store(T0 + 10_000, Ordering::SeqCst);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_500,
        T0 + 6_500,
        EndReason::Stopped,
    );
    assert_eq!(e.recap().await.status(), StatusCode::TOO_EARLY);
}

/// (c): a needed middle segment of the same codec that cannot be opened fails the whole request
/// with the first segment's mapping, with no partial body and no handle left open.
#[tokio::test]
async fn a_needed_segment_that_cannot_be_opened_fails_the_request() {
    for (err, status) in [
        (
            SegmentOpenError::ArchiveUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (SegmentOpenError::NotFound, StatusCode::NOT_FOUND),
        (
            SegmentOpenError::Io {
                kind: io::ErrorKind::PermissionDenied,
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        let e = env();
        e.put(1, Tier::Hot, T0, seg(AVCC_A, 2), 2_000);
        e.put(2, Tier::Hot, T0 + 2_000, seg(AVCC_A, 2), 2_000);
        e.put(3, Tier::Hot, T0 + 4_000, seg(AVCC_A, 2), 2_000);
        e.files.fail.lock().unwrap().insert(2, err);
        let resp = e.clip(T0, T0 + 6_000).await;
        assert_eq!(resp.status(), status, "{err:?}");
        assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
        assert!(
            resp.headers()
                .get("content-length")
                .is_none_or(|v| v != "0")
        );
        let body = bytes_of(resp).await;
        assert!(!body.starts_with(b"\0\0"), "{err:?}: no video bytes");
        assert!(
            String::from_utf8(body).unwrap().starts_with("{\"error\""),
            "{err:?}"
        );
        assert_eq!(e.files.open_handles(), 0, "{err:?}");
    }
    // A readable middle segment makes the same request succeed (the fixture works).
    let e = env();
    for i in 0..3u64 {
        e.put(
            i + 1,
            Tier::Hot,
            T0 + i64::try_from(i).unwrap() * 2_000,
            seg(AVCC_A, 2),
            2_000,
        );
    }
    assert_eq!(e.clip(T0, T0 + 6_000).await.status(), StatusCode::OK);
}

/// The event starts exactly where codec A's segment ends and codec B's begins: the pre-roll clip
/// would end at the change, at the event start, so the recap starts in B (`<=`, not `<`).
#[tokio::test]
async fn a_codec_change_exactly_at_the_event_start_starts_the_recap_in_the_new_codec() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    e.put(2, Tier::Hot, T0 + 4_000, seg(AVCC_B, 4), 4_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_000,
        T0 + 6_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        hdr(resp.headers(), "wardenlens-clip-start-ms"),
        Some(&*(T0 + 4_000).to_string())
    );
    let _ = bytes_of(resp).await;
}

/// The second plan of the codec fallback fails for its own reason (B's only fragment is not a
/// sync sample): that error is the answer, not the old pre-roll-only plan's "no data".
#[tokio::test]
async fn the_codec_fallbacks_own_error_is_reported() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    let delta = vec![(0, vec![(90_000u32, 100u32, false)])];
    e.put(2, Tier::Hot, T0 + 4_000, seg_of(AVCC_B, &delta), 1_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_500,
        T0 + 4_800,
        EndReason::Stopped,
    );
    let (status, code) = error_code(e.recap().await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "no_sync_start")
    );
}
mod adversary_308_r2;
mod adversary_519_r1;

// ---- round 3 ---------------------------------------------------------------------------------

/// `old` one-second segments well before the range (the planner skips them), then `usable` back to
/// back from `T0`, all listed because the index answers every row of the camera.
fn put_skipped_then_usable(e: &Env, old: u64, usable: u64) {
    e.lister.unfiltered.store(true, Ordering::SeqCst);
    for i in 0..old {
        let start = T0 - 400_000 + i64::try_from(i).unwrap() * 1_000;
        e.put(i + 1, Tier::Hot, start, seg(AVCC_A, 1), 1_000);
    }
    for i in 0..usable {
        let start = T0 + i64::try_from(i).unwrap() * 1_000;
        e.put(old + i + 1, Tier::Hot, start, seg(AVCC_A, 1), 1_000);
    }
}

/// The listing is bounded (256 rows, 64 pages). When the bound is hit with the index still holding
/// rows, the clip is short and says `max_segments`, though fewer than 32 segments were used.
#[tokio::test]
async fn a_listing_cut_by_its_bound_says_max_segments() {
    // (skipped rows, usable rows, rows per page, whether the bound is hit, usable rows read,
    // lister calls)
    for (old, usable, page, hit, read, calls) in [
        (250u64, 20u64, 100usize, true, 6u64, 3usize), // row bound: 256 rows, 14 usable never listed
        (250, 20, 64, true, 6, 4),                     // 4 pages of 64 reach the bound exactly
        (60, 20, 1, true, 4, 64),                      // page bound: 64 pages of one row
        (250, 5, 100, false, 5, 3),                    // 255 rows: all read, the cursor ends
        (40, 20, 1, false, 20, 60),                    // 60 pages: all read
    ] {
        let e = env();
        put_skipped_then_usable(&e, old, usable);
        e.lister.page_cap.store(page, Ordering::SeqCst);
        let resp = e.clip(T0, T0 + 30_000).await;
        assert_eq!(resp.status(), StatusCode::OK, "{old}/{usable}/{page}");
        let truncated = hdr(resp.headers(), "wardenlens-clip-truncated").map(str::to_owned);
        let n = parse(&bytes_of(resp).await).frags.len();
        let want = if hit { Some("max_segments") } else { None };
        assert_eq!(truncated.as_deref(), want, "{old}/{usable}/{page}");
        assert!(n < 32 || !hit, "{n} used");
        assert_eq!(u64::try_from(n).unwrap(), read, "{old}/{usable}/{page}");
        assert_eq!(e.lister_calls(), calls, "{old}/{usable}/{page}");
        assert_eq!(e.files.open_handles(), 0);
    }
}

/// Segments the planner skips are closed at once: after the response head only the used ones (and
/// no skipped one) are open.
#[tokio::test]
async fn skipped_segments_are_closed_at_once() {
    let e = env();
    put_skipped_then_usable(&e, 20, 3);
    let resp = e.clip(T0, T0 + 3_000).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(e.files.open_handles(), 3);
    assert_eq!(e.files.opened_total.load(Ordering::SeqCst), 23);
    // Skipped segments are closed as they are found, not held to the end: never more than a few
    // open at once.
    assert!(e.files.peak_open.load(Ordering::SeqCst) <= 4);
    let _ = bytes_of(resp).await;
}

/// The tables read so far are bounded by `clip.max_fragments`: ten segments of 600 tiny fragments
/// against a cap of 1000 are refused (422) once the tables before the one just read hold more than
/// 1000 entries, so the later segments are never opened.
#[tokio::test]
async fn table_memory_is_bounded_by_the_fragment_cap() {
    let few = ClipLimits::new(300, 512 * 1024 * 1024, 1_000).unwrap();
    let e = env_with(LIMITS, few, true);
    for i in 0..10u64 {
        let frags: Vec<(u64, Vec<Sample>)> = (0..600)
            .map(|j| (j * 900, vec![(900u32, 10u32, true)]))
            .collect();
        e.put(
            i + 1,
            Tier::Hot,
            T0 + i64::try_from(i).unwrap() * 6_000,
            seg_of(AVCC_A, &frags),
            6_000,
        );
    }
    let (status, code) = error_code(e.clip(T0, T0 + 60_000).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNPROCESSABLE_ENTITY, "too_many_fragments")
    );
    // Segments 1 and 2 hold 1200 entries; reading the 3rd finds more than 1000 before it. The 4th
    // is never opened.
    assert_eq!(e.files.opened_total.load(Ordering::SeqCst), 3);
    assert_eq!(e.files.open_handles(), 0);
    // Exactly at the cap is allowed: four segments of 500 entries; the 4th is read, and the 5th is
    // not (1500 entries precede it... the check is on the entries before the one just read).
    let e = env_with(LIMITS, few, true);
    for i in 0..6u64 {
        let frags: Vec<(u64, Vec<Sample>)> = (0..500)
            .map(|j| (j * 900, vec![(900u32, 10u32, true)]))
            .collect();
        e.put(
            i + 1,
            Tier::Hot,
            T0 + i64::try_from(i).unwrap() * 6_000,
            seg_of(AVCC_A, &frags),
            6_000,
        );
    }
    let (status, _) = error_code(e.clip(T0, T0 + 36_000).await).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(e.files.opened_total.load(Ordering::SeqCst), 4);
}

/// A recap cut by the data's age, not by the cap, says nothing when the data is old (it is missing,
/// not in an open segment) and `max_secs` only when the cap really cut the plan.
#[tokio::test]
async fn a_recap_short_of_its_cap_by_old_missing_data_has_no_header() {
    let e = env();
    // Indexed 10 s from NOW - 302 s; the event [NOW - 300 s, NOW - 200 s] needs 30 s of it.
    e.put(1, Tier::Hot, NOW - 302_000, seg(AVCC_A, 10), 10_000);
    e.closed(
        1,
        EventKind::Motion,
        NOW - 300_000,
        NOW - 200_000,
        EndReason::Stopped,
    );
    let resp = e.recap().await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().get("wardenlens-clip-truncated").is_none());
    assert_eq!(parse(&bytes_of(resp).await).frags.len(), 10);
}

/// Codec A holds the pre-roll, codec B the event; the clock is before the event's start (an event
/// engine on another clock): the second plan would be an empty range, which is "no data" (425), not
/// a client error.
#[tokio::test]
async fn a_codec_fallback_for_an_event_ahead_of_the_clock_is_425() {
    let e = env();
    e.put(1, Tier::Hot, T0, seg(AVCC_A, 4), 4_000);
    e.put(2, Tier::Hot, T0 + 4_000, seg(AVCC_B, 4), 4_000);
    e.closed(
        1,
        EventKind::Motion,
        T0 + 4_500,
        T0 + 6_000,
        EndReason::Stopped,
    );
    // The clock is before the start (4.4 s), exactly at it (4.5 s).
    for now in [T0 + 4_400, T0 + 4_500] {
        e.now.store(now, Ordering::SeqCst);
        let resp = e.recap().await;
        assert_eq!(resp.status(), StatusCode::TOO_EARLY, "now {}", now - T0);
        assert_eq!(hdr(resp.headers(), "retry-after"), Some("5"));
    }
}

mod recap_598;
mod transfers_395;
