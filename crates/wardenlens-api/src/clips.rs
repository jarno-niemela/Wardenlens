//! Clip and recap routes (ADR 0008 section 10): `GET /api/v1/cameras/{id}/clip` and
//! `GET /api/v1/cameras/{id}/recap`.
//!
//! A clip is a run of whole recorded fragments, concatenated, with the `mfhd` number and the
//! `tfdt` re-based and the init segment's duration rewritten. No byte is decoded or re-encoded.
//! The choice of fragments is core's pure planner ([`plan_clip`]) and the per-fragment rewrite is
//! core's [`rewrite_fragment`]; this module only reads. It goes through the [`SegmentLister`] and
//! [`SegmentFiles`] ports and holds no path, root or directory handle (ADR 0005, #62).
//!
//! # Clip
//!
//! `?from=<rfc3339>&to=<rfc3339>[&download=0|1]`. Both times are required; `to` is clamped to now
//! first; then `from < to` (`400 empty_range`, which includes a `from` in the future) and
//! `to - from` at most `clip.max_span_secs` (`400 span_too_long`: refused, never truncated). A
//! `+` in an offset must be sent as `%2B`. An unknown or repeated key, a bad value and a query
//! over 256 bytes are `400`, each with its own code, before the index is asked anything. `HEAD` is
//! `405` (the route table), so no stream is opened for it.
//!
//! No recording in range is `404`. A recorded range answers `200 video/mp4` with an exact
//! `Content-Length` and the headers `Wardenlens-Clip-Start-Ms`, `Wardenlens-Clip-End-Ms`,
//! `Wardenlens-Clip-Segment-Map` and, when the clip is shorter than asked,
//! `Wardenlens-Clip-Truncated`. `download=1` adds `Content-Disposition: attachment`.
//!
//! Refusals of the planner, each before any byte: `422` for a range with no sync sample
//! (`no_sync_start`), over `clip.max_fragments` (`too_many_fragments`), a fragment above
//! [`MAX_FRAGMENT_BYTES`] (`fragment_too_large`) or a segment the box walk cannot read
//! (`unprocessable_segment`); `413` over `clip.max_bytes` (`clip_too_large`). A segment that cannot
//! be opened maps as in the recordings download (`404`, archive unavailable `503`, index
//! unavailable `503` with `Retry-After`, I/O `500`).
//!
//! # Recap
//!
//! `?kind=<EventKind>` (optional). The clip of the camera's latest closed event whose end reason is
//! [`recap_eligible`](wardenlens_core::events::EndReason::recap_eligible), whose verdict is too
//! ([`Verdict::recap_eligible`](wardenlens_core::events::Verdict::recap_eligible): neither a false alarm nor still being
//! judged, ADR 0017 section 7; read at each request, so a later verdict counts) and that ended within
//! `recap.window_secs` (600) of now, from [`RECAP_PRE_ROLL_MS`] before its start to its end, capped at
//! `recap.max_secs` (30) (the cap cuts the end: `Wardenlens-Clip-Truncated: max_secs`). None is
//! `404 no_qualifying_event`. The events come from the [`ClipSettings::with_events`] port; a router
//! without one answers `503`. The event listing is read newest first for at most
//! [`MAX_EVENT_PAGES`] pages; an eligible event deeper than that is not found.
//!
//! If the pre-roll falls in a segment of another codec configuration the clip would end at the
//! change and miss the event, so the recap is planned again from the event's own start.
//!
//! The open segment is not indexed (ADR 0005 section 2), so a recap whose range holds no indexed
//! data and ends within [`OPEN_SEGMENT_BOUND_MS`] of now is `425 Too Early` with `Retry-After: 5`;
//! an older one is `404`. A clip (or recap) that is shorter than asked and whose end lies within
//! the same bound of now carries `Wardenlens-Clip-Truncated: open_segment`.
//!
//! # Streaming and limits
//!
//! The response is built incrementally: the segments' fragment tables are walked on the blocking
//! pool (at most [`MAX_CLIP_SEGMENTS`] opened, plus one to learn there is more), the plan is made
//! from the tables alone, and then a pump task reads **one fragment at a time**, verifies and
//! rewrites it, and sends it in 64 KiB chunks through the one-slot channel of the recordings
//! download. At most one fragment (at most [`MAX_FRAGMENT_BYTES`]) is in memory per response. The
//! pump shares the idle timeout and the truncated-body behaviour of the download: a chunk the client does not take
//! within the idle timeout ends the response, and a fragment that no longer matches the plan (a
//! short read, a changed box) ends it too, never padded. Plan and copy use the same open handle.
//!
//! # Admission, recheck and slow readers (#395)
//!
//! A clip or recap shares its admission and its outflow with the recordings download (see
//! [`crate::transfer`]): one slot of the connection's media-stream budget (`503 connection_busy`,
//! `Retry-After: 5`), then the per-principal cap of its own permit class (`clip.max_concurrent_per_principal`,
//! default 2: `429`, `Retry-After: 5`), then the class's global cap (`clip.max_concurrent`, default 4:
//! `503`, `Retry-After: 5`). The class is its own, so stalled clips never make a download `503`. The
//! credential is re-validated every 30 s on a task of its own (ADR 0008 section 6): a revoke
//! truncates the body, a third failed period aborts the connection. A reader below the floor of
//! the outflow is cut. A refusal holds no slot of any kind.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Extension, Path, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER,
};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use tokio::sync::mpsc;
use wardenlens_core::camera::{CameraDirectory, CameraId, CameraStatus};
use wardenlens_core::clip::{
    ClipError, ClipPlan, ClipRange, MAX_CLIP_SEGMENTS, SegmentFragments, Truncation,
    patch_init_duration, plan_clip, rewrite_fragment,
};
use wardenlens_core::events::{
    EventEnd, EventFilter, EventKind, EventLimit, EventListError, EventLister, parse_event_kind,
};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{
    ByteSource, FragmentTable, Mp4BoxError, SourceError, fragment_table,
};
use wardenlens_core::storage::{
    IndexedSegment, SegmentFiles, SegmentListError, SegmentLister, SegmentOpenError,
};
use wardenlens_core::time::{Clock, Timestamp, UnixMs};

