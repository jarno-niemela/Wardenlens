//! The event list `GET /api/v1/events` (ADR 0007 sections 8 and 12) and the events port the event
//! socket shares with it.
//!
//! # Query
//!
//! `camera`, `kind` (one catalogue event kind), `from` and `to` (RFC 3339; `from > to` is `400`),
//! `limit` (default 100; 0 or more than 1,000 is `400`, never clamped), `show` (which verdicts) and
//! `cursor` (opaque, at most 256 bytes). Every field is text, so a bad value is a `400` of ours and not a framework
//! rejection; an unknown parameter is ignored and a repeated one is a `400`. A `+` in an RFC 3339
//! offset must be sent as `%2B`.
//!
//! **`kind` requires `from` and `to` no more than [`MAX_KIND_SPAN`] apart** (`400` otherwise;
//! ticket #313, the #427 adversary item): the store filters on the kind after it has walked the
//! time range, so a kind over an open or very wide range would walk most of the index under the
//! shared lock (304 ms at 1M rows for a kind that never matches), and `from` alone bounds nothing
//! (any `from` back to the floor of time is accepted). Both bounds, and a span of at most seven
//! days, bound the walk to the rows that start inside the span. Without `kind` the camera and range
//! indexes bound the scan as before. Every refusal comes before the lister is called.
//!
//! `from` and `to` are read to whole milliseconds, a finer fraction rounding **up** to the next
//! millisecond (`.0005` is `.001`): `to` is exclusive for an event's start and `from` inclusive for
//! its end, so rounding up never drops an event that starts inside the last millisecond before
//! `to`, and never lists one that ended in the millisecond before `from`.
//!
//! **`show`** (ADR 0017 section 8) is `shown`, `filtered` or `all`, spelt exactly so. Without it the
//! list is `shown`: every event but the false alarms, so an event nobody judged, or that is still
//! being judged, is in it. The cursor carries the choice, so the next page must ask for the same one.
//!
//! # The port
//!
//! The events port arrives after the router is built, like the clips' (`with_clips`): one
//! [`EventSettings`] given to the finished router with [`with_events`] carries an object-safe view
//! of an `EventLister + EventSubscribe`. Without it the list answers `503` and the event socket
//! carries `camera_health` and `storage_alert` only.
//!
//! Payloads carry ids, kinds, source names and times only: never camera-sent text.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::extract::{Extension, Query};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, SchemaType, Type};
use utoipa::openapi::{RefOr, Schema};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventFeed, EventFilter, EventLimit, EventListError, EventLister,
    EventPage, EventShow, EventSource, EventSubscribe, FeedError, FilterReason, Transition,
    parse_event_kind,
};
use wardenlens_core::time::{Timestamp, UnixMs};

use crate::error::ErrorBody;
use crate::event_verdict::ReviewPort;
use crate::rfc3339;

/// The widest `to - from` a `kind` filter accepts: seven days, in milliseconds. The store reads
/// the time range first and filters the kind per row, so this bounds what a never-matching kind can
/// make it read (ADR 0007, #587).
pub(crate) const MAX_KIND_SPAN: i64 = 7 * 24 * 60 * 60 * 1000;

/// The event kinds an event carries, as the schema and `events-ws.schema.json` name them.
const KIND_NAMES: [&str; 8] = [
    "motion",
    "person",
    "vehicle",
    "animal",
    "intrusion",
    "line_cross",
    "tamper",
    "smart_event",
];
/// The channels an event carries.
const SOURCE_NAMES: [&str; 4] = ["onvif", "baichuan", "cgi", "analysis"];
/// The reasons a closed event carries.
const END_REASON_NAMES: [&str; 5] = [
    "stopped",
    "max_duration",
    "source_lost",
    "restart",
    "abandoned",
];
/// The verdicts an event carries (ADR 0017 section 6).
const VERDICT_NAMES: [&str; 4] = ["none", "pending", "real", "filtered"];
/// The reasons a filtered event carries.
const FILTER_REASON_NAMES: [&str; 4] = ["usual_motion", "streak", "light_change", "not_watched"];

