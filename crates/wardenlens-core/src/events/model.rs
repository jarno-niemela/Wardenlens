//! What an event is (ADR 0007 section 1): ids, the source set, the end reasons and the event itself.

use super::Verdict;
use crate::camera::CameraId;
use crate::catalogue::{EventKind, EventSource};
use crate::time::UnixMs;

/// Longest stored event, in milliseconds: the schema's `CHECK` and the top of the `events.max_open_secs`
/// range (ADR 0007 sections 3 and 8).
pub const MAX_EVENT_DURATION_MS: i64 = 3_600_000;

/// An event id: 1 to `i64::MAX`, so it converts to the stored `INTEGER` without a failure path
/// (ADR 0007 section 1: "stored as `i64` with a checked conversion").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventId(u64);

impl EventId {
    /// An id from its number.
    ///
    /// # Errors
    /// [`EventError::IdOutOfRange`] for 0 (`AUTOINCREMENT` starts at 1) and for a value above
    /// `i64::MAX`.
    ///
    /// ADR 0007 section 1.
    pub fn new(n: u64) -> Result<Self, EventError> {
        if n == 0 || i64::try_from(n).is_err() {
            Err(EventError::IdOutOfRange)
        } else {
            Ok(Self(n))
        }
    }

    /// The id as a number.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The id as the stored `INTEGER`; `None` only for a value `new` would have refused.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn as_i64(self) -> Option<i64> {
        i64::try_from(self.0).ok()
    }

    /// The id from a stored `INTEGER`; `None` for 0 and negatives.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn from_i64(n: i64) -> Option<Self> {
        u64::try_from(n).ok().and_then(|n| Self::new(n).ok())
    }
}

/// The set of channels that were active during an event (ADR 0007 section 1): a union that never
/// shrinks, stored as the bitmask of [`EventSource::source_bit`]. Never empty in an [`Event`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct EventSources(u8);

/// The bit that ADR 0007 section 1 reserves for the analysis. Its [`EventSource`] comes with #849.
const ANALYSIS_BIT: u8 = 8;

impl EventSources {
    /// The empty set (not a valid event's set; the start of a union).
    ///
    /// ADR 0007 section 1.
    pub const EMPTY: Self = Self(0);

    /// The set holding only `source`.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn of(source: EventSource) -> Self {
        Self(source.source_bit())
    }

    /// The set stored as `bits`; `None` for 0 and for any bit no channel owns.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn from_bits(bits: u8) -> Option<Self> {
        let known = EventSource::ALL
            .iter()
            .fold(0u8, |acc, s| acc | s.source_bit());
        (bits != 0 && bits & !known == 0).then_some(Self(bits))
    }

    /// The stored bitmask.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// True when `source` is in the set.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn contains(self, source: EventSource) -> bool {
        self.0 & source.source_bit() != 0
    }

    /// This set plus `source`.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn with(self, source: EventSource) -> Self {
        Self(self.0 | source.source_bit())
    }

    /// True when the analysis of this service is in the set, not only the camera itself. No event
    /// has it before #849.
    ///
    /// ADR 0019 section 3.
    #[must_use]
    pub const fn has_analysis(self) -> bool {
        self.0 & ANALYSIS_BIT != 0
    }

    /// True when the analysis is the only source.
    ///
    /// ADR 0019 section 4.
    #[must_use]
    pub const fn is_only_analysis(self) -> bool {
        self.0 == ANALYSIS_BIT
    }

    /// This set plus the analysis, as events will have it.
    #[cfg(test)]
    pub(crate) const fn with_analysis(self) -> Self {
        Self(self.0 | ANALYSIS_BIT)
    }

    /// The union of two sets.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// True for the empty set.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The channels in the set, in [`EventSource::ALL`] order.
    ///
    /// ADR 0007 section 1.
    pub fn iter(self) -> impl Iterator<Item = EventSource> {
        EventSource::ALL
            .into_iter()
            .filter(move |s| self.contains(*s))
    }
}

/// Why an event ended (ADR 0007 section 1; stored codes are append-only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EndReason {
    /// Code 1: the last active source went inactive and the hold time passed.
    Stopped,
    /// Code 2: the event was open for `events.max_open_secs`.
    MaxDuration,
    /// Code 3: the last active source's connection dropped.
    SourceLost,
    /// Code 4: the service stopped (graceful) or the row was found open at start-up (crash).
    Restart,
    /// Code 5: the orphan sweep found a row open that the engine no longer has.
    Abandoned,
}

