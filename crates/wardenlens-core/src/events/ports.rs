//! The storage and feed ports (ADR 0007 sections 2 and 8). Async methods return
//! `impl Future + Send` so core needs no runtime (ARCH-1); adapters live in I/O crates.

use std::future::Future;
use std::sync::Arc;

use crate::time::UnixMs;
use crate::user::PrincipalKey;

use super::filter::{EventCursor, EventFilter, EventLimit, EventPage};
use super::model::{Event, EventId, Transition};

/// Fewest rows a camera may be allowed (ADR 0007 section 8: `events.max_rows_per_camera`).
pub const MIN_ROWS_PER_CAMERA: u32 = 100;
/// Most rows a camera may be allowed: one camera is at most 20 percent of [`BACKSTOP_ROWS`].
///
/// ADR 0007 section 8 (retention rule 2).
pub const MAX_ROWS_PER_CAMERA: u32 = 200_000;
/// The global backstop on stored events; a constant, not configurable (ADR 0007 section 8 rule 3).
pub const BACKSTOP_ROWS: u64 = 1_000_000;

/// Why a [`PrunePolicy`] was refused.
///
/// ADR 0007 section 8 (retention).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PrunePolicyError {
    /// The per-camera row cap is outside 100 to 200,000.
    #[error("per-camera row cap is outside 100 to 200000")]
    RowCapOutOfRange,
}

/// What retention keeps (ADR 0007 section 8 rule 2; rules 1 and 3 have no parameter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrunePolicy {
    max_rows_per_camera: u32,
}

impl PrunePolicy {
    /// A policy keeping at most `max_rows_per_camera` rows per camera.
    ///
    /// # Errors
    /// [`PrunePolicyError::RowCapOutOfRange`] outside [`MIN_ROWS_PER_CAMERA`] to
    /// [`MAX_ROWS_PER_CAMERA`].
    ///
    /// ADR 0007 section 8 (retention rule 2).
    pub fn new(max_rows_per_camera: u32) -> Result<Self, PrunePolicyError> {
        if (MIN_ROWS_PER_CAMERA..=MAX_ROWS_PER_CAMERA).contains(&max_rows_per_camera) {
            Ok(Self {
                max_rows_per_camera,
            })
        } else {
            Err(PrunePolicyError::RowCapOutOfRange)
        }
    }

    /// The per-camera row cap.
    ///
    /// ADR 0007 section 8 (retention rule 2).
    #[must_use]
    pub const fn max_rows_per_camera(self) -> u32 {
        self.max_rows_per_camera
    }
}

impl Default for PrunePolicy {
    /// The ADR default, 20,000 rows per camera.
    fn default() -> Self {
        Self {
            max_rows_per_camera: 20_000,
        }
    }
}

/// How many rows one prune run deleted, by rule.
///
/// ADR 0007 section 8 (retention).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PruneReport {
    /// Rule 0: a closed filtered event beyond the newest 20 of its camera (ADR 0017 section 6).
    pub filtered: u64,
    /// Rule 1: the event ended before its camera's oldest remaining segment.
    pub recording_rule: u64,
    /// Rule 2: the camera was over its row cap.
    pub camera_cap: u64,
    /// Rule 3: the global backstop.
    pub backstop: u64,
}

/// Write access to stored events (ADR 0007 sections 2 and 8). The error type of an implementation
/// carries no row data (SEC-6).
pub trait EventStore {
    /// The implementation's error.
    type Error: std::error::Error;