fn kind_schema() -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .description(Some(
            "The event kind: a catalogue name such as `person` or `motion`.",
        ))
        .enum_values(Some(KIND_NAMES))
        .into()
}

fn sources_schema() -> RefOr<Schema> {
    ArrayBuilder::new()
        .description(Some(
            "The channels that were active at any time in the event.",
        ))
        .min_items(Some(1))
        .max_items(Some(SOURCE_NAMES.len()))
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .enum_values(Some(SOURCE_NAMES)),
        )
        .into()
}

fn end_reason_schema() -> RefOr<Schema> {
    let mut values: Vec<Option<&str>> = vec![None];
    values.extend(END_REASON_NAMES.map(Some));
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::String, Type::Null]))
        .description(Some("Why it ended; `null` while open."))
        .enum_values(Some(values))
        .into()
}

fn verdict_schema() -> RefOr<Schema> {
    ObjectBuilder::new()
        .schema_type(Type::String)
        .description(Some(
            "What the video analysis, or a user, thinks of the event: `none` (not judged, or in doubt), `pending` (being judged), `real` or `filtered` (a false alarm). It can change, also after the event has closed.",
        ))
        .enum_values(Some(VERDICT_NAMES))
        .into()
}

fn filter_reason_schema() -> RefOr<Schema> {
    let mut values: Vec<Option<&str>> = vec![None];
    values.extend(FILTER_REASON_NAMES.map(Some));
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::String, Type::Null]))
        .description(Some(
            "Why it is a false alarm; `null` unless `verdict` is `filtered`.",
        ))
        .enum_values(Some(values))
        .into()
}

/// A boxed future, so the port is object safe.
type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One event, as REST and the event socket both send it (ADR 0007 section 9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct EventDto {
    /// The event id.
    pub(crate) id: u64,
    /// The camera id.
    pub(crate) camera: String,
    /// The event kind: a catalogue name such as `person` or `motion`.
    #[schema(schema_with = kind_schema)]
    pub(crate) kind: &'static str,
    /// The channels that were active at any time in the event.
    #[schema(schema_with = sources_schema)]
    pub(crate) sources: Vec<&'static str>,
    /// Start, in UTC Unix milliseconds.
    pub(crate) started_at: i64,
    /// End, in UTC Unix milliseconds; `null` while the event is open.
    #[schema(required = true)]
    pub(crate) ended_at: Option<i64>,
    /// Why it ended: `stopped`, `max_duration`, `source_lost`, `restart` or `abandoned`; `null`
    /// while open.
    #[schema(schema_with = end_reason_schema, required = true)]
    pub(crate) end_reason: Option<&'static str>,
    /// True when `ended_at` is not the end of the activity (any reason but `stopped`).
    pub(crate) truncated: bool,
    /// What the video analysis, or a user, thinks of the event: `none` (not judged, or in doubt),
    /// `pending`, `real` or `filtered`. A client that does not know the field shows the event.
    #[schema(schema_with = verdict_schema)]
    pub(crate) verdict: &'static str,
    /// Why it is a false alarm; `null` unless `verdict` is `filtered`.
    #[schema(schema_with = filter_reason_schema, required = true)]
    pub(crate) filter_reason: Option<&'static str>,
}

impl EventDto {
    pub(crate) fn from_event(e: &Event) -> Self {
        Self {
            id: e.id().get(),
            camera: e.camera().as_str().to_owned(),
            kind: e.kind().as_str(),
            sources: e.sources().iter().map(EventSource::as_str).collect(),
            started_at: e.started_at().as_i64(),
            ended_at: e.ended_at().map(UnixMs::as_i64),
            end_reason: e.end_reason().map(EndReason::as_str),
            truncated: e.truncated(),
            verdict: e.verdict().as_str(),
            filter_reason: e.verdict().filter_reason().map(FilterReason::as_str),
        }
    }
}

/// One page of events.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct EventList {
    /// Newest first: `started_at` descending, then id descending.
    events: Vec<EventDto>,
    /// Pass it back as `cursor` for the next page; `null` on the last page.
    #[schema(required = true)]
    next_cursor: Option<String>,
}

