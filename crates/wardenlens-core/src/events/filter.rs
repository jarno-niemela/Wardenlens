//! The validated event list query (ADR 0007 section 8 "List query", section 12).
//!
//! Everything a client can get wrong is refused here, once, so an [`EventLister`](super::EventLister)
//! receives a filter, a limit and a cursor it need not re-check (TYPE-2).

use crate::camera::CameraId;
use crate::catalogue::EventKind;
use crate::time::UnixMs;

use super::Verdict;
use super::model::Event;

/// Largest page, in events (ADR 0007 section 12: more than 1,000 is refused, never clamped).
pub const MAX_EVENT_LIMIT: usize = 1000;

/// Page size when the client gives none (ADR 0007 section 12).
pub const DEFAULT_EVENT_LIMIT: usize = 100;

/// Longest cursor token, in bytes (ADR 0007 section 8).
pub const MAX_CURSOR_BYTES: usize = 256;

/// Why a filter, limit, kind name or cursor was refused. All are client errors; none echoes the input.
///
/// ADR 0007 section 8 ("List query") and section 12.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EventFilterError {
    /// `from` is after `to`.
    #[error("range start is after its end")]
    InvertedRange,
    /// The limit is 0.
    #[error("limit is 0")]
    LimitZero,
    /// The limit is above [`MAX_EVENT_LIMIT`].
    #[error("limit is above 1000")]
    LimitTooLarge,
    /// The kind name is not a catalogue spelling.
    #[error("unknown event kind")]
    UnknownKind,
    /// The kind exists in the catalogue but is never an event (`client_disconnect`).
    #[error("kind is not an event kind")]
    NotAnEventKind,
    /// A kind was listed twice.
    #[error("duplicate event kind")]
    DuplicateKind,
    /// The cursor token is longer than [`MAX_CURSOR_BYTES`].
    #[error("cursor is longer than 256 bytes")]
    CursorTooLong,
}

/// The kind named by `name`, which must be exactly a catalogue spelling of an
/// [event kind](EventKind::is_event_kind) (a pass-list: no case folding, no trimming).
///
/// # Errors
/// [`EventFilterError::UnknownKind`] for any other text, however long or whatever it contains;
/// [`EventFilterError::NotAnEventKind`] for `client_disconnect`.
///
/// ADR 0007 section 8 ("List query") and section 12.
pub fn parse_event_kind(name: &str) -> Result<EventKind, EventFilterError> {
    let kind = EventKind::from_name(name).ok_or(EventFilterError::UnknownKind)?;
    check_kind(kind)
}

/// The one place a kind is judged an event kind (SEC-10).
fn check_kind(kind: EventKind) -> Result<EventKind, EventFilterError> {
    if kind.is_event_kind() {
        Ok(kind)
    } else {
        Err(EventFilterError::NotAnEventKind)
    }
}

/// Whether a listing has the filtered events (ADR 0017 section 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EventShow {
    /// Every event, whatever its verdict.
    #[default]
    All,
    /// Every event but the filtered ones.
    Shown,
    /// Only the filtered events.
    Filtered,
}

impl EventShow {
    /// Every choice.
    pub const ALL: [Self; 3] = [Self::All, Self::Shown, Self::Filtered];

    /// Whether an event with `verdict` is selected.
    #[must_use]
    pub const fn selects(self, verdict: Verdict) -> bool {
        let filtered = matches!(verdict, Verdict::Filtered(_));
        match self {
            Self::All => true,
            Self::Shown => !filtered,
            Self::Filtered => filtered,
        }
    }
}

/// Which events a listing selects: an optional camera, a set of kinds (empty means every kind) and
/// an optional range. `from` and `to` select events overlapping `[from, to)`: the range is half-open,
/// but an event's end is inclusive. An event overlaps when it starts strictly before `to` and its
/// end is not before `from` (`ended_at >= from`); an open event has no end and overlaps everything
/// after its start.
///
/// `from == to` is accepted. The range `[x, x)` is empty, but the end of an event is inclusive, so it
/// selects the closed events with `started_at < x <= ended_at` and the open events with
/// `started_at < x`; an event starting exactly at `x` is not selected (`started_at < to` fails).
///
/// ADR 0007 section 8 ("List query") and section 12.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EventFilter {
    camera: Option<CameraId>,
    kinds: Vec<EventKind>,
    from: Option<UnixMs>,
    to: Option<UnixMs>,
    show: EventShow,
}