use crate::auth::Caller;
use crate::cameras::CameraPorts;
use crate::error::{ErrorBody, coded_response, error_response};
use crate::recordings::{
    CHUNK_BYTES, PumpBody, RecordingPorts, index_unavailable, open_error_response,
};
use crate::rfc3339;
use crate::transfer::{Admission, Class, Conn, Outflow};

/// How far before an event's start a recap begins (ADR 0008 section 10).
pub(crate) const RECAP_PRE_ROLL_MS: i64 = 2_000;
/// How long the open segment can hide data from the index: twice the 120 s hard segment maximum
/// (ADR 0005 section 2 rule 3a), in milliseconds.
pub(crate) const OPEN_SEGMENT_BOUND_MS: i64 = 240_000;
/// The largest single fragment a response buffers; a larger one is refused before any byte. The
/// recorder flushes a fragment early at [`wardenlens_core::recording::MAX_FRAGMENT_BYTES`]
/// (16 MiB), so twice that leaves room for the `moof` and for adopted or foreign files while still
/// bounding the buffer (SEC-3).
pub(crate) const MAX_FRAGMENT_BYTES: u64 =
    wardenlens_core::recording::MAX_FRAGMENT_BYTES.saturating_mul(2);
/// Longest query accepted (ADR 0008 section 4).
const MAX_QUERY_BYTES: usize = 256;
/// Most pages of events a recap reads looking for an eligible one.
const MAX_EVENT_PAGES: usize = 5;
/// Page size of those reads.
const EVENT_PAGE: usize = 100;
/// Segments asked of the index per page.
const SEGMENT_PAGE: usize = 100;
/// Most rows read from the index for one clip. A range of 900 s holds far fewer segments; if the
/// index still has more when this is reached the clip is cut and says `max_segments`.
const MAX_SEGMENT_ROWS: usize = 256;
/// Most pages read: the index may answer fewer rows than asked (the port says "at most"), so this is
/// above `MAX_SEGMENT_ROWS / SEGMENT_PAGE` and bounds a pathological index that returns one row a
/// page.
const MAX_SEGMENT_PAGES: usize = 64;

/// What the clip and recap routes need beyond the recordings ports: the caps, the wall clock and,
/// for the recap, the event listing. Give it to a finished router with [`with_clips`]; a router
/// that never gets it answers `503` to both routes (fail closed).
#[derive(Clone)]
pub struct ClipSettings {
    limits: ClipLimits,
    clock: Arc<dyn Clock + Send + Sync>,
    events: Option<Arc<dyn RecapEvents>>,
}

impl ClipSettings {
    /// Settings with the clip caps and the wall clock (used for the `to` clamp, the recap window
    /// and the open-segment bound). The recap needs [`with_events`](Self::with_events) too.
    #[must_use]
    pub fn new(limits: ClipLimits, clock: Arc<dyn Clock + Send + Sync>) -> Self {
        Self {
            limits,
            clock,
            events: None,
        }
    }

    /// Gives the recap its event listing (ADR 0007 section 8). Without it `/recap` is `503`.
    #[must_use]
    pub fn with_events<E: EventLister + Send + Sync + 'static>(mut self, events: E) -> Self {
        self.events = Some(Arc::new(events));
        self
    }
}

impl ClipSettings {
    /// The configured clip and recap caps, for the capabilities document.
    pub(crate) fn limits(&self) -> ClipLimits {
        self.limits
    }
}

impl std::fmt::Debug for ClipSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipSettings")
            .field("limits", &self.limits)
            .field("events", &self.events.is_some())
            .finish_non_exhaustive()
    }
}

/// Gives `router` the settings of the clip and recap routes. Call it once, on the finished router.
pub fn with_clips(router: Router, settings: ClipSettings) -> Router {
    router.layer(Extension(settings))
}

type EventFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ClosedEvent>, EventListError>> + Send + 'a>>;

/// The latest eligible closed event, as a recap needs it. Object safe so that [`ClipSettings`]
/// does not carry the lister's type (the router functions are generic only over the ports they
/// were built with; the events port arrives later, as the event socket's settings do).
trait RecapEvents: Send + Sync {
    fn latest<'a>(
        &'a self,
        camera: &'a CameraId,
        kind: Option<EventKind>,
        since: UnixMs,
    ) -> EventFuture<'a>;
}

/// An event's span, wall-clock milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClosedEvent {
    start_ms: i64,
    end_ms: i64,
}

impl<E: EventLister + Send + Sync> RecapEvents for E {
    fn latest<'a>(
        &'a self,
        camera: &'a CameraId,
        kind: Option<EventKind>,
        since: UnixMs,
    ) -> EventFuture<'a> {
        Box::pin(async move {
            let kinds: Vec<EventKind> = kind.into_iter().collect();
            let filter = EventFilter::new(Some(camera.clone()), &kinds, Some(since), None)
                .map_err(|_| EventListError::Failed)?;
            let limit = EventLimit::new(EVENT_PAGE).map_err(|_| EventListError::Failed)?;
            let mut cursor = None;
            for _ in 0..MAX_EVENT_PAGES {
                let page = self.list(&filter, limit, cursor.as_ref()).await?;
                for event in &page.items {
                    // Newest first by start: the first eligible closed event is the latest.
                    if let EventEnd::Closed { at, reason } = event.end()
                        && reason.recap_eligible()
                        && event.verdict().recap_eligible()
                        && at >= since
                    {
                        return Ok(Some(ClosedEvent {
                            start_ms: event.started_at().as_i64(),
                            end_ms: at.as_i64(),
                        }));
                    }
                }
                match page.next {
                    Some(next) => cursor = Some(next),
                    None => break,
                }
            }
            Ok(None)
        })
    }
}

