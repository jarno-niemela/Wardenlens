//! The event list `GET /api/v1/events` (ADR 0007 sections 8 and 12) and the events port the event
//! socket shares with it.
//!
//! # Query
//!
//! `camera`, `kind` (one catalogue event kind), `from` and `to` (RFC 3339; `from > to` is `400`),
//! `limit` (default 100; 0 or more than 1,000 is `400`, never clamped) and `cursor` (opaque, at most
//! 256 bytes). Every field is text, so a bad value is a `400` of ours and not a framework
//! rejection; an unknown parameter is ignored and a repeated one is a `400`. A `+` in an RFC 3339
//! offset must be sent as `%2B`.
//!
//! **`kind` requires `from`** (`400` otherwise; ticket #313, the #427 adversary item): the store
//! filters on the kind after it has walked the time range, so a kind with no lower bound would walk
//! the whole index under the shared lock (304 ms at 1M rows for a kind that never matches). Without
//! `kind` the camera and range indexes bound the scan as before. The refusal comes before the
//! lister is called.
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
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventFeed, EventFilter, EventLimit, EventListError, EventLister,
    EventPage, EventSource, EventSubscribe, FeedError, Transition, parse_event_kind,
};
use wardenlens_core::time::{Timestamp, UnixMs};

use crate::error::ErrorBody;
use crate::rfc3339;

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
    pub(crate) kind: &'static str,
    /// The channels that were active at any time in the event.
    pub(crate) sources: Vec<&'static str>,
    /// Start, in UTC Unix milliseconds.
    pub(crate) started_at: i64,
    /// End, in UTC Unix milliseconds; `null` while the event is open.
    pub(crate) ended_at: Option<i64>,
    /// Why it ended: `stopped`, `max_duration`, `source_lost`, `restart` or `abandoned`; `null`
    /// while open.
    pub(crate) end_reason: Option<&'static str>,
    /// True when `ended_at` is not the end of the activity (any reason but `stopped`).
    pub(crate) truncated: bool,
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
        }
    }
}

/// One page of events.
#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct EventList {
    /// Newest first: `started_at` descending, then id descending.
    events: Vec<EventDto>,
    /// Pass it back as `cursor` for the next page; `null` on the last page.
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
            let ts: Timestamp = rfc3339::parse(t).ok_or(())?;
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
    // The bound on the scan: a kind needs a lower bound in time.
    if !kinds.is_empty() && from.is_none() {
        return Err(());
    }
    let filter = EventFilter::new(camera, &kinds, from, to).map_err(|_| ())?;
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
        ("kind" = Option<String>, Query, description = "One event kind (`motion`, `person`, `vehicle`, `animal`, `intrusion`, `line_cross`, `tamper`, `smart_event`). Requires `from`: a kind without a lower bound in time is 400."),
        ("from" = Option<String>, Query, description = "RFC 3339 start of the range; events that end at or after it, or are still open, are listed. Encode `+` as `%2B`."),
        ("to" = Option<String>, Query, description = "RFC 3339 end of the range (exclusive for an event's start); not before `from`."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 1000, default 100; anything else is 400."),
        ("cursor" = Option<String>, Query, description = "Opaque cursor from a previous page; bound to the other parameters that page was listed with.")
    ),
    responses(
        (status = 200, description = "A page of events, newest first", body = EventList),
        (status = 400, description = "A malformed or inconsistent parameter", body = ErrorBody),
        (status = 401, description = "Missing or invalid credential", body = ErrorBody),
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