    /// Monotonic upsert of the transition's event: inserts a new row, ORs the sources and moves
    /// `ended_at`/`end_reason` of a row that is still open, never touches a closed row and never
    /// changes `camera`, `kind` or `started_at` (section 8). The verdict is written with an open row;
    /// of a row that is already closed only the verdict changes, and only as
    /// [`Verdict::may_become`](super::Verdict::may_become) allows (ADR 0017 section 6).
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn apply(&self, t: &Transition) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// [`EventStore::apply`] for every transition of `batch`, in order (ADR 0007 section 6: the
    /// writer applies up to 256 entries in one transaction). An implementation with a real
    /// transaction overrides it so that the whole batch is one commit and a failure writes none of
    /// it; this default applies them one by one and stops at the first failure (rows before it stay
    /// applied, which is safe because `apply` is an idempotent upsert).
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn apply_batch<'a>(
        &'a self,
        batch: &'a [Transition],
    ) -> impl Future<Output = Result<(), Self::Error>> + Send + 'a
    where
        Self: Sync,
        Self::Error: Send,
    {
        async move {
            for t in batch {
                self.apply(t).await?;
            }
            Ok(())
        }
    }

    /// Heartbeat: raises `updated_at` of the open events in `ids` to `at` (never lowers it); closed
    /// and unknown ids are ignored.
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn touch(
        &self,
        ids: &[EventId],
        at: UnixMs,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Start-up recovery: closes every open row as `restart` and returns how many. A verdict that
    /// nobody watched to its end becomes `None`: that of every open or pending event, and that of a
    /// filtered event which closed shortly before the last run ended (ADR 0017 section 6).
    ///
    /// `now` is the time at which this run of the service started, the same for every retry: what is
    /// stored with a later end was recorded by this run and says nothing about the last one.
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn recover_open(&self, now: UnixMs) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Orphan sweep: closes every open row not in `keep` as `abandoned` and returns how many. Only a
    /// **stale** row is closed: one whose `updated_at` is before `now - 90 s` (the writer touches
    /// every open event every 30 s, so a live open event is never that old). The window is what makes
    /// the sweep safe against the race with a row whose `Opened` was just written: such a row is
    /// fresh, so it is not a candidate even if the caller's `keep` was read an instant too early.
    /// `keep` is every id the engine holds open plus every id in the write queue plus the in-flight
    /// ids, however many (the queue alone holds up to 65,536); an implementation must accept any
    /// length, and a caller must not trim it (a row whose `Closed` is still queued would be closed
    /// `abandoned`, and the real close then refused).
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn sweep_orphans(
        &self,
        keep: &[EventId],
        now: UnixMs,
    ) -> impl Future<Output = Result<u64, Self::Error>> + Send;

    /// Allocates a fresh id, never reused for a stored event.
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn next_id(&self) -> impl Future<Output = Result<EventId, Self::Error>> + Send;

    /// Runs retention (section 8 rules 1 to 3, and rule 0 of ADR 0017 section 6). An open event is never pruned.
    ///
    /// # Errors
    /// The implementation's storage failure.
    fn prune(
        &self,
        policy: &PrunePolicy,
        now: UnixMs,
    ) -> impl Future<Output = Result<PruneReport, Self::Error>> + Send;
}

/// Why a listing failed. Carries no row data (SEC-6).
///
/// ADR 0007 sections 2 and 8 ("List query").
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EventListError {
    /// The cursor is malformed or was issued for another filter. A client error.
    #[error("invalid cursor")]
    InvalidCursor,
    /// Any other failure (storage, a corrupt row). A server error.
    #[error("event listing failed")]
    Failed,
}

/// Read access to stored events, consumed by the API (ADR 0007 sections 2 and 8).
pub trait EventLister {
    /// Lists the events `filter` selects, **newest first**: ordered by `started_at` descending, ties
    /// broken by `id` descending, so the order is total. At most `limit` events after `cursor`. The
    /// cursor is stable: it names a position in that order, so events inserted between two pages
    /// (they start no earlier than the newest, in practice) never repeat or skip an event of the
    /// pages already walked. `next` is `None` exactly when no further event matches. An open event
    /// is listed like any other and may change between pages.
    ///
    /// # Errors
    /// [`EventListError::InvalidCursor`] for a malformed or foreign cursor,
    /// [`EventListError::Failed`] for anything else.
    fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> impl Future<Output = Result<EventPage, EventListError>> + Send;