/// A live feed behind a box: the object-safe form of [`EventFeed`].
pub(crate) trait DynFeed: Send {
    fn recv(&mut self) -> Fut<'_, Result<Transition, FeedError>>;
}

impl<F: EventFeed + Send> DynFeed for F {
    fn recv(&mut self) -> Fut<'_, Result<Transition, FeedError>> {
        Box::pin(EventFeed::recv(self))
    }
}

/// A subscription: the open events as of `seq` and the feed after it.
pub(crate) struct Joined {
    pub(crate) seq: u64,
    pub(crate) open: Arc<[Arc<Event>]>,
    pub(crate) feed: Box<dyn DynFeed>,
}

/// The object-safe view of the lister and the subscribe port.
pub(crate) trait EventPort: Send + Sync {
    fn list<'a>(
        &'a self,
        filter: &'a EventFilter,
        limit: EventLimit,
        cursor: Option<&'a EventCursor>,
    ) -> Fut<'a, Result<EventPage, EventListError>>;

    fn subscribe(&self) -> Joined;
}

impl<E> EventPort for E
where
    E: EventLister + EventSubscribe + Send + Sync,
    E::Feed: 'static,
{
    fn list<'a>(
        &'a self,
        filter: &'a EventFilter,
        limit: EventLimit,
        cursor: Option<&'a EventCursor>,
    ) -> Fut<'a, Result<EventPage, EventListError>> {
        Box::pin(EventLister::list(self, filter, limit, cursor))
    }

    fn subscribe(&self) -> Joined {
        let s = EventSubscribe::subscribe(self);
        Joined {
            seq: s.seq,
            open: s.open,
            feed: Box::new(s.feed),
        }
    }
}

/// What the events routes read: the lister and the live feed. Give it to a finished router with
/// [`with_events`].
#[derive(Clone)]
pub struct EventSettings {
    pub(crate) port: Arc<dyn EventPort>,
    /// Changes the verdict of an event (`event_verdict`).
    pub(crate) review: Option<Arc<dyn ReviewPort>>,
}

impl EventSettings {
    /// The event service's ports: the store's lister and the engine's subscription.
    #[must_use]
    pub fn new<E>(events: E) -> Self
    where
        E: EventLister + EventSubscribe + Send + Sync + 'static,
        E::Feed: 'static,
    {
        Self {
            port: Arc::new(events),
            review: None,
        }
    }
}

impl std::fmt::Debug for EventSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventSettings").finish_non_exhaustive()
    }
}

/// Gives `router` the events port. Call it once, on the finished router; a router that never gets
/// it answers `503` to the list and sends no event on the socket.
pub fn with_events(router: Router, settings: EventSettings) -> Router {
    router.layer(Extension(settings))
}

/// Query of the list. Every field is text; see the module documentation.
#[derive(Debug, Deserialize)]
pub(crate) struct ListQuery {
    camera: Option<String>,
    kind: Option<String>,
    from: Option<String>,
    to: Option<String>,
    limit: Option<String>,
    show: Option<String>,
    cursor: Option<String>,
}

/// A validated query.
struct Parsed {
    filter: EventFilter,
    limit: EventLimit,
    cursor: Option<EventCursor>,
}

fn time(text: Option<&str>) -> Result<Option<UnixMs>, ()> {
    match text {
        None => Ok(None),
        Some(t) => {
            let ts: Timestamp = rfc3339::parse_ceil(t).ok_or(())?;
            UnixMs::try_from(ts).map(Some).map_err(|_| ())
        }
    }
}

/// `limit` as text: digits only, then [`EventLimit`] judges the range.
fn limit(text: Option<&str>) -> Result<EventLimit, ()> {
    let Some(text) = text else {
        return Ok(EventLimit::default());
    };
    if text.is_empty() || text.len() > 6 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(());
    }
    let n: usize = text.parse().map_err(|_| ())?;
    EventLimit::new(n).map_err(|_| ())
}

