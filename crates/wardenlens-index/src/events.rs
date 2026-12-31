//! The events table on SQLite (ADR 0007 section 8; ticket #312): the synchronous side of core's
//! `EventStore` and `EventLister` ports. The index crate has no async runtime; the cli wraps these
//! methods in `spawn_blocking` around the shared [`Index`] and implements the async ports.
//!
//! **Where every rule lives.** The monotonic upsert, the late verdict, the heartbeat and the two
//! closes are single statements in `sql` (`UPSERT_EVENT`, `LATE_VERDICT`, `TOUCH_EVENT`,
//! `CLOSE_OPEN_EVENTS`, `CLOSE_STALE_EVENT`). The `CHECK`s of migrations 5 and 7 refuse an unknown
//! code or an end before the start whatever the caller does. Retention is in `prune`. Every value is
//! a bound parameter.
//!
//! **No panics on a damaged file.** A stored row is decoded through [`Event::new`], so a row edited
//! outside SQLite that breaks an invariant is [`IndexError::CorruptRow`] naming the column.

use std::collections::HashSet;

use rusqlite::params;
use rusqlite::types::ValueRef;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    EndReason, Event, EventCursor, EventEnd, EventFilter, EventId, EventKind, EventLimit,
    EventPage, EventParts, EventShow, EventSources, FilterReason, MAX_ENGINE_KEYS,
    MAX_EVENT_DURATION_MS, Transition, Verdict,
};
use wardenlens_core::time::UnixMs;

use crate::cursor::{self, Position};
use crate::error::IndexError;
use crate::rows::integer;
use crate::{Index, sql};

/// Most rows one retention or close statement changes: the lock-hold bound of ADR 0007 section 8
/// ("at most 250 rows per statement"). Every statement is its own transaction.
pub const EVENT_BATCH_ROWS: usize = 250;

/// The orphan sweep closes a row only when it has not been updated for this long, in
/// milliseconds (ADR 0007 section 6, W7: the writer touches an open event every 30 s).
pub const SWEEP_STALE_MS: i64 = 90_000;

/// Most ids one [`Index::touch_events`] call takes: the engine holds at most [`MAX_ENGINE_KEYS`]
/// open events, so more is a caller bug, not a workload. The sweep's `keep` has no such bound.
pub const MAX_EVENT_IDS: usize = MAX_ENGINE_KEYS;

/// Most counter rows one retention run reads: a bound on the cameras with history (registered
/// cameras are at most [`crate::MAX_CAMERAS`]; removed cameras keep their rows).
pub(crate) const MAX_COUNT_ROWS: usize = 65_536;

/// The state of one orphan sweep between [`Index::sweep_step`] calls.
#[derive(Debug, Clone)]
pub struct SweepPlan {
    keep: HashSet<i64>,
    cutoff: i64,
    after: i64,
    done: bool,
}

/// What [`Index::repair_event_counts`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CountRepair {
    /// Every counter already equalled the real count; nothing was written.
    Unchanged,
    /// This many counter rows were corrected, inserted or zeroed, in one transaction.
    Repaired(u64),
    /// Another connection held the write lock past the busy timeout: nothing was changed. The
    /// caller logs a warning and continues; the next start-up repairs (a drifted counter cannot
    /// block pruning, because the delete trigger saturates at 0).
    Busy,
}

fn invalid(field: &'static str) -> IndexError {
    IndexError::InvalidRecord { field }
}

fn corrupt(id: i64, field: &'static str) -> IndexError {
    IndexError::CorruptRow { id, field }
}

fn raw_event_id(id: EventId) -> Result<i64, IndexError> {
    id.as_i64().ok_or(invalid("id"))
}

fn to_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn to_i64(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A refusal by a `CHECK` is a [`IndexError::Constraint`] naming the operation; anything else is
/// the usual mapped SQLite failure.
fn map_write(op: &'static str) -> impl FnOnce(rusqlite::Error) -> IndexError {
    move |e| match &e {
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            IndexError::Constraint { op }
        }
        _ => IndexError::sqlite(op)(e),
    }
}