/// The state of the two routes: the camera directory (for `404`) and the recordings ports.
pub(crate) struct ClipPorts<D, C, R, F> {
    pub(crate) cameras: Arc<CameraPorts<D, C>>,
    pub(crate) recordings: Arc<RecordingPorts<R, F>>,
}

/// Why a request ends without a clip.
pub(crate) enum Refusal {
    /// No indexed data covers the range.
    NoData,
    /// A finished answer.
    Reply(Box<Response>),
}

impl From<Response> for Refusal {
    /// Boxed: a `Response` is large for the `Err` side of a `Result`.
    fn from(r: Response) -> Self {
        Self::Reply(Box::new(r))
    }
}

impl Refusal {
    /// The response of a request that ends here: no data is `404` (a recap decides otherwise
    /// before it gets here).
    pub(crate) fn answer(self) -> Response {
        match self {
            Self::NoData => error_response(StatusCode::NOT_FOUND),
            Self::Reply(r) => *r,
        }
    }
}

fn refuse(status: StatusCode, code: &'static str) -> Response {
    coded_response(status, code)
}

fn plain(status: StatusCode) -> Response {
    error_response(status)
}

/// The query as `name -> value`, checked against the names the route accepts (a pass-list): an
/// unknown name is `unknown_param`, a repeated one `duplicate_param`, a query over 256 bytes
/// `query_too_long`, one that does not decode `bad_query`.
fn query_params(
    uri: &Uri,
    allowed: &[&'static str],
) -> Result<HashMap<&'static str, String>, Refusal> {
    let raw = uri.query().unwrap_or("");
    if raw.len() > MAX_QUERY_BYTES {
        return Err(refuse(StatusCode::BAD_REQUEST, "query_too_long").into());
    }
    let Query(pairs) = Query::<Vec<(String, String)>>::try_from_uri(uri)
        .map_err(|_| Refusal::from(refuse(StatusCode::BAD_REQUEST, "bad_query")))?;
    let mut out = HashMap::new();
    for (name, value) in pairs {
        let Some(known) = allowed.iter().find(|a| **a == name) else {
            return Err(refuse(StatusCode::BAD_REQUEST, "unknown_param").into());
        };
        if out.insert(*known, value).is_some() {
            return Err(refuse(StatusCode::BAD_REQUEST, "duplicate_param").into());
        }
    }
    Ok(out)
}

/// The camera of the path, known to the directory: `400` for a malformed id, `404` for an unknown
/// one, `500` when the directory fails.
async fn known_camera<D, C>(cameras: &CameraPorts<D, C>, id: &str) -> Result<CameraId, Refusal>
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
{
    let id = CameraId::new(id).map_err(|_| Refusal::from(plain(StatusCode::BAD_REQUEST)))?;
    match cameras.directory.get(&id).await {
        Ok(Some(camera)) => Ok(camera.id().clone()),
        Ok(None) => Err(plain(StatusCode::NOT_FOUND).into()),
        Err(_) => Err(plain(StatusCode::INTERNAL_SERVER_ERROR).into()),
    }
}

/// `to` clamped to now, then `from < to` and a span within the cap.
fn checked_range(
    from_ms: i64,
    to_ms: i64,
    now_ms: i64,
    limits: &ClipLimits,
) -> Result<ClipRange, Refusal> {
    let to_ms = to_ms.min(now_ms);
    if from_ms >= to_ms {
        return Err(refuse(StatusCode::BAD_REQUEST, "empty_range").into());
    }
    let span = i128::from(to_ms).saturating_sub(i128::from(from_ms));
    if span > i128::from(limits.max_span_secs()).saturating_mul(1000) {
        return Err(refuse(StatusCode::BAD_REQUEST, "span_too_long").into());
    }
    Ok(ClipRange { from_ms, to_ms })
}

