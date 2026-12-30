//! The event model and its ports (ADR 0007 sections 1, 2, 8 and 12: the model, the ports, storage
//! and retention, and the REST list parameters the filter validates). Pure: no I/O, no runtime (ARCH-1).
//!
//! - `model`: [`Event`], [`EventId`], [`EventSources`], [`EndReason`], [`Transition`].
//! - `verdict`: [`Verdict`] and [`FilterReason`], and which change of a verdict is allowed (ADR 0017 section 6).
//! - `signal`: what a driver hands the engine: [`RawSignal`], [`SourceItem`] and the [`SignalSource`] port.
//! - `filter`: the validated list query: [`EventFilter`], [`EventLimit`], [`EventCursor`], [`EventPage`].
//! - `ports`: [`EventStore`] (writes), [`EventLister`] (reads), [`EventFeed`] and [`EventSubscribe`] (live), [`EventReview`] (a user's verdict).
//!
//! The kind and channel enums are the catalogue's ([`EventKind`], [`EventSource`]): ADR 0007 section 1
//! keeps one enum for what a camera sends and what Wardenlens stores. The ADR's port for a driver is
//! named [`SignalSource`], not `EventSource`, because that name is the channel enum (section 2).
//!
//! - `engine`: the pure state machine ([`Engine`], [`EngineInput`], [`EnginePolicy`]) of section 4.
//!
//! The SQL (task #312) and the service around the engine are not here.

mod engine;
mod engine_key;
mod engine_review;
mod engine_rules;
mod engine_verdict;
mod filter;
mod model;
mod ports;
mod retention;
mod signal;
mod verdict;

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod filter_tests;
#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod model_tests;
#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod ports_tests;
#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod retention_tests;
#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod signal_tests;
#[cfg(test)]
mod verdict_tests;

pub use crate::catalogue::{EventKind, EventSource};
pub use engine::{
    Engine, EngineCounters, EngineInput, EnginePolicy, EnginePolicyError, MAX_ENGINE_KEYS,
    MAX_HOLD_MS, MAX_MAX_OPEN_MS, MIN_MAX_OPEN_MS, OpenEventView, OpenTimes,
};
pub use engine_review::Review;
pub(crate) use engine_verdict::{FRESH_MS, PENDING_MS};
pub use filter::{
    DEFAULT_EVENT_LIMIT, EventCursor, EventFilter, EventFilterError, EventLimit, EventPage,
    EventShow, MAX_CURSOR_BYTES, MAX_EVENT_LIMIT, parse_event_kind,
};
pub use model::{
    Change, EndReason, Event, EventEnd, EventError, EventId, EventParts, EventSources,
    MAX_EVENT_DURATION_MS, Transition,
};
pub use ports::{
    BACKSTOP_ROWS, EventFeed, EventListError, EventLister, EventReview, EventStore, EventSubscribe,
    FeedError, MAX_ROWS_PER_CAMERA, MIN_ROWS_PER_CAMERA, PrunePolicy, PrunePolicyError,
    PruneReport, ReviewError, Subscription,
};
pub use retention::backstop_cuts;
pub use signal::{Arrival, RawSignal, SignalSource, SignalState, SourceError, SourceItem};
pub use verdict::{FilterReason, Verdict};