fn read_event(conn: &sql::Db, raw: i64) -> Result<Option<Event>, IndexError> {
    let mut stmt = sql::prepare(conn, sql::GET_EVENT).map_err(IndexError::sqlite("get event"))?;
    let mut rows = stmt.query([raw]).map_err(IndexError::sqlite("get event"))?;
    rows.next()
        .map_err(IndexError::sqlite("get event"))?
        .map(decode_event)
        .transpose()
}

fn nullable(
    row: &rusqlite::Row<'_>,
    idx: usize,
    id: i64,
    field: &'static str,
) -> Result<Option<i64>, IndexError> {
    match row.get_ref(idx) {
        Ok(ValueRef::Null) => Ok(None),
        Ok(ValueRef::Integer(i)) => Ok(Some(i)),
        Ok(_) => Err(corrupt(id, field)),
        Err(e) => Err(IndexError::sqlite("read event")(e)),
    }
}

/// Decodes the column list of `GET_EVENT` and the four listings: every column is range-checked
/// again and the whole is built through [`Event::new`].
fn decode_event(row: &rusqlite::Row<'_>) -> Result<Event, IndexError> {
    let raw = integer(row, 0, 0, "id")?;
    let id = EventId::from_i64(raw).ok_or(corrupt(raw, "id"))?;
    let camera = match row.get_ref(1) {
        Ok(ValueRef::Text(t)) => std::str::from_utf8(t)
            .ok()
            .and_then(|s| CameraId::new(s).ok()),
        Ok(_) => None,
        Err(e) => return Err(IndexError::sqlite("read event")(e)),
    }
    .ok_or(corrupt(raw, "camera_id"))?;
    let kind = u8::try_from(integer(row, 2, raw, "kind")?)
        .ok()
        .and_then(EventKind::from_event_code)
        .ok_or(corrupt(raw, "kind"))?;
    let sources = u8::try_from(integer(row, 3, raw, "sources")?)
        .ok()
        .and_then(EventSources::from_bits)
        .ok_or(corrupt(raw, "sources"))?;
    let started_at = UnixMs::new(integer(row, 4, raw, "started_at_ms")?)
        .map_err(|_| corrupt(raw, "started_at_ms"))?;
    let ended = nullable(row, 5, raw, "ended_at_ms")?;
    let reason = nullable(row, 6, raw, "end_reason")?;
    let end = match (ended, reason) {
        (None, None) => EventEnd::Open,
        (Some(at), Some(code)) => EventEnd::Closed {
            at: UnixMs::new(at).map_err(|_| corrupt(raw, "ended_at_ms"))?,
            reason: u8::try_from(code)
                .ok()
                .and_then(EndReason::from_code)
                .ok_or(corrupt(raw, "end_reason"))?,
        },
        _ => return Err(corrupt(raw, "end_reason")),
    };
    let updated_at = UnixMs::new(integer(row, 7, raw, "updated_at_ms")?)
        .map_err(|_| corrupt(raw, "updated_at_ms"))?;
    let verdict = integer(row, 8, raw, "verdict")?;
    let filter_reason = nullable(row, 9, raw, "filter_reason")?
        .map(|r| u8::try_from(r).map_err(|_| corrupt(raw, "filter_reason")))
        .transpose()?;
    let verdict = u8::try_from(verdict)
        .ok()
        .and_then(|code| Verdict::from_codes(code, filter_reason))
        .ok_or(corrupt(raw, "verdict"))?;
    Event::new(EventParts {
        id,
        camera,
        kind,
        sources,
        started_at,
        end,
        updated_at,
        verdict,
    })
    .map_err(|_| corrupt(raw, "event"))
}

/// A count column; negative or non-integer is a corrupt counter row.
fn count_col(row: &rusqlite::Row<'_>, idx: usize) -> Result<u64, IndexError> {
    u64::try_from(integer(row, idx, 0, "n")?).map_err(|_| corrupt(0, "n"))
}