/// A clip of a camera's recording, `from` to `to`, cut without re-encoding.
#[utoipa::path(
    get,
    path = "/api/v1/cameras/{id}/clip",
    params(
        ("id" = String, Path, description = "Camera id."),
        ("from" = String, Query, description = "RFC 3339 start of the range; encode `+` as `%2B`."),
        ("to" = String, Query, description = "RFC 3339 end of the range, clamped to now; after `from`, at most `clip.max_span_secs` (300 s) later."),
        ("download" = Option<String>, Query, description = "`1` adds `Content-Disposition: attachment`; `0` or absent does not.")
    ),
    responses(
        (status = 200, description = "A fragmented MP4 of whole fragments. `Wardenlens-Clip-Start-Ms` and `Wardenlens-Clip-End-Ms` give the UTC milliseconds of the first and last included fragment (a clip can start up to one GOP before `from` and end up to one GOP after `to`); `Wardenlens-Clip-Segment-Map` lists `<media_offset_ms>@<wall_ms>` per included segment; `Wardenlens-Clip-Truncated` (`codec_change`, `open_segment`, `max_segments`, `clock_step`) says why the clip is shorter than asked.", content_type = "video/mp4", body = Vec<u8>),
        (status = 400, description = "A malformed camera id, a missing or malformed time (`invalid_time`), `from` not before `to` (`empty_range`), a span over the cap (`span_too_long`), an unknown (`unknown_param`) or repeated (`duplicate_param`) key, a bad `download` (`invalid_download`) or a query over 256 bytes (`query_too_long`)", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "With a session: `password_change_required` (the session's user must change a generated password first), `origin_not_allowed` or `csrf_failed`", body = ErrorBody),
        (status = 404, description = "No such camera, or no recording in the range", body = ErrorBody),
        (status = 413, description = "The clip would be larger than `clip.max_bytes` (`clip_too_large`)", body = ErrorBody),
        (status = 422, description = "No fragment of the range starts with a sync sample (`no_sync_start`), too many fragments (`too_many_fragments`), a fragment too large to buffer (`fragment_too_large`) or a segment that cannot be read (`unprocessable_segment`)", body = ErrorBody),
        (status = 500, description = "A segment could not be read or the clip could not be built", body = ErrorBody),
        (status = 429, description = "The principal already holds its share of clips and recaps; `Retry-After: 5`", body = ErrorBody),
        (status = 503, description = "The archive is unavailable, the index did not answer in time, every clip the service allows is running (`Retry-After: 5`), the connection holds its share of media streams (`connection_busy`, `Retry-After: 5`), or the clip settings were never given to the router")
    )
)]
pub(crate) async fn get_clip<D, C, R, F>(
    State(ports): State<Arc<ClipPorts<D, C, R, F>>>,
    Path(id): Path<String>,
    uri: Uri,
    settings: Option<Extension<ClipSettings>>,
    Extension(caller): Extension<Caller>,
    conn: Conn,
) -> Response
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let Some(Extension(settings)) = settings else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE);
    };
    let camera = match known_camera(&ports.cameras, &id).await {
        Ok(c) => c,
        Err(r) => return r.answer(),
    };
    let params = match query_params(&uri, &["from", "to", "download"]) {
        Ok(p) => p,
        Err(r) => return r.answer(),
    };
    let time = |name: &str| {
        params
            .get(name)
            .and_then(|t| rfc3339::parse(t))
            .map(Timestamp::as_unix_millis)
            .ok_or_else(|| Refusal::from(refuse(StatusCode::BAD_REQUEST, "invalid_time")))
    };
    let download = match params.get("download").map(String::as_str) {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return refuse(StatusCode::BAD_REQUEST, "invalid_download"),
    };
    let (from_ms, to_ms) = match (time("from"), time("to")) {
        (Ok(f), Ok(t)) => (f, t),
        (Err(r), _) | (_, Err(r)) => return r.answer(),
    };
    let now_ms = settings.clock.now().as_unix_millis();
    let range = match checked_range(from_ms, to_ms, now_ms, &settings.limits) {
        Ok(r) => r,
        Err(r) => return r.answer(),
    };
    let admission = match ports
        .recordings
        .transfers
        .admit(Class::Clip, &conn, &caller)
    {
        Ok(admitted) => admitted,
        Err(refused) => return *refused,
    };
    let job = Job {
        camera,
        range,
        now_ms,
        download,
        capped: false,
        event_start_ms: None,
        limits: settings.limits,
    };
    match cut(&ports.recordings, admission, job).await {
        Ok(resp) => resp,
        Err(Refusal::NoData) => error_response(StatusCode::NOT_FOUND),
        Err(Refusal::Reply(r)) => *r,
    }
}