impl EndReason {
    /// Every reason, in code order.
    ///
    /// ADR 0007 section 1.
    pub const ALL: [Self; 5] = [
        Self::Stopped,
        Self::MaxDuration,
        Self::SourceLost,
        Self::Restart,
        Self::Abandoned,
    ];

    /// The stored code, 1 to 5.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Stopped => 1,
            Self::MaxDuration => 2,
            Self::SourceLost => 3,
            Self::Restart => 4,
            Self::Abandoned => 5,
        }
    }

    /// The reason stored under `code`; `None` for 0 and 6 and above.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Stopped),
            2 => Some(Self::MaxDuration),
            3 => Some(Self::SourceLost),
            4 => Some(Self::Restart),
            5 => Some(Self::Abandoned),
            _ => None,
        }
    }

    /// Position in [`ALL`](Self::ALL); an exhaustive `match`, so a variant missing from `ALL` fails a test.
    #[cfg(test)]
    pub(super) const fn ordinal(self) -> usize {
        match self {
            Self::Stopped => 0,
            Self::MaxDuration => 1,
            Self::SourceLost => 2,
            Self::Restart => 3,
            Self::Abandoned => 4,
        }
    }

    /// The lowercase name used in the REST and WebSocket JSON.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::MaxDuration => "max_duration",
            Self::SourceLost => "source_lost",
            Self::Restart => "restart",
            Self::Abandoned => "abandoned",
        }
    }

    /// True when the event's `ended_at` is not the end of the activity: everything but `Stopped`.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub const fn truncated(self) -> bool {
        !matches!(self, Self::Stopped)
    }

    /// Whether a recap clip may be cut from an event that ended this way (ADR 0008 section 10,
    /// amended by #393). `Stopped`, `MaxDuration` and `SourceLost` are eligible; `Restart` (a
    /// shutdown or crash close) and `Abandoned` are not, because their `ended_at` is not the end of
    /// the activity. An exhaustive `match` with no wildcard arm: a new reason does not compile
    /// until it is classified. The API calls this and has no match of its own.
    #[must_use]
    pub const fn recap_eligible(self) -> bool {
        match self {
            Self::Stopped | Self::MaxDuration | Self::SourceLost => true,
            Self::Restart | Self::Abandoned => false,
        }
    }
}

/// How an event stands: open, or closed with the instant and the reason together (ADR 0007
/// section 1: `ended_at` and `end_reason` are set together or not at all).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventEnd {
    /// Still open.
    Open,
    /// Closed.
    Closed {
        /// Wall-clock end, at or after the start and at most [`MAX_EVENT_DURATION_MS`] later.
        at: UnixMs,
        /// Why it ended.
        reason: EndReason,
    },
}

/// The fields of an [`Event`], for [`Event::new`].
///
/// ADR 0007 section 1.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventParts {
    /// Event id.
    pub id: EventId,
    /// The camera.
    pub camera: CameraId,
    /// The kind; must be an [event kind](EventKind::is_event_kind).
    pub kind: EventKind,
    /// Every channel that was active at any time in the event; not empty.
    pub sources: EventSources,
    /// Wall-clock arrival of the first active signal.
    pub started_at: UnixMs,
    /// Open or closed.
    pub end: EventEnd,
    /// Last write or heartbeat; at or after `started_at`.
    pub updated_at: UnixMs,
    /// The verdict; other than `None` only for a kind it [applies to](Verdict::applies_to).
    pub verdict: Verdict,
}

/// One contiguous period during which one camera reported one kind of activity (ADR 0007 section 1).
///
/// Fields are private so the invariants of [`Event::new`] always hold: a valid kind, a non-empty
/// source set, a verdict only on a judged kind, `started_at <= updated_at`, and for a closed event `started_at <= ended_at <=
/// started_at + `[`MAX_EVENT_DURATION_MS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    id: EventId,
    camera: CameraId,
    kind: EventKind,
    sources: EventSources,
    started_at: UnixMs,
    end: EventEnd,
    updated_at: UnixMs,
    verdict: Verdict,
}

