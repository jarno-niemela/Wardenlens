//! Start-up after a crash: the verdicts that nobody watched to their end (ADR 0017 section 6 and
//! ADR 0019 section 4; ticket #819).
//!
//! The engine keeps a closed `motion` event for [`KEEP_MS`] and may still take a `filtered` back in
//! that time. A crash loses that, so a filtered event that closed so shortly before it is shown
//! again. Which ones these are is told by the stored times: [`Index::crash_window`], called once,
//! then [`Index::reset_unwatched_step`] until it changes fewer than [`EVENT_BATCH_ROWS`] rows.
//!
//! **The time is stored** in the one row of `event_recovery`, before the first reset, as unfinished;
//! the transaction of the last reset marks it finished. So dying between two steps is safe: the
//! next start goes on with the same window, whatever this run has recorded in the meantime and
//! whichever filtered ends the resets took away. A finished time opens no window by itself. It stays
//! as one more stored time, or each start without newer recordings would find the newest filtered
//! event gone and show the one before it. A row that is not exactly what [`Recovery::write`] stores
//! is damaged, and then every filtered event is shown.
//!
//! What is left: a run that cannot even write that row but records, and then dies.

use rusqlite::types::Value;
use rusqlite::{OptionalExtension as _, params};
use wardenlens_core::events::MAX_HOLD_MS;
use wardenlens_core::time::UnixMs;

use crate::error::IndexError;
use crate::events::EVENT_BATCH_ROWS;
use crate::{Index, sql};

/// How long the engine keeps an event after its close (ADR 0017 section 6, "After the close").
const KEEP_MS: i64 = 30_000;

/// `ended_at` is when the motion stopped and the close comes `hold` later. Only the present setting
/// is known here, not the one of the run that crashed, so this is the longest one allowed. It also
/// covers a short event that waited for the engine's open limit: it closes up to 40 s after its end
/// whatever `hold` is.
const HOLD_MS: i64 = 60_000;
const _: () = assert!(MAX_HOLD_MS == 60_000);

/// How much later the close can come when the video analysis is a source: the event waits for lost
/// video, 125 s (ADR 0019 section 4), plus 2 s when a blind stretch is followed by silence.
const LOST_VIDEO_MS: i64 = 127_000;

/// Which filtered events closed so shortly before the last run ended that a verdict on them could
/// still have changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrashWindow {
    /// The newest stored time of that run; `None` when it is not known.
    newest: Option<UnixMs>,
}

impl CrashWindow {
    /// The window has the events that ended after the first instant, and after the second those with
    /// the video analysis among their sources. All events when the time is not known.
    fn after(self) -> (i64, i64) {
        let after = self.newest.map_or(i64::MIN, |t| {
            t.as_i64().saturating_sub(KEEP_MS).saturating_sub(HOLD_MS)
        });
        (after, after.saturating_sub(LOST_VIDEO_MS))
    }
}

/// The row of `event_recovery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Recovery {
    pub(crate) newest: Option<UnixMs>,
    pub(crate) unfinished: bool,
}

/// What the table has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stored {
    Nothing,
    Damaged,
    Row(Recovery),
}

impl Recovery {
    /// Depends on both values, so that damage to one column does not pass for another time.
    pub(crate) fn seal(self) -> i64 {
        let time = self.newest.map_or(0, UnixMs::as_i64);
        !time
            .saturating_mul(2)
            .saturating_add(i64::from(self.unfinished))
    }

