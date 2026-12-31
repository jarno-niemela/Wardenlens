//! The event ports on the request-path handle (ADR 0007 sections 2, 6 and 8, #315).
//!
//! [`EventStore`] (the writer's calls) and [`EventLister`] (the API's reads) are implemented on
//! [`SharedIndex`], so every call goes through the same helpers as the other ports: one of the 16
//! lookup permits, the timed lock, the scoped busy timeout, the blocking pool. A call that finds no
//! permit or lock by its deadline is [`EventStoreError::Unavailable`], which the writer retries
//! with backoff; nothing here ever holds the lock across an `.await`.
//!
//! **One lock acquisition per statement.** The bulk calls (`recover_open`, `sweep_orphans`,
//! `prune`) loop over the index's step methods and give each step its own [`SharedIndex::write`],
//! so a recorder's `insert` never waits behind more than one statement of 250 rows (ADR 0007
//! section 6). Only [`EventStore::apply_batch`] is one transaction for many rows: the writer's
//! batch, one commit.
//!
//! Errors carry the cause kind and no row data (SEC-6).

use wardenlens_core::events::{
    Event, EventCursor, EventFilter, EventId, EventLimit, EventListError, EventLister, EventPage,
    EventStore, PrunePolicy, PruneReport, Transition, Verdict,
};
use wardenlens_core::time::UnixMs;
use wardenlens_index::{EVENT_BATCH_ROWS, Index, IndexError};

use super::{RequestError, SharedIndex};

/// Why an event store call failed. No row data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum EventStoreError {
    /// No permit or lock came free by the deadline, or the database was busy or failed on I/O.
    /// Transient: the writer retries.
    #[error("the event store is unavailable")]
    Unavailable,
    /// The call panicked or failed in a way that is not known to be permanent. Retried like
    /// [`EventStoreError::Unavailable`].
    #[error("the event store call failed")]
    Failed,
    /// A constraint or conversion refused the row: retrying cannot succeed.
    #[error("the event store refused the row")]
    Permanent,
}

impl EventStoreError {
    /// Whether retrying the same call is pointless (a constraint, a refused conversion, a damaged
    /// row), as opposed to transient (busy, I/O, disk full).
    pub(crate) fn is_permanent(self) -> bool {
        self == Self::Permanent
    }
}

pub(super) fn request_error(e: RequestError) -> EventStoreError {
    match e {
        RequestError::Unavailable => EventStoreError::Unavailable,
        RequestError::Failed => EventStoreError::Failed,
    }
}

/// The cause kind of an index error as the writer classifies it (ADR 0007 section 6, "Errors").
pub(crate) fn store_fault(e: &IndexError) -> EventStoreError {
    match e {
        IndexError::Constraint { .. }
        | IndexError::InvalidRecord { .. }
        | IndexError::CorruptRow { .. } => EventStoreError::Permanent,
        IndexError::Busy { .. } | IndexError::Sqlite { .. } | IndexError::Io { .. } => {
            EventStoreError::Unavailable
        }
        _ => EventStoreError::Failed,
    }
}

fn list_error(e: &IndexError) -> EventListError {
    match e {
        IndexError::InvalidCursor(_) => EventListError::InvalidCursor,
        _ => EventListError::Failed,
    }
}

/// What "not a false alarm" did to a stored event, and the event after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MadeReal {
    /// It is real now and was not before.
    Changed(Event),
    /// Nothing: it was real already, or it is of a kind that is never judged.
    Unchanged(Event),
    /// The commit failed, so this may be stored or not.
    NotKnown(Event),
}

fn make_real(index: &mut Index, id: EventId) -> Result<Option<MadeReal>, IndexError> {
    let Some(was) = index.get_event(id)? else {
        return Ok(None);
    };
    if was.verdict() == Verdict::Real || !Verdict::applies_to(was.kind()) {
        return Ok(Some(MadeReal::Unchanged(was)));
    }
    let result = index.make_event_real(id);
    made(was, result)
}

/// What the result of the change means for the event that was not real before.
pub(super) fn made(
    was: Event,
    result: Result<Option<Event>, IndexError>,
) -> Result<Option<MadeReal>, IndexError> {
    let error = match result {
        Ok(event) => return Ok(event.map(MadeReal::Changed)),
        Err(e @ IndexError::CommitFailed { .. }) => e,
        Err(e) => return Err(e),
    };
    tracing::error!(event = was.id().get(), %error, "it is not known whether the verdict of a user is stored");
    let mut parts = was.into_parts();
    parts.verdict = Verdict::Real;
    let event = Event::new(parts).map_err(|_| error)?;
    Ok(Some(MadeReal::NotKnown(event)))
}