impl Event {
    /// Builds an event, checking the invariants of the stored row (ADR 0007 section 8 `CHECK`s).
    ///
    /// # Errors
    /// [`EventError::NotAnEventKind`] for `client_disconnect`, [`EventError::NoSources`] for an empty
    /// set, [`EventError::VerdictOnOtherKind`], [`EventError::UpdatedBeforeStart`], [`EventError::EndedBeforeStart`] and
    /// [`EventError::TooLong`] (over [`MAX_EVENT_DURATION_MS`]).
    pub fn new(parts: EventParts) -> Result<Self, EventError> {
        if !parts.kind.is_event_kind() {
            return Err(EventError::NotAnEventKind);
        }
        if parts.sources.is_empty() {
            return Err(EventError::NoSources);
        }
        if parts.verdict != Verdict::None && !Verdict::applies_to(parts.kind) {
            return Err(EventError::VerdictOnOtherKind);
        }
        if parts.updated_at < parts.started_at {
            return Err(EventError::UpdatedBeforeStart);
        }
        if let EventEnd::Closed { at, .. } = parts.end {
            if at < parts.started_at {
                return Err(EventError::EndedBeforeStart);
            }
            if at.as_i64().saturating_sub(parts.started_at.as_i64()) > MAX_EVENT_DURATION_MS {
                return Err(EventError::TooLong);
            }
        }
        Ok(Self {
            id: parts.id,
            camera: parts.camera,
            kind: parts.kind,
            sources: parts.sources,
            started_at: parts.started_at,
            end: parts.end,
            updated_at: parts.updated_at,
            verdict: parts.verdict,
        })
    }

    /// The id.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn id(&self) -> EventId {
        self.id
    }

    /// The camera.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn camera(&self) -> &CameraId {
        &self.camera
    }

    /// The kind.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn kind(&self) -> EventKind {
        self.kind
    }

    /// Every channel that was active at any time in the event.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn sources(&self) -> EventSources {
        self.sources
    }

    /// Wall-clock arrival of the first active signal.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn started_at(&self) -> UnixMs {
        self.started_at
    }

    /// Last write or heartbeat.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn updated_at(&self) -> UnixMs {
        self.updated_at
    }

    /// The verdict, with the reason if the event was filtered.
    ///
    /// ADR 0017 section 6.
    #[must_use]
    pub fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// Open or closed.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn end(&self) -> EventEnd {
        self.end
    }

    /// True while the event has no end.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn is_open(&self) -> bool {
        matches!(self.end, EventEnd::Open)
    }

    /// The end instant; `None` while open.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn ended_at(&self) -> Option<UnixMs> {
        match self.end {
            EventEnd::Open => None,
            EventEnd::Closed { at, .. } => Some(at),
        }
    }

    /// Why it ended; `None` while open.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn end_reason(&self) -> Option<EndReason> {
        match self.end {
            EventEnd::Open => None,
            EventEnd::Closed { reason, .. } => Some(reason),
        }
    }

    /// True for a closed event whose reason is not `Stopped`: "it lasted at least this long", so
    /// `ended_at` is not the end of the activity. Derived, never stored; an open event is not
    /// truncated.
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn truncated(&self) -> bool {
        self.end_reason().is_some_and(EndReason::truncated)
    }

    /// The parts of this event, for building a changed copy through [`Event::new`].
    ///
    /// ADR 0007 section 1.
    #[must_use]
    pub fn into_parts(self) -> EventParts {
        EventParts {
            id: self.id,
            camera: self.camera,
            kind: self.kind,
            sources: self.sources,
            started_at: self.started_at,
            end: self.end,
            updated_at: self.updated_at,
            verdict: self.verdict,
        }
    }
}

/// Why [`EventId::new`] or [`Event::new`] refused its input. Names the failed rule, never the value.
///
/// ADR 0007 section 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EventError {
    /// The id is 0 or above `i64::MAX`.
    #[error("event id is outside 1 to i64::MAX")]
    IdOutOfRange,
    /// The kind has no event code (`client_disconnect`).
    #[error("kind is not an event kind")]
    NotAnEventKind,
    /// The source set is empty.
    #[error("event has no sources")]
    NoSources,
    /// The verdict is not `None` for a kind that is not judged.
    #[error("kind cannot carry a verdict")]
    VerdictOnOtherKind,
    /// `updated_at` is before `started_at`.
    #[error("event updated before it started")]
    UpdatedBeforeStart,
    /// `ended_at` is before `started_at`.
    #[error("event ended before it started")]
    EndedBeforeStart,
    /// The event is longer than the stored maximum.
    #[error("event is longer than 3600000 ms")]
    TooLong,
}

/// What a [`Transition`] did to its event.
///
/// ADR 0007 section 4.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Change {
    /// The event was created (open).
    Opened,
    /// An open event gained a source or was touched, or the verdict of an open or a closed event
    /// changed. [`Event::is_open`] tells which.
    Updated,
    /// The event was closed.
    Closed,
}

/// One change to an event, carrying the whole event (ADR 0007 section 4): self-contained for the
/// store, the WebSocket and the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    /// Counter from 1 within one process run, in output order.
    pub seq: u64,
    /// What happened.
    pub change: Change,
    /// The event after the change.
    pub event: Event,
}