impl EventFilter {
    /// A validated filter over every verdict; [`with_show`](Self::with_show) narrows it.
    ///
    /// # Errors
    /// [`EventFilterError::InvertedRange`] when `from > to` (`from == to` is accepted and selects the
    /// events spanning that instant), [`EventFilterError::NotAnEventKind`] for a kind without an event
    /// code, [`EventFilterError::DuplicateKind`] for a repeated kind.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    pub fn new(
        camera: Option<CameraId>,
        kinds: &[EventKind],
        from: Option<UnixMs>,
        to: Option<UnixMs>,
    ) -> Result<Self, EventFilterError> {
        if let (Some(f), Some(t)) = (from, to)
            && f > t
        {
            return Err(EventFilterError::InvertedRange);
        }
        let mut sorted = Vec::with_capacity(kinds.len());
        for kind in kinds {
            let kind = check_kind(*kind)?;
            if sorted.contains(&kind) {
                return Err(EventFilterError::DuplicateKind);
            }
            sorted.push(kind);
        }
        sorted.sort();
        Ok(Self {
            camera,
            kinds: sorted,
            from,
            to,
            show: EventShow::All,
        })
    }

    /// The same filter with this choice of verdicts.
    ///
    /// ADR 0017 section 8.
    #[must_use]
    pub fn with_show(self, show: EventShow) -> Self {
        Self { show, ..self }
    }

    /// Which verdicts are selected.
    ///
    /// ADR 0017 section 8.
    #[must_use]
    pub fn show(&self) -> EventShow {
        self.show
    }

    /// The camera, when the filter names one.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn camera(&self) -> Option<&CameraId> {
        self.camera.as_ref()
    }

    /// The selected kinds in order, no duplicates; empty means every kind.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn kinds(&self) -> &[EventKind] {
        &self.kinds
    }

    /// Start of the range.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn from(&self) -> Option<UnixMs> {
        self.from
    }

    /// End of the range (exclusive for an event's start).
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn to(&self) -> Option<UnixMs> {
        self.to
    }

    /// Whether `event` is selected: the reference semantics of the filter, used by the in-memory fake.
    ///
    /// The SQL of ADR 0007 section 8 adds the lower bound `started_at >= from - 3,600,000 ms` so the
    /// query stays on the `events_camera_start` index. That bound is sound for **closed** rows only
    /// (a closed event lasts at most [`MAX_EVENT_DURATION_MS`](super::MAX_EVENT_DURATION_MS)). An
    /// **open** event may have started any time before `from`, so the SQL must list open rows without
    /// that bound. The SQL adapter is task #312's; this method does not apply the bound.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn matches(&self, event: &Event) -> bool {
        self.show.selects(event.verdict())
            && self.camera.as_ref().is_none_or(|c| c == event.camera())
            && (self.kinds.is_empty() || self.kinds.contains(&event.kind()))
            && self.to.is_none_or(|to| event.started_at() < to)
            && self
                .from
                .is_none_or(|from| event.ended_at().is_none_or(|end| end >= from))
    }
}

/// A page size, 1 to [`MAX_EVENT_LIMIT`].
///
/// ADR 0007 section 8 ("List query") and section 12.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventLimit(usize);

impl EventLimit {
    /// A page size.
    ///
    /// # Errors
    /// [`EventFilterError::LimitZero`] for 0, [`EventFilterError::LimitTooLarge`] above
    /// [`MAX_EVENT_LIMIT`]. Never clamps.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    pub fn new(n: usize) -> Result<Self, EventFilterError> {
        match n {
            0 => Err(EventFilterError::LimitZero),
            n if n > MAX_EVENT_LIMIT => Err(EventFilterError::LimitTooLarge),
            n => Ok(Self(n)),
        }
    }

    /// The page size.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0
    }
}

impl Default for EventLimit {
    fn default() -> Self {
        Self(DEFAULT_EVENT_LIMIT)
    }
}

/// An opaque position in a listing, at most [`MAX_CURSOR_BYTES`] bytes.
///
/// A client gets it from [`EventPage::next`] and hands it back unchanged. It is bound to the filter
/// that issued it: the implementation refuses a malformed or foreign cursor with
/// [`EventListError::InvalidCursor`](super::EventListError::InvalidCursor).
///
/// ADR 0007 section 8 ("List query") and section 12.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventCursor(String);

impl EventCursor {
    /// Wraps a token; the content is not validated here, the lister does.
    ///
    /// # Errors
    /// [`EventFilterError::CursorTooLong`] over [`MAX_CURSOR_BYTES`].
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    pub fn from_token(token: String) -> Result<Self, EventFilterError> {
        if token.len() > MAX_CURSOR_BYTES {
            Err(EventFilterError::CursorTooLong)
        } else {
            Ok(Self(token))
        }
    }

    /// The token text.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn as_token(&self) -> &str {
        &self.0
    }
}

/// One page of a listing, newest first.
///
/// ADR 0007 section 8 ("List query") and section 12.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventPage {
    /// The events of this page, at most the limit, ordered by `(started_at, id)` descending.
    pub items: Vec<Event>,
    /// Where the next page starts; `None` when there is no further event.
    pub next: Option<EventCursor>,
}

impl EventPage {
    /// Builds a page.
    ///
    /// ADR 0007 section 8 ("List query") and section 12.
    #[must_use]
    pub fn new(items: Vec<Event>, next: Option<EventCursor>) -> Self {
        Self { items, next }
    }
}