impl SharedIndex {
    async fn event_write<R, F>(&self, work: F) -> Result<R, EventStoreError>
    where
        R: Send + 'static,
        F: FnOnce(&mut Index) -> Result<R, IndexError> + Send + 'static,
    {
        self.write(work)
            .await
            .map_err(request_error)?
            .map_err(|e| store_fault(&e))
    }

    async fn event_read<R, F>(&self, work: F) -> Result<R, EventStoreError>
    where
        R: Send + 'static,
        F: FnOnce(&Index) -> Result<R, IndexError> + Send + 'static,
    {
        self.read(work)
            .await
            .map_err(request_error)?
            .map_err(|e| store_fault(&e))
    }

    /// Makes a `motion` event real, whatever its verdict was. `None` for an unknown id.
    pub(crate) async fn make_event_real(
        &self,
        id: EventId,
    ) -> Result<Option<MadeReal>, EventStoreError> {
        self.event_write(move |index| make_real(index, id)).await
    }
}

impl EventStore for SharedIndex {
    type Error = EventStoreError;

    async fn apply(&self, t: &Transition) -> Result<(), EventStoreError> {
        let t = t.clone();
        self.event_write(move |i| i.apply_event(&t)).await
    }

    async fn apply_batch<'a>(&'a self, batch: &'a [Transition]) -> Result<(), EventStoreError> {
        let batch = batch.to_vec();
        self.event_write(move |i| i.apply_events(&batch)).await
    }

    async fn touch(&self, ids: &[EventId], at: UnixMs) -> Result<(), EventStoreError> {
        let ids = ids.to_vec();
        self.event_write(move |i| i.touch_events(&ids, at)).await
    }

    async fn recover_open(&self, now: UnixMs) -> Result<u64, EventStoreError> {
        let full = u64::try_from(EVENT_BATCH_ROWS).unwrap_or(u64::MAX);
        let window = self.event_write(move |i| i.crash_window(now)).await?;
        let mut total = 0_u64;
        loop {
            let n = self.event_write(Index::recover_open_step).await?;
            total = total.saturating_add(n);
            if n < full {
                break;
            }
        }
        let mut reset = 0_u64;
        loop {
            let n = self
                .event_write(move |i| i.reset_unwatched_step(&window))
                .await?;
            reset = reset.saturating_add(n);
            if n < full {
                break;
            }
        }
        if reset > 0 {
            tracing::info!(
                reset,
                "events whose verdict the last run did not watch to its end are shown again"
            );
        }
        Ok(total)
    }

    async fn sweep_orphans(&self, keep: &[EventId], now: UnixMs) -> Result<u64, EventStoreError> {
        let mut plan = Index::sweep_plan(keep, now);
        let mut total = 0_u64;
        loop {
            let (back, step) = self
                .event_write(move |i| {
                    let step = i.sweep_step(&mut plan);
                    Ok((plan, step))
                })
                .await?;
            plan = back;
            match step.map_err(|e| store_fault(&e))? {
                Some(n) => total = total.saturating_add(n),
                None => return Ok(total),
            }
        }
    }

    async fn next_id(&self) -> Result<EventId, EventStoreError> {
        self.event_read(Index::next_event_id).await
    }

    async fn prune(
        &self,
        policy: &PrunePolicy,
        _now: UnixMs,
    ) -> Result<PruneReport, EventStoreError> {
        let policy = *policy;
        let mut plan = self.event_read(move |i| i.prune_plan(&policy)).await?;
        let mut report = PruneReport::default();
        loop {
            let (back, step) = self
                .event_write(move |i| {
                    let step = i.prune_step(&mut plan);
                    Ok((plan, step))
                })
                .await?;
            plan = back;
            match step.map_err(|e| store_fault(&e))? {
                Some(d) => {
                    report.filtered = report.filtered.saturating_add(d.filtered);
                    report.recording_rule = report.recording_rule.saturating_add(d.recording_rule);
                    report.camera_cap = report.camera_cap.saturating_add(d.camera_cap);
                    report.backstop = report.backstop.saturating_add(d.backstop);
                }
                None => return Ok(report),
            }
        }
    }
}

impl EventLister for SharedIndex {
    async fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> Result<EventPage, EventListError> {
        let filter = filter.clone();
        let cursor = cursor.cloned();
        self.read(move |i| i.list_events(&filter, limit, cursor.as_ref()))
            .await
            .map_err(|_| EventListError::Failed)?
            .map_err(|e| list_error(&e))
    }

    async fn get(&self, id: EventId) -> Result<Option<Event>, EventListError> {
        self.read(move |i| i.get_event(id))
            .await
            .map_err(|_| EventListError::Failed)?
            .map_err(|e| list_error(&e))
    }
}