/// A clip of the camera's latest closed event, from 2 s before its start (at most 30 s).
#[utoipa::path(
    get,
    path = "/api/v1/cameras/{id}/recap",
    params(
        ("id" = String, Path, description = "Camera id."),
        ("kind" = Option<String>, Query, description = "Only events of this kind (an event kind name; `client_disconnect` is not one).")
    ),
    responses(
        (status = 200, description = "A fragmented MP4, as for the clip route; `Wardenlens-Clip-Truncated: max_secs` when the 30 s cap cut the end", content_type = "video/mp4", body = Vec<u8>),
        (status = 400, description = "A malformed camera id, an invalid `kind` (`invalid_kind`), a repeated (`duplicate_param`) or unknown (`unknown_param`) key or a query over 256 bytes (`query_too_long`)", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "With a session: `password_change_required` (the session's user must change a generated password first), `origin_not_allowed` or `csrf_failed`", body = ErrorBody),
        (status = 404, description = "No such camera (`not_found`), no eligible closed event in the last 600 s (`no_qualifying_event`), or no recording of it", body = ErrorBody),
        (status = 413, description = "The clip would be larger than `clip.max_bytes`", body = ErrorBody),
        (status = 422, description = "As for the clip route", body = ErrorBody),
        (status = 425, description = "The event is recent and no indexed segment covers it yet; `Retry-After: 5`", body = ErrorBody),
        (status = 500, description = "The events or a segment could not be read", body = ErrorBody),
        (status = 429, description = "As for the clip route; `Retry-After: 5`", body = ErrorBody),
        (status = 503, description = "As for the clip route (including `connection_busy`, `Retry-After: 5`), or no event listing was given to the router")
    )
)]
pub(crate) async fn get_recap<D, C, R, F>(
    State(ports): State<Arc<ClipPorts<D, C, R, F>>>,
    Path(id): Path<String>,
    uri: Uri,
    settings: Option<Extension<ClipSettings>>,
    Extension(caller): Extension<Caller>,
    conn: Conn,
) -> Response
where
    D: CameraDirectory + Send + Sync + 'static,
    C: CameraStatus + Send + Sync + 'static,
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let Some(Extension(settings)) = settings else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE);
    };
    let camera = match known_camera(&ports.cameras, &id).await {
        Ok(c) => c,
        Err(r) => return r.answer(),
    };
    let params = match query_params(&uri, &["kind"]) {
        Ok(p) => p,
        Err(r) => return r.answer(),
    };
    let kind = match params.get("kind") {
        None => None,
        // A pass-list of the catalogue spellings: an overlong value or one holding a control
        // character (`%00`) is simply not one of them.
        Some(v) => match parse_event_kind(v) {
            Ok(k) => Some(k),
            Err(_) => return refuse(StatusCode::BAD_REQUEST, "invalid_kind"),
        },
    };
    let Some(events) = settings.events.as_ref() else {
        return error_response(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now = settings.clock.now();
    let now_ms = now.as_unix_millis();
    let Ok(now_wall) = UnixMs::try_from(now) else {
        return error_response(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let since = UnixMs::new(
        now_ms.saturating_sub(i64::from(settings.limits.recap_window_secs()).saturating_mul(1000)),
    )
    .unwrap_or(UnixMs::MIN)
    .min(now_wall);
    let event = match events.latest(&camera, kind, since).await {
        Ok(Some(e)) => e,
        Ok(None) => return refuse(StatusCode::NOT_FOUND, "no_qualifying_event"),
        Err(_) => return error_response(StatusCode::INTERNAL_SERVER_ERROR),
    };
    // From the pre-roll to the event's end, the cap cutting the end (and never past the clip span).
    let from_ms = event.start_ms.saturating_sub(RECAP_PRE_ROLL_MS);
    let cap_secs = settings.limits.recap_cap_secs();
    let cap_to = from_ms.saturating_add(i64::from(cap_secs).saturating_mul(1000));
    let capped = event.end_ms > cap_to;
    // A recap has no range in its query, so a range that cannot be cut (an event ahead of the
    // clock, whose end is after now) is never the client's `400`: no indexed data covers it, which
    // is the `NoData` answer below (`425` inside the open-segment bound, else `404`).
    let Ok(range) = checked_range(from_ms, event.end_ms.min(cap_to), now_ms, &settings.limits)
    else {
        return recap_no_data(event.end_ms, now_ms);
    };
    let admission = match ports
        .recordings
        .transfers
        .admit(Class::Clip, &conn, &caller)
    {
        Ok(admitted) => admitted,
        Err(refused) => return *refused,
    };
    let job = Job {
        camera,
        range,
        now_ms,
        download: false,
        capped,
        event_start_ms: Some(event.start_ms),
        limits: settings.limits,
    };
    match cut(&ports.recordings, admission, job).await {
        Ok(resp) => resp,
        Err(Refusal::NoData) => recap_no_data(event.end_ms, now_ms),
        Err(Refusal::Reply(r)) => *r,
    }
}

/// No indexed data covers the event. The open segment is not indexed, so an event that ended within
/// [`OPEN_SEGMENT_BOUND_MS`] of now is "too early" (`425`, `Retry-After: 5`); an older one is `404`.
fn recap_no_data(end_ms: i64, now_ms: i64) -> Response {
    if end_ms > now_ms.saturating_sub(OPEN_SEGMENT_BOUND_MS) {
        (StatusCode::TOO_EARLY, [(RETRY_AFTER, "5")]).into_response()
    } else {
        error_response(StatusCode::NOT_FOUND)
    }
}

/// What one request asks `cut` for.
struct Job {
    camera: CameraId,
    range: ClipRange,
    now_ms: i64,
    download: bool,
    /// The range's end was cut by the recap cap.
    capped: bool,
    /// A recap: the event's start, for the pre-roll fallback.
    event_start_ms: Option<i64>,
    limits: ClipLimits,
}

/// The rows the index holds for the range, and whether it still had more when the bound was hit.
struct Listed {
    rows: Vec<IndexedSegment>,
    /// The index had more rows than were read ([`MAX_SEGMENT_ROWS`] or [`MAX_SEGMENT_PAGES`]).
    cut: bool,
}

/// Lists the segments overlapping the range, following the index's cursor until it has no more,
/// bounded by [`MAX_SEGMENT_ROWS`] rows and [`MAX_SEGMENT_PAGES`] pages. The planner, not this
/// function, decides how many of them the clip uses (a segment may contribute nothing), so a short
/// page never ends the listing: only the cursor does.
async fn list_segments<R: SegmentLister>(
    lister: &R,
    camera: &CameraId,
    range: ClipRange,
) -> Result<Listed, Refusal> {
    let mut rows: Vec<IndexedSegment> = Vec::new();
    let mut cursor = None;
    let mut cut = true;
    for _ in 0..MAX_SEGMENT_PAGES {
        let page = lister
            .list(
                camera,
                Timestamp::from_unix_millis(range.from_ms),
                Timestamp::from_unix_millis(range.to_ms),
                SEGMENT_PAGE,
                cursor.as_ref(),
            )
            .await
            .map_err(|e| match e {
                SegmentListError::Unavailable => Refusal::from(index_unavailable()),
                _ => Refusal::from(plain(StatusCode::INTERNAL_SERVER_ERROR)),
            })?;
        let more = page.next;
        let room = MAX_SEGMENT_ROWS.saturating_sub(rows.len());
        let over = page.items.len() > room;
        rows.extend(page.items.into_iter().take(room));
        if over {
            break;
        }
        match more {
            Some(next) if rows.len() < MAX_SEGMENT_ROWS => cursor = Some(next),
            Some(_) => break,
            None => {
                cut = false;
                break;
            }
        }
    }
    if rows.is_empty() {
        return Err(Refusal::NoData);
    }
    Ok(Listed { rows, cut })
}

/// A [`ByteSource`] over an open handle, measured once when it was opened.
struct HandleSource<'a, H> {
    handle: &'a mut H,
    len: u64,
}

impl<H: Read + Seek> ByteSource for HandleSource<'_, H> {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_exact_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), SourceError> {
        self.handle
            .seek(SeekFrom::Start(offset))
            .map_err(|_| SourceError)?;
        self.handle.read_exact(buf).map_err(|_| SourceError)
    }
}