    /// The event with `id`, or `None` if it is unknown (or pruned).
    ///
    /// # Errors
    /// [`EventListError::Failed`].
    fn get(
        &self,
        id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send;
}

/// Why a user's word on an event was not taken. Carries no row data (SEC-6).
///
/// ADR 0017 section 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ReviewError {
    /// No event has the id (any more).
    #[error("unknown event")]
    UnknownEvent,
    /// The event is of a kind that is never judged.
    #[error("events of this kind are not judged")]
    WrongKind,
    /// The service could not take it in time, or the store refused it: nothing has changed. The same call
    /// can succeed later.
    #[error("the event could not be changed for now")]
    Unavailable,
    /// The change has begun and has no result in time: it may still come, and every subscriber hears of it
    /// then.
    #[error("it is not known yet whether the event was changed")]
    NotKnownYet,
    /// The stored event cannot be changed.
    #[error("the event could not be changed")]
    Failed,
}

/// What a user says about an event (ADR 0017 sections 7 and 8).
pub trait EventReview {
    /// The event is no false alarm: [`Verdict::Real`](super::Verdict::Real), for good. When this returns
    /// `Ok`, this is stored: no later verdict, late write, retention rule for false alarms or restart hides
    /// the event again, and every subscriber has been told or will be. The event as it is stored now.
    /// Saying it twice is no error. `by` says so: whoever changes the store logs it with the event, also
    /// when this future is dropped or has returned [`ReviewError::NotKnownYet`].
    ///
    /// # Errors
    /// [`ReviewError`]. After [`ReviewError::NotKnownYet`] the event may have been changed all the same.
    fn make_real(
        &self,
        id: EventId,
        by: PrincipalKey,
    ) -> impl Future<Output = Result<Event, ReviewError>> + Send;
}

/// Why a feed ended or skipped (ADR 0007 section 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FeedError {
    /// The subscriber was too slow and missed this many transitions; it must resync.
    #[error("feed lagged and missed {0} transitions")]
    Lagged(u64),
    /// The service stopped; no more transitions will come.
    #[error("feed closed")]
    Closed,
}

/// One subscriber's view of the live transitions.
///
/// ADR 0007 section 2.
///
/// # What a consumer may rely on, and what it must not
///
/// `recv` is **not** required to be cancel safe: an implementation may dequeue a transition and
/// then await (a lock, a lookup, a filter) before it returns it, and dropping the future in that
/// window loses the transition. A consumer therefore drives each `recv` to completion and never
/// races it in a `select!` or under a timeout. The event socket owns the feed in a task that does
/// exactly that and hands the results to the socket through a bounded channel (whose receive is
/// cancel safe). An implementation may be cancel safe, but nothing depends on it.
///
/// What the consumer does require: transitions come in `seq` order, a slow consumer sees
/// [`FeedError::Lagged`] (never an unbounded buffer), and [`FeedError::Closed`] is final.
pub trait EventFeed {
    /// Waits for the next transition.
    ///
    /// Need not be cancel safe; see the trait documentation.
    ///
    /// # Errors
    /// [`FeedError::Lagged`] (call again to continue after the gap) or [`FeedError::Closed`].
    fn recv(&mut self) -> impl Future<Output = Result<Transition, FeedError>> + Send;
}

/// A feed plus the open events and `seq` consistent with it: the snapshot is the state **before**
/// transition `seq + 1`, so no transition is missed or repeated (ADR 0007 section 2).
#[derive(Debug)]
pub struct Subscription<F> {
    /// The live transitions after `seq`.
    pub feed: F,
    /// The sequence number of the last transition reflected in `open`.
    pub seq: u64,
    /// Every event open at `seq`.
    pub open: Arc<[Arc<Event>]>,
}

/// A service a client can subscribe to. Synchronous: no `.await`, so it can take the open-set lock.
///
/// ADR 0007 section 2.
pub trait EventSubscribe {
    /// The feed type.
    type Feed: EventFeed + Send;

    /// Subscribes, returning the feed with a consistent snapshot.
    fn subscribe(&self) -> Subscription<Self::Feed>;
}