    fn read(index: &Index) -> Result<Stored, IndexError> {
        let row = sql::query_row(&index.conn, sql::EVENT_RECOVERY, [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()
        .map_err(IndexError::sqlite("read event recovery"))?;
        Ok(row.map_or(Stored::Nothing, |row| {
            Self::decode(&row).map_or(Stored::Damaged, Stored::Row)
        }))
    }

    /// `None` when the row is damaged.
    pub(crate) fn decode(row: &(Value, Value, Value)) -> Option<Self> {
        let newest = match row.0 {
            Value::Null => None,
            Value::Integer(t) => Some(UnixMs::new(t).ok()?),
            _ => return None,
        };
        let unfinished = match row.1 {
            Value::Integer(0) => false,
            Value::Integer(1) => true,
            _ => return None,
        };
        let this = Self { newest, unfinished };
        (row.2 == Value::Integer(this.seal())).then_some(this)
    }

    fn write(self, w: &sql::WriteTx<'_>, op: &'static str) -> Result<(), IndexError> {
        let newest = self.newest.map(UnixMs::as_i64);
        w.write(
            sql::SET_EVENT_RECOVERY,
            params![newest, self.unfinished, self.seal()],
        )
        .map(|_| ())
        .map_err(IndexError::sqlite(op))
    }
}

impl Index {
    /// The window of a recovery that did not finish, if there is one, else the window before the
    /// **newest stored time**: the latest end of any segment or filtered event, or the time of the
    /// last recovery, that is not after `started`, the start of this run. What was stored later was
    /// recorded by this run (the recorders do not wait for the event store) and would move the
    /// window past the crash. With nothing stored before `started`, for example because the clock is
    /// far behind, or with a damaged or later time of an unfinished recovery, the time of the crash is
    /// unknown and the window has every event.
    ///
    /// Call it before the first reset. When there is something to reset it stores the window as
    /// unfinished, in one write transaction; otherwise it writes nothing.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn crash_window(&mut self, started: UnixMs) -> Result<CrashWindow, IndexError> {
        let stored = Recovery::read(self)?;
        let past = |t: &UnixMs| *t <= started;
        let newest = match stored {
            // An unfinished time counts as a stored time too, so it is never later than the newest
            // one: it is the earlier of the two windows.
            Stored::Row(r) if r.unfinished => r.newest.filter(past),
            Stored::Damaged => None,
            Stored::Row(r) => self.newest_stored_time(started)?.max(r.newest.filter(past)),
            Stored::Nothing => self.newest_stored_time(started)?,
        };
        let window = CrashWindow { newest };
        let unfinished = Recovery {
            newest,
            unfinished: true,
        };
        if stored != Stored::Row(unfinished) && self.any_unwatched(window)? {
            let op = "store the crash window";
            sql::write_tx(&mut self.conn, op, |w| unfinished.write(w, op))?;
        }
        Ok(window)
    }

    fn newest_stored_time(&self, started: UnixMs) -> Result<Option<UnixMs>, IndexError> {
        let newest: Option<i64> = sql::query_row(
            &self.conn,
            sql::NEWEST_STORED_TIME,
            [started.as_i64()],
            |r| r.get(0),
        )
        .map_err(IndexError::sqlite("read newest stored time"))?;
        // A time out of range is no time: the window then has every event.
        Ok(newest.and_then(|t| UnixMs::new(t).ok()))
    }

    fn any_unwatched(&self, window: CrashWindow) -> Result<bool, IndexError> {
        sql::query_row(&self.conn, sql::ANY_UNWATCHED, window.after(), |r| r.get(0))
            .map_err(IndexError::sqlite("look for unwatched verdicts"))
    }

    /// One step: at most one write transaction, in which at most [`EVENT_BATCH_ROWS`] pending
    /// events, open or closed, and filtered events of `window` get the verdict `None`; and how many
    /// did. Fewer than [`EVENT_BATCH_ROWS`] means none is left, and the same transaction marks the
    /// stored window finished. Without an unfinished one, which [`Index::crash_window`] stores,
    /// nothing is done. Open filtered events are not looked at: [`Index::recover_open_step`] comes
    /// before the first step and settles them.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn reset_unwatched_step(&mut self, window: &CrashWindow) -> Result<u64, IndexError> {
        let op = "reset unwatched verdicts";
        // A read first: with no unfinished window there was nothing to reset, or it is done, and no
        // transaction is begun.
        if matches!(
            Recovery::read(self)?,
            Stored::Nothing
                | Stored::Row(Recovery {
                    unfinished: false,
                    ..
                })
        ) {
            return Ok(0);
        }
        let (after, after_analysis) = window.after();
        let finished = Recovery {
            newest: window.newest,
            unfinished: false,
        };
        let limit = i64::try_from(EVENT_BATCH_ROWS).unwrap_or(i64::MAX);
        let changed = sql::write_tx(&mut self.conn, op, |w| {
            let changed = w
                .write(sql::RESET_UNWATCHED, params![after, after_analysis, limit])
                .map_err(IndexError::sqlite(op))?;
            if changed < EVENT_BATCH_ROWS {
                finished.write(w, op)?;
            }
            Ok(changed)
        })?;
        Ok(u64::try_from(changed).unwrap_or(u64::MAX))
    }
}