/// Why the segments could not be opened and walked.
enum OpenFailure {
    Open(SegmentOpenError),
    Walk(Mp4BoxError),
    /// The tables read so far already hold more fragments than a clip may (`clip.max_fragments`).
    TooManyFragments,
}

/// The segments opened for a clip.
struct Opened<H> {
    /// One slot per table; only the segments the plan uses stay open.
    handles: Vec<Option<H>>,
    tables: Vec<SegmentFragments>,
    /// The probe segment, the first one after the 32nd the clip uses, could not be opened or
    /// walked: the clip is cut at the cap (`max_segments`) as it would have been had it been
    /// readable.
    probe_failed: bool,
}

/// Opens segments in listing order, planning after each, until the plan is cut (a codec change,
/// a clock step or the segment cap) or the rows end.
///
/// The cap counts the segments the clip **uses** (ADR 0008 section 10), not listing positions: a
/// segment the plan skips (no overlap, or only a non-sync fragment) does not count, and its handle
/// is closed at once (while no segment is used yet, every handle is: none can be used by a clip that
/// starts later; the caller closes any other the final plan does not use). The probe is the first segment after the 32nd used one. Only the probe may
/// fail to open or walk without failing the request (`probe_failed`); any other segment that cannot
/// be read fails it with the mapping of the first one: the listing carries no codec identity, so an
/// unreadable segment cannot be known to be one the clip would not use, and cutting there would need
/// a `Wardenlens-Clip-Truncated` reason that is not true (the list is closed). Blocking.
///
/// A recap (`replan_possible`) may plan again from the event's own start if the pre-roll ends at a
/// codec change, and that plan can use segments the first one skipped: it keeps every handle and
/// reads on past a change (its range is at most 30 s, so that is a few segments).
///
/// The running count of table entries is bounded too: once the tables before the one just read hold
/// more than `clip.max_fragments` entries the request is refused, so a range of many small
/// fragments cannot pin an unbounded amount of table memory.
fn open_tables<F: SegmentFiles>(
    files: &F,
    segments: &[IndexedSegment],
    range: ClipRange,
    limits: &ClipLimits,
    replan_possible: bool,
) -> Result<Opened<F::Handle>, OpenFailure> {
    let mut opened = Opened {
        handles: Vec::with_capacity(segments.len()),
        tables: Vec::with_capacity(segments.len()),
        probe_failed: false,
    };
    let max_entries = usize::try_from(limits.max_fragments()).unwrap_or(usize::MAX);
    let mut entries = 0usize;
    // Segments the last successful plan uses: 32 means the next one is the probe.
    let mut used = 0usize;
    for seg in segments {
        let (handle, table) = match open_one(files, seg, range.to_ms) {
            Ok(v) => v,
            Err(_) if used >= MAX_CLIP_SEGMENTS => {
                opened.probe_failed = true;
                break;
            }
            Err(e) => return Err(e),
        };
        if entries > max_entries {
            return Err(OpenFailure::TooManyFragments);
        }
        entries = entries.saturating_add(table.fragments.len());
        opened.handles.push(Some(handle));
        opened.tables.push(SegmentFragments {
            started_at_ms: seg.record.started_at_ms.as_i64(),
            table,
        });
        // An error here (no sync start yet, say) is not final: a later segment may start the clip.
        // The caller plans again over everything and reports the real error.
        let plan = match plan_clip(&opened.tables, range, limits) {
            Ok(plan) => plan,
            Err(e) => {
                used = 0;
                // No segment so far overlaps the range, or only non-sync fragments do: none of
                // them can be used by a clip that starts later, so none stays open.
                if !replan_possible && matches!(e, ClipError::NoFragments | ClipError::NoSyncStart)
                {
                    opened.handles.iter_mut().for_each(|slot| *slot = None);
                }
                continue;
            }
        };
        used = plan.segment_map().len();
        if !replan_possible && plan.truncated().is_some() {
            break;
        }
    }
    Ok(opened)
}

/// One segment's handle and fragment table.
fn open_one<F: SegmentFiles>(
    files: &F,
    seg: &IndexedSegment,
    to_ms: i64,
) -> Result<(F::Handle, FragmentTable), OpenFailure> {
    let opened = files.open_segment(seg.id).map_err(OpenFailure::Open)?;
    let len = opened.len();
    let mut handle = opened.into_handle();
    let started_at_ms = seg.record.started_at_ms.as_i64();
    // The walk stops at the first fragment that starts at or after `to` (90 kHz: 90 ticks per
    // millisecond; a later effective start only moves fragments later, never earlier).
    let stop = u64::try_from(to_ms.saturating_sub(started_at_ms).max(0))
        .unwrap_or(0)
        .saturating_mul(90);
    let table = fragment_table(
        &mut HandleSource {
            handle: &mut handle,
            len,
        },
        Some(stop),
    )
    .map_err(OpenFailure::Walk)?;
    Ok((handle, table))
}