/// `show` as text: one of its three names, and `shown` when it is absent.
fn show(text: Option<&str>) -> Result<EventShow, ()> {
    match text {
        None | Some("shown") => Ok(EventShow::Shown),
        Some("filtered") => Ok(EventShow::Filtered),
        Some("all") => Ok(EventShow::All),
        Some(_) => Err(()),
    }
}

fn parse(q: ListQuery) -> Result<Parsed, ()> {
    let camera = match q.camera.as_deref() {
        Some(c) => Some(CameraId::new(c).map_err(|_| ())?),
        None => None,
    };
    let kinds = match q.kind.as_deref() {
        Some(k) => vec![parse_event_kind(k).map_err(|_| ())?],
        None => Vec::new(),
    };
    let from = time(q.from.as_deref())?;
    let to = time(q.to.as_deref())?;
    // The bound on the scan: a kind needs both ends, no more than `MAX_KIND_SPAN` apart. An
    // inverted range is the filter's refusal below.
    if !kinds.is_empty() {
        let (Some(f), Some(t)) = (from, to) else {
            return Err(());
        };
        if t.as_i64().saturating_sub(f.as_i64()) > MAX_KIND_SPAN {
            return Err(());
        }
    }
    let filter = EventFilter::new(camera, &kinds, from, to)
        .map_err(|_| ())?
        .with_show(show(q.show.as_deref())?);
    let cursor = match q.cursor {
        Some(c) if c.is_empty() => return Err(()),
        Some(c) => Some(EventCursor::from_token(c).map_err(|_| ())?),
        None => None,
    };
    Ok(Parsed {
        filter,
        limit: limit(q.limit.as_deref())?,
        cursor,
    })
}

/// Lists events, newest first, optionally of one camera or kind and within a time range.
#[utoipa::path(
    get,
    path = "/api/v1/events",
    params(
        ("camera" = Option<String>, Query, description = "Camera id."),
        ("kind" = Option<String>, Query, description = "One event kind (`motion`, `person`, `vehicle`, `animal`, `intrusion`, `line_cross`, `tamper`, `smart_event`). Requires both `from` and `to`, at most 7 days (604800000 ms) apart: a kind with no bound on either side, or a wider range, is 400."),
        ("from" = Option<String>, Query, description = "RFC 3339 start of the range; events that end at or after it, or are still open, are listed. A fraction finer than a millisecond rounds up to the next whole millisecond. Encode `+` as `%2B`."),
        ("to" = Option<String>, Query, description = "RFC 3339 end of the range (exclusive for an event's start); not before `from`. A fraction finer than a millisecond rounds up to the next whole millisecond."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 1000, default 100; anything else is 400."),
        ("show" = Option<String>, Query, description = "Which verdicts: `shown` (the default: every event but the filtered ones), `filtered` or `all`; anything else is 400."),
        ("cursor" = Option<String>, Query, description = "Opaque cursor from a previous page; bound to the other parameters that page was listed with.")
    ),
    responses(
        (status = 200, description = "A page of events, newest first", body = EventList),
        (status = 400, description = "A malformed or inconsistent parameter", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
        (status = 403, description = "With a session: `password_change_required` (the session's user must change a generated password first), `origin_not_allowed` or `csrf_failed`", body = ErrorBody),
        (status = 500, description = "The listing failed", body = ErrorBody),
        (status = 503, description = "The service has no event source yet, or the credential lookup did not answer in time; `Retry-After: 5` for the latter", body = ErrorBody)
    )
)]
pub(crate) async fn list_events(
    settings: Option<Extension<EventSettings>>,
    Query(q): Query<ListQuery>,
) -> Response {
    let Ok(parsed) = parse(q) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // After the validation, so a bad request is `400` whether or not the port is there.
    let Some(Extension(settings)) = settings else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    match settings
        .port
        .list(&parsed.filter, parsed.limit, parsed.cursor.as_ref())
        .await
    {
        Ok(page) => Json(EventList {
            events: page.items.iter().map(EventDto::from_event).collect(),
            next_cursor: page.next.map(|c| c.as_token().to_owned()),
        })
        .into_response(),
        Err(EventListError::InvalidCursor) => StatusCode::BAD_REQUEST.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