impl Index {
    /// The monotonic upsert of `t`'s event, in one write transaction (ADR 0007 section 8): a new id
    /// inserts a row; a row that is still open gets its sources OR-ed, its end and reason set and
    /// `updated_at` raised; a row that already has an end is not touched. `camera`, `kind` and
    /// `started_at` of an existing row never change, so a stale or repeated write is a no-op.
    ///
    /// The verdict (ADR 0017 section 6) is written with an open row, except over a stored `Real`. A
    /// closed event whose row is closed already is a late verdict: only the verdict changes, and only
    /// as [`Verdict::may_become`] allows. One whose row retention has deleted is stored again.
    ///
    /// # Errors
    /// - [`IndexError::InvalidRecord`]: the id or kind has no stored code (cannot happen for an
    ///   [`Event`] built by core).
    /// - [`IndexError::Constraint`]: a `CHECK` refused the row (an end more than an hour after the
    ///   stored start, say).
    /// - [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn apply_event(&mut self, t: &Transition) -> Result<(), IndexError> {
        self.apply_events(std::slice::from_ref(t))
    }

    /// [`Index::apply_event`] for every transition of `batch`, in order, in **one** write
    /// transaction (one commit, so one `fsync` under `synchronous=FULL`: ADR 0007 section 6,
    /// "Batching is required"). A transition that fails refuses the whole batch and nothing of it
    /// is written; the caller then applies the entries one by one to find the offender. An empty
    /// batch takes no lock.
    ///
    /// # Errors
    /// As [`Index::apply_event`].
    pub fn apply_events(&mut self, batch: &[Transition]) -> Result<(), IndexError> {
        if batch.is_empty() {
            return Ok(());
        }
        // Every row is converted before the transaction begins: a refused id or kind never leaves
        // a transaction open.
        let rows = batch
            .iter()
            .map(|t| {
                let e = &t.event;
                let id = raw_event_id(e.id())?;
                let kind = e.kind().event_code().ok_or(invalid("kind"))?;
                let (ended, reason) = match e.end() {
                    EventEnd::Open => (None, None),
                    EventEnd::Closed { at, reason } => (Some(at.as_i64()), Some(reason.code())),
                };
                let filter = e.verdict().filter_reason().map(FilterReason::code);
                Ok((id, e, kind, ended, reason, filter))
            })
            .collect::<Result<Vec<_>, IndexError>>()?;
        sql::write_tx(&mut self.conn, "apply event", |w| {
            for (id, e, kind, ended, reason, filter) in &rows {
                let verdict = e.verdict().code();
                let upserted = w
                    .write(
                        sql::UPSERT_EVENT,
                        params![
                            id,
                            e.camera().as_str(),
                            kind,
                            e.sources().bits(),
                            e.started_at().as_i64(),
                            ended,
                            reason,
                            e.updated_at().as_i64(),
                            verdict,
                            filter
                        ],
                    )
                    .map_err(map_write("apply event"))?;
                if upserted == 0 && !e.is_open() {
                    w.write(sql::LATE_VERDICT, params![id, verdict, filter])
                        .map_err(map_write("apply event"))?;
                }
            }
            Ok(())
        })
    }

    /// A user says that event `id` is no false alarm: its verdict becomes `Real`, whatever it was, and
    /// nothing else changes. The event as it is stored now; `None` for an unknown id. An event of a kind
    /// that is never judged comes back as it was. The first call writes; one that changes nothing
    /// writes nothing. The row is read in the same transaction, so one that cannot be read is not changed.
    ///
    /// # Errors
    /// [`IndexError::CommitFailed`]: whether it is stored is not known. After any other error nothing has
    /// changed: [`IndexError::CorruptRow`], [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn make_event_real(&mut self, id: EventId) -> Result<Option<Event>, IndexError> {
        let raw = raw_event_id(id)?;
        let op = "make event real";
        let mut event = None;
        sql::write_tx_told(&mut self.conn, op, |w| {
            let n = w
                .write(sql::MAKE_EVENT_REAL, params![raw])
                .map_err(map_write(op))?;
            event = read_event(w.read_conn(), raw)?;
            Ok((n > 0).then_some(()))
        })
        .map_err(|e| match e {
            sql::TxError::Before(e) => e,
            sql::TxError::Commit(IndexError::Sqlite { code, .. }) => {
                IndexError::CommitFailed { op, code }
            }
            sql::TxError::Commit(_) => IndexError::CommitFailed { op, code: None },
        })?;
        Ok(event)
    }

    /// Heartbeat: raises `updated_at` of the open events in `ids` to `at`, never lowers it; closed
    /// and unknown ids are ignored. One transaction for the whole call; an empty `ids` takes no
    /// lock.
    ///
    /// # Errors
    /// [`IndexError::InvalidRecord`] for more than [`MAX_EVENT_IDS`] ids, [`IndexError::Busy`],
    /// [`IndexError::Sqlite`].
    pub fn touch_events(&mut self, ids: &[EventId], at: UnixMs) -> Result<(), IndexError> {
        if ids.len() > MAX_EVENT_IDS {
            return Err(invalid("ids"));
        }
        if ids.is_empty() {
            return Ok(());
        }
        let raws = ids
            .iter()
            .map(|i| raw_event_id(*i))
            .collect::<Result<Vec<_>, _>>()?;
        sql::write_tx(&mut self.conn, "touch events", |w| {
            for id in &raws {
                w.write(sql::TOUCH_EVENT, params![id, at.as_i64()])
                    .map_err(IndexError::sqlite("touch events"))?;
            }
            Ok(())
        })
    }

    /// Start-up recovery: closes every open row as `restart` at `min(updated_at, started_at +
    /// 3,600,000)` and returns how many: [`Index::recover_open_step`] until a step closes fewer than
    /// [`EVENT_BATCH_ROWS`]; then resets the verdicts nobody watched to their end, with
    /// [`Index::crash_window`] and [`Index::reset_unwatched_step`]. A crash costs at most the
    /// heartbeat interval of end-time accuracy, and a close never depends on the wall clock: `now`,
    /// the start of this run, is used for the crash window only. A caller that must not hold the
    /// index for the whole run calls the steps instead.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`]. Rows closed before the failure stay closed.
    pub fn recover_open_events(&mut self, now: UnixMs) -> Result<u64, IndexError> {
        let window = self.crash_window(now)?;
        let mut total = 0u64;
        loop {
            let n = self.recover_open_step()?;
            total = total.saturating_add(n);
            if n < to_u64(EVENT_BATCH_ROWS) {
                break;
            }
        }
        while self.reset_unwatched_step(&window)? == to_u64(EVENT_BATCH_ROWS) {}
        Ok(total)
    }

    /// One step of recovery: **one** write transaction (one lock acquisition) that closes at most
    /// [`EVENT_BATCH_ROWS`] open rows as `restart`, with the verdict `None` unless it was `Real`
    /// (nobody saw how they went on), and how many it closed. Fewer than
    /// [`EVENT_BATCH_ROWS`] (0 included) means no open row is left; 0 writes nothing.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn recover_open_step(&mut self) -> Result<u64, IndexError> {
        // A read first: with nothing open no transaction is begun (and none rolled back).
        if !self.exists(sql::ANY_OPEN_EVENT, None)? {
            return Ok(0);
        }
        let closed = sql::write_tx_opt(&mut self.conn, "recover open events", |w| {
            let n = w
                .write(
                    sql::CLOSE_OPEN_EVENTS,
                    params![EndReason::Restart.code(), to_i64(EVENT_BATCH_ROWS)],
                )
                .map_err(map_write("recover open events"))?;
            // Nothing to close: roll back, so no frame and no generation bump.
            Ok((n > 0).then_some(to_u64(n)))
        })?;
        Ok(closed.unwrap_or(0))
    }

    /// Orphan sweep: closes every open row that is not in `keep` and has not been updated for
    /// [`SWEEP_STALE_MS`] before `now`, as `abandoned`, at `min(updated_at, started_at +
    /// 3,600,000)`, with the verdict `None` unless it was `Real`, and returns how many:
    /// [`Index::sweep_plan`] and [`Index::sweep_step`] to the
    /// end. A row in `keep`, a row updated within the stale window and a closed row are never
    /// touched. `keep` may have any length (it only builds a set): the ADR's keep is the engine's
    /// open ids plus every queued id plus the in-flight ids, up to 65,536 and more, and the caller
    /// must pass all of them (a trimmed `keep` is the W7 race).
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`]. Rows closed before the failure stay closed.
    pub fn sweep_orphan_events(
        &mut self,
        keep: &[EventId],
        now: UnixMs,
    ) -> Result<u64, IndexError> {
        let mut plan = Self::sweep_plan(keep, now);
        let mut total = 0u64;
        while let Some(n) = self.sweep_step(&mut plan)? {
            total = total.saturating_add(n);
        }
        Ok(total)
    }

    /// The plan of one orphan sweep: the ids to keep and the staleness cut-off, fixed now. No I/O.
    #[must_use]
    pub fn sweep_plan(keep: &[EventId], now: UnixMs) -> SweepPlan {
        SweepPlan {
            keep: keep.iter().filter_map(|i| i.as_i64()).collect(),
            cutoff: now.as_i64().saturating_sub(SWEEP_STALE_MS),
            after: 0,
            done: false,
        }
    }

    /// One step of the sweep: reads the next batch of at most [`EVENT_BATCH_ROWS`] stale open rows
    /// and closes those not in the plan's `keep` as `abandoned` in **one** write transaction (none
    /// when the batch has nothing to close). Returns how many it closed, or `None` when the plan is
    /// done. Rows applied, closed or touched between steps are safe: each close re-checks that the
    /// row is still open and still stale.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`]. The plan did not advance; call again.
    pub fn sweep_step(&mut self, plan: &mut SweepPlan) -> Result<Option<u64>, IndexError> {
        if plan.done {
            return Ok(None);
        }
        let candidates = self.stale_open_ids(plan.cutoff, plan.after)?;
        let Some(last) = candidates.last().copied() else {
            plan.done = true;
            return Ok(None);
        };
        let doomed: Vec<i64> = candidates
            .iter()
            .copied()
            .filter(|id| !plan.keep.contains(id))
            .collect();
        let mut closed = 0u64;
        if !doomed.is_empty() {
            closed = sql::write_tx(&mut self.conn, "sweep orphan events", |w| {
                let mut n = 0u64;
                for id in &doomed {
                    let c = w
                        .write(
                            sql::CLOSE_STALE_EVENT,
                            params![id, plan.cutoff, EndReason::Abandoned.code()],
                        )
                        .map_err(map_write("sweep orphan events"))?;
                    n = n.saturating_add(to_u64(c));
                }
                Ok(n)
            })?;
        }
        if candidates.len() < EVENT_BATCH_ROWS {
            plan.done = true;
        }
        plan.after = last;
        Ok(Some(closed))
    }

    fn stale_open_ids(&self, cutoff: i64, after: i64) -> Result<Vec<i64>, IndexError> {
        let op = IndexError::sqlite("sweep orphan events");
        let mut stmt = sql::prepare(&self.conn, sql::STALE_OPEN_EVENTS).map_err(op)?;
        let op = IndexError::sqlite("sweep orphan events");
        let mut rows = stmt
            .query(params![cutoff, after, to_i64(EVENT_BATCH_ROWS)])
            .map_err(op)?;
        let mut out = Vec::new();
        while let Some(row) = rows
            .next()
            .map_err(IndexError::sqlite("sweep orphan events"))?
        {
            out.push(integer(row, 0, 0, "id")?);
        }
        Ok(out)
    }

    /// An id for the next new event: one above the high-water mark `AUTOINCREMENT` keeps in
    /// `sqlite_sequence`, so an id of a stored event (even one since pruned) is never reused. It
    /// is a seed for the engine's counter, not a reservation: calling it twice with no insert
    /// between returns the same id.
    ///
    /// # Errors
    /// [`IndexError::CorruptRow`] when the high-water mark is at `i64::MAX` or is not an integer,
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn next_event_id(&self) -> Result<EventId, IndexError> {
        let seq = {
            let mut stmt = sql::prepare(&self.conn, sql::EVENT_SEQUENCE)
                .map_err(IndexError::sqlite("next event id"))?;
            let mut rows = stmt
                .query([])
                .map_err(IndexError::sqlite("next event id"))?;
            match rows.next().map_err(IndexError::sqlite("next event id"))? {
                None => 0,
                Some(row) => integer(row, 0, 0, "seq")?,
            }
        };
        seq.checked_add(1)
            .and_then(EventId::from_i64)
            .ok_or(corrupt(0, "seq"))
    }

    /// The event with `id`, or `None` when it is unknown or pruned.
    ///
    /// # Errors
    /// [`IndexError::CorruptRow`] for a stored row that breaks an invariant, [`IndexError::Busy`],
    /// [`IndexError::Sqlite`].
    pub fn get_event(&self, id: EventId) -> Result<Option<Event>, IndexError> {
        read_event(&self.conn, raw_event_id(id)?)
    }

    /// Lists the events `filter` selects, newest first (`started_at` descending, ties by id
    /// descending), at most `limit` after `cursor`. `next` is `None` exactly when no further event
    /// matches. The range is the core filter's: an event overlaps when it starts before `to` and
    /// its end is not before `from`; an open event overlaps everything after its start, however
    /// long ago it started (the one-hour start bound that keeps the plan on the index applies to
    /// closed rows only).
    ///
    /// # Errors
    /// [`IndexError::InvalidCursor`] for a cursor that is not exactly one this crate issued
    /// ([`CursorFault::Malformed`](crate::CursorFault::Malformed)) or that was issued for another
    /// camera, kinds or range ([`CursorFault::WrongFilter`](crate::CursorFault::WrongFilter));
    /// [`IndexError::CorruptRow`]; [`IndexError::Busy`]; [`IndexError::Sqlite`].
    pub fn list_events(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> Result<EventPage, IndexError> {
        let after = match cursor {
            Some(c) => cursor::decode_event(filter, c)?,
            None => Position {
                started_at_ms: i64::MAX,
                id: i64::MAX,
            },
        };
        let from = filter.from().map_or(i64::MIN, UnixMs::as_i64);
        let to = filter.to().map_or(i64::MAX, UnixMs::as_i64);
        // Closed rows last at most `MAX_EVENT_DURATION_MS`, so one that overlaps `from` started at
        // or after `from` minus that. With no `from` there is no bound.
        let closed_start_bound = filter.from().map_or(i64::MIN, |f| {
            f.as_i64().saturating_sub(MAX_EVENT_DURATION_MS)
        });
        let mask = i64::from(cursor::kind_mask(filter));
        // One row more than asked tells whether another page follows.
        let fetch = to_i64(limit.get()).saturating_add(1);
        let (started, id) = (after.started_at_ms, after.id);
        let no_filtered = filter.show() == EventShow::Shown;
        let camera = filter.camera().map(CameraId::as_str);
        // The filtered events are so few that they need no start bound.
        let mut items = match (filter.show(), camera) {
            (EventShow::Filtered, Some(camera)) => self.query_events(
                sql::LIST_FILTERED_CAMERA,
                params![camera, to, from, started, id, mask, fetch],
            ),
            (EventShow::Filtered, None) => self.query_events(
                sql::LIST_FILTERED_ALL,
                params![to, from, started, id, mask, fetch],
            ),
            (EventShow::All | EventShow::Shown, Some(camera)) => self.query_events(
                sql::LIST_EVENTS_CAMERA,
                params![
                    camera,
                    closed_start_bound,
                    to,
                    from,
                    started,
                    id,
                    mask,
                    fetch,
                    no_filtered
                ],
            ),
            (EventShow::All | EventShow::Shown, None) => self.query_events(
                sql::LIST_EVENTS_ALL,
                params![
                    closed_start_bound,
                    to,
                    from,
                    started,
                    id,
                    mask,
                    fetch,
                    no_filtered
                ],
            ),
        }?;
        let more = items.len() > limit.get();
        items.truncate(limit.get());
        let next = match (more, items.last()) {
            (true, Some(last)) => Some(cursor::encode_event(
                filter,
                Position {
                    started_at_ms: last.started_at().as_i64(),
                    id: raw_event_id(last.id())?,
                },
            )?),
            _ => None,
        };
        Ok(EventPage::new(items, next))
    }

    /// The events a listing statement selects; its `LIMIT` bounds them.
    fn query_events(
        &self,
        stmt: sql::ReadSql,
        params: impl rusqlite::Params,
    ) -> Result<Vec<Event>, IndexError> {
        let op = || IndexError::sqlite("list events");
        let mut stmt = sql::prepare(&self.conn, stmt).map_err(op())?;
        let mut rows = stmt.query(params).map_err(op())?;
        let mut items = Vec::new();
        while let Some(row) = rows.next().map_err(op())? {
            items.push(decode_event(row)?);
        }
        Ok(items)
    }

    /// Repairs `event_counts` against the real counts, in **one** `BEGIN IMMEDIATE` transaction
    /// (the comparison and every repair under one write lock, so another process's commit cannot
    /// slip between the scan and the fix). It is an explicit start-up call made by `serve` before
    /// the recorders and the events writer start; it is never part of [`Index::open`], so a CLI
    /// process never pays the scan or takes the write lock.
    ///
    /// # Errors
    /// [`IndexError::Sqlite`] (not busy). A busy database is not an error: it is
    /// [`CountRepair::Busy`] and nothing changed.
    pub fn repair_event_counts(&mut self) -> Result<CountRepair, IndexError> {
        let out = sql::write_tx_opt(&mut self.conn, "repair event counts", |w| {
            let op = IndexError::sqlite("repair event counts");
            let a = w.write(sql::REPAIR_COUNTS_UPSERT, []).map_err(op)?;
            let op = IndexError::sqlite("repair event counts");
            let b = w.write(sql::REPAIR_COUNTS_ZERO, []).map_err(op)?;
            let n = a.saturating_add(b);
            // Nothing wrong: roll back, so nothing is written (no frame, no generation bump).
            Ok((n > 0).then_some(to_u64(n)))
        });
        match out {
            Ok(Some(n)) => Ok(CountRepair::Repaired(n)),
            Ok(None) => Ok(CountRepair::Unchanged),
            Err(IndexError::Busy { .. }) => Ok(CountRepair::Busy),
            Err(e) => Err(e),
        }
    }

    /// Every camera with events (`n > 0`) after `after` and its count, by camera id, at most
    /// [`MAX_COUNT_ROWS`]; the flag is true when there were more.
    pub(crate) fn event_counts(
        &self,
        after: &str,
    ) -> Result<(Vec<(String, u64)>, bool), IndexError> {
        let op = || IndexError::sqlite("read event counts");
        let mut stmt = sql::prepare(&self.conn, sql::EVENT_COUNTS).map_err(op())?;
        let mut rows = stmt
            .query(params![to_i64(MAX_COUNT_ROWS.saturating_add(1)), after])
            .map_err(op())?;
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(op())? {
            let camera = match row.get_ref(0) {
                Ok(ValueRef::Text(t)) => std::str::from_utf8(t)
                    .ok()
                    .and_then(|s| CameraId::new(s).ok())
                    .ok_or(corrupt(0, "camera_id"))?,
                Ok(_) => return Err(corrupt(0, "camera_id")),
                Err(e) => return Err(op()(e)),
            };
            out.push((camera.as_str().to_owned(), count_col(row, 1)?));
        }
        let truncated = out.len() > MAX_COUNT_ROWS;
        out.truncate(MAX_COUNT_ROWS);
        Ok((out, truncated))
    }

    /// The live `event_counts` row of one camera (0 when it has none): a primary-key lookup.
    pub(crate) fn live_event_count(&self, camera: &str) -> Result<u64, IndexError> {
        let op = || IndexError::sqlite("read event count");
        let mut stmt = sql::prepare(&self.conn, sql::LIVE_EVENT_COUNT).map_err(op())?;
        let mut rows = stmt.query([camera]).map_err(op())?;
        match rows.next().map_err(op())? {
            Some(row) => count_col(row, 0),
            None => Ok(0),
        }
    }

    /// A one-row `SELECT EXISTS (...)` read: whether it found something.
    pub(crate) fn exists(
        &self,
        stmt: sql::ReadSql,
        camera: Option<&str>,
    ) -> Result<bool, IndexError> {
        let op = IndexError::sqlite("check events");
        let v: i64 = match camera {
            Some(c) => sql::query_row(&self.conn, stmt, [c], |r| r.get(0)),
            None => sql::query_row(&self.conn, stmt, [], |r| r.get(0)),
        }
        .map_err(op)?;
        Ok(v != 0)
    }

    /// Deletes up to `limit` rows by `stmt` (`?1` camera, `?2` limit) in their own transaction;
    /// returns how many went. Callers check with a read first, so a transaction that deletes
    /// nothing (rolled back) is a lost race, not the normal case.
    pub(crate) fn delete_batch(
        &mut self,
        stmt: &'static str,
        camera: &str,
        limit: usize,
    ) -> Result<usize, IndexError> {
        let n = sql::write_tx_opt(&mut self.conn, "prune events", |w| {
            let n = w
                .write(stmt, params![camera, to_i64(limit)])
                .map_err(IndexError::sqlite("prune events"))?;
            Ok((n > 0).then_some(n))
        })?;
        Ok(n.unwrap_or(0))
    }
}