/// The answer for a planner refusal.
pub(crate) fn plan_refusal(e: &ClipError) -> Refusal {
    match e {
        ClipError::NoSegments | ClipError::NoFragments => Refusal::NoData,
        ClipError::EmptyRange { .. } => refuse(StatusCode::BAD_REQUEST, "empty_range").into(),
        ClipError::SpanTooLong { .. } => refuse(StatusCode::BAD_REQUEST, "span_too_long").into(),
        ClipError::NoSyncStart => refuse(StatusCode::UNPROCESSABLE_ENTITY, "no_sync_start").into(),
        ClipError::TooManyFragments { .. } => {
            refuse(StatusCode::UNPROCESSABLE_ENTITY, "too_many_fragments").into()
        }
        ClipError::TooLarge { .. } => {
            refuse(StatusCode::PAYLOAD_TOO_LARGE, "clip_too_large").into()
        }
        ClipError::TfdtBackwards { .. }
        | ClipError::OutOfOrder { .. }
        | ClipError::BadTimescale { .. }
        | ClipError::DurationTooLarge
        | ClipError::BadInit(_) => {
            refuse(StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment").into()
        }
        // `MissingSegment` and `Changed` cannot come from planning; the type is non-exhaustive.
        _ => plain(StatusCode::INTERNAL_SERVER_ERROR).into(),
    }
}

fn truncation_name(t: Truncation) -> &'static str {
    match t {
        Truncation::CodecChange => "codec_change",
        Truncation::MaxSegments => "max_segments",
        Truncation::ClockStep => "clock_step",
        // `Truncation` is non-exhaustive: a reason added later is reported as `other`.
        _ => "other",
    }
}

/// The plan for the request: the range as asked, or for a recap one that covers the event.
fn choose_plan(tables: &[SegmentFragments], job: &Job) -> Result<ClipPlan, Refusal> {
    let mut plan = plan_clip(tables, job.range, &job.limits).map_err(|e| plan_refusal(&e))?;
    // A pre-roll in an earlier codec configuration ends the clip at the change, before the event
    // even starts: plan again from the event's own start (ADR 0008 section 10, recap). A change
    // after the event's start keeps the pre-roll (the event's own codec) and ends there. A failure
    // of the second plan is the answer (the event's own segment is not there).
    if let Some(start) = job.event_start_ms
        && plan.truncated() == Some(Truncation::CodecChange)
        && plan.end_ms() <= start
    {
        // The event starts at or after the end of the (clamped) range: nothing of it is indexed.
        if start >= job.range.to_ms {
            return Err(Refusal::NoData);
        }
        plan = plan_clip(
            tables,
            ClipRange {
                from_ms: start,
                to_ms: job.range.to_ms,
            },
            &job.limits,
        )
        .map_err(|e| plan_refusal(&e))?;
    }
    // A recap must cover the event's start; a clip that ends before it holds only the pre-roll
    // (the event itself is in the open segment, not indexed yet): "no data" (ADR 0008 section 10).
    if job
        .event_start_ms
        .is_some_and(|start| plan.end_ms() <= start)
    {
        return Err(Refusal::NoData);
    }
    Ok(plan)
}

/// Plans, then answers with the headers and a body fed by a pump task.
async fn cut<R, F>(
    ports: &Arc<RecordingPorts<R, F>>,
    admission: Admission,
    job: Job,
) -> Result<Response, Refusal>
where
    R: SegmentLister + Send + Sync + 'static,
    F: SegmentFiles + Send + Sync + 'static,
    F::Handle: 'static,
{
    let Listed {
        rows: segments,
        cut: listing_cut,
    } = list_segments(&ports.lister, &job.camera, job.range).await?;
    // The slot moves into the blocking work, as in the download: a blocked open keeps counting
    // against the cap even when the client has gone, and it is released when the work ends.
    let Admission { slot, media, seed } = admission;
    let files = Arc::clone(&ports.files);
    let (range, limits, replan) = (job.range, job.limits, job.event_start_ms.is_some());
    let opened = tokio::task::spawn_blocking(move || {
        let opened = open_tables(&*files, &segments, range, &limits, replan);
        (slot, opened)
    })
    .await
    .map_err(|_| Refusal::from(plain(StatusCode::INTERNAL_SERVER_ERROR)))?;
    let (slot, opened) = opened;
    let Opened {
        handles,
        tables,
        probe_failed,
    } = match opened {
        Ok(v) => v,
        Err(OpenFailure::Open(e)) => return Err(Refusal::from(open_error_response(e))),
        Err(OpenFailure::Walk(Mp4BoxError::Source(_))) => {
            return Err(Refusal::from(plain(StatusCode::INTERNAL_SERVER_ERROR)));
        }
        Err(OpenFailure::Walk(_)) => {
            return Err(refuse(StatusCode::UNPROCESSABLE_ENTITY, "unprocessable_segment").into());
        }
        Err(OpenFailure::TooManyFragments) => {
            return Err(refuse(StatusCode::UNPROCESSABLE_ENTITY, "too_many_fragments").into());
        }
    };
    let plan = choose_plan(&tables, &job)?;
    if plan
        .copies()
        .iter()
        .any(|c| c.entry.total_len().map_or(true, |n| n > MAX_FRAGMENT_BYTES))
    {
        return Err(refuse(StatusCode::UNPROCESSABLE_ENTITY, "fragment_too_large").into());
    }
    // The clip stops at the segment cap, or the index had more rows than were read: both are
    // `max_segments`, never a silently short clip.
    let stopped = (probe_failed || listing_cut).then_some("max_segments");
    let truncated = plan
        .truncated()
        .map(truncation_name)
        .or(stopped)
        .or_else(|| {
            // Shorter than asked: the data ends in the open segment (recent) or is missing (old,
            // no header). Not shorter and the recap cap cut the end: `max_secs`, and only then.
            let short = plan.end_ms() < job.range.to_ms;
            if short {
                (job.range.to_ms > job.now_ms.saturating_sub(OPEN_SEGMENT_BOUND_MS))
                    .then_some("open_segment")
            } else {
                job.capped.then_some("max_secs")
            }
        });
    let resp = respond(&plan, job.download, truncated)
        .ok_or_else(|| Refusal::from(plain(StatusCode::INTERNAL_SERVER_ERROR)))?;
    // Only the segments the plan uses stay open.
    let used =
        |i: usize| plan.header().segment == i || plan.copies().iter().any(|c| c.segment == i);
    let handles: Vec<Option<F::Handle>> = handles
        .into_iter()
        .enumerate()
        .map(|(i, h)| h.filter(|_| used(i)))
        .collect();
    let (tx, rx) = mpsc::channel(1);
    let remaining = plan.output_len();
    let (flow, lease) = seed.start(slot, media, tx, ports.idle, remaining);
    tokio::spawn(clip_pump(handles, plan, flow));
    let mut resp = resp;
    *resp.body_mut() = Body::new(PumpBody::new(rx, remaining, lease));
    Ok(resp)
}

/// The response head: status, `Content-Length` from the plan and the clip headers. The body is
/// set by the caller once the pump is spawned.
fn respond(plan: &ClipPlan, download: bool, truncated: Option<&'static str>) -> Option<Response> {
    let mut resp = Response::new(Body::empty());
    let h = resp.headers_mut();
    h.insert(CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    h.insert(
        CONTENT_LENGTH,
        HeaderValue::from_str(&plan.output_len().to_string()).ok()?,
    );
    h.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    h.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    if download {
        h.insert(
            CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename=\"clip.mp4\""),
        );
    }
    h.insert(
        "wardenlens-clip-start-ms",
        HeaderValue::from_str(&plan.start_ms().to_string()).ok()?,
    );
    h.insert(
        "wardenlens-clip-end-ms",
        HeaderValue::from_str(&plan.end_ms().to_string()).ok()?,
    );
    h.insert(
        "wardenlens-clip-segment-map",
        HeaderValue::from_str(&segment_map(plan)).ok()?,
    );
    if let Some(t) = truncated {
        h.insert("wardenlens-clip-truncated", HeaderValue::from_static(t));
    }
    Some(resp)
}

/// `<media_offset_ms>@<wall_ms>` per included segment, comma separated. The plan holds at most
/// [`MAX_CLIP_SEGMENTS`] (32) entries of at most 8 + 1 + 19 digits and a comma, under the 1 KiB
/// the ADR allows; a test pins that.
fn segment_map(plan: &ClipPlan) -> String {
    let items: Vec<String> = plan
        .segment_map()
        .iter()
        .map(|e| format!("{}@{}", e.media_offset_ms, e.wall_ms))
        .collect();
    items.join(",")
}

/// Reads `len` bytes at `offset`, then `fix`es them. `None` on a short read or a refused fix.
fn read_piece<H: Read + Seek>(
    handle: &mut H,
    offset: u64,
    len: usize,
    fix: impl FnOnce(&mut [u8]) -> bool,
) -> Option<Vec<u8>> {
    handle.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    // `read_exact` retries `Interrupted` and fails on a short file.
    handle.read_exact(&mut buf).ok()?;
    fix(&mut buf).then_some(buf)
}

/// Takes handle `segment` to the blocking pool, reads and fixes one piece, and puts it back.
async fn next_piece<H>(
    handles: &mut [Option<H>],
    segment: usize,
    offset: u64,
    len: u64,
    fix: impl FnOnce(&mut [u8]) -> bool + Send + 'static,
) -> Option<Vec<u8>>
where
    H: Read + Seek + Send + 'static,
{
    let slot = handles.get_mut(segment)?;
    let mut handle = slot.take()?;
    let len = usize::try_from(len).ok()?;
    let (handle, piece) = tokio::task::spawn_blocking(move || {
        let piece = read_piece(&mut handle, offset, len, fix);
        (handle, piece)
    })
    .await
    .ok()?;
    *slot = Some(handle);
    piece
}

/// Sends `bytes` in chunks of at most [`CHUNK_BYTES`] through `flow`; false when the outflow ended
/// the pump (the client is gone, the credential was revoked, a chunk stalled or the reader is
/// below the floor).
async fn send_chunks(flow: &mut Outflow, bytes: Vec<u8>) -> bool {
    let mut rest = Bytes::from(bytes);
    while !rest.is_empty() {
        let chunk = rest.split_to(rest.len().min(CHUNK_BYTES));
        if !flow.send(chunk).await {
            return false;
        }
    }
    true
}

/// Feeds the body: the patched init segment, then each planned fragment, verified and rewritten,
/// one at a time. Ends, dropping the handles and the slot, when everything is sent, the client
/// goes away, the outflow ends it (see [`Outflow::send`]), or a piece no longer matches the plan.
/// The body notices the early end by its byte count.
async fn clip_pump<H>(handles: Vec<Option<H>>, plan: ClipPlan, mut flow: Outflow)
where
    H: Read + Seek + Send + 'static,
{
    send_clip(handles, &plan, &mut flow).await;
    // Whatever ended the sending, the slot lasts until the body is gone (see `Outflow::finish`).
    flow.finish().await;
}

async fn send_clip<H>(mut handles: Vec<Option<H>>, plan: &ClipPlan, flow: &mut Outflow)
where
    H: Read + Seek + Send + 'static,
{
    let head = *plan.header();
    let ticks = head.total_ticks;
    let Some(init) = next_piece(&mut handles, head.segment, 0, head.init_len, move |b| {
        patch_init_duration(b, ticks).is_ok()
    })
    .await
    else {
        return;
    };
    if !send_chunks(flow, init).await {
        return;
    }
    for step in plan.copies() {
        let step = *step;
        let Ok(len) = step.entry.total_len() else {
            return;
        };
        let Some(piece) = next_piece(
            &mut handles,
            step.segment,
            step.entry.offset,
            len,
            move |b| rewrite_fragment(&step, b).is_ok(),
        )
        .await
        else {
            return;
        };
        if !send_chunks(flow, piece).await {
            return;
        }
    }
}
