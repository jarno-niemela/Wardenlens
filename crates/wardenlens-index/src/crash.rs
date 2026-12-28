//! Start-up after a crash: the verdicts that nobody watched to their end (ADR 0017 section 6 and
//! ADR 0019 section 4; ticket #819).
//!
//! The engine keeps a closed `motion` event for [`KEEP_MS`] and may still take a `filtered` back in
//! that time. A crash loses that, so a filtered event that closed so shortly before it is shown
//! again. Which ones these are is told by the stored times: [`Index::crash_window`], read once,
//! then [`Index::reset_unwatched_step`] until it changes fewer than [`EVENT_BATCH_ROWS`] rows.
//!
//! Dying between two steps is safe: a row changes in one transaction, and the next start finds the
//! rest. Its window starts no later, because a reset can only take the newest filtered end away.

use rusqlite::params;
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
/// still have changed: those that ended after these instants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrashWindow {
    after: i64,
    /// The same for events with the video analysis among their sources.
    after_analysis: i64,
}

impl Index {
    /// The window before the **newest stored time**: the latest end of any segment or filtered event
    /// that is not after `started`, the start of this run. What was stored later was recorded by this
    /// run (the recorders do not wait for the event store) and would move the window past the crash.
    /// With nothing stored before `started`, for example because the clock is far behind, the time of
    /// the crash is unknown and the window has every event. Read it before the first reset. No write.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn crash_window(&self, started: UnixMs) -> Result<CrashWindow, IndexError> {
        let newest: Option<i64> = sql::query_row(
            &self.conn,
            sql::NEWEST_STORED_TIME,
            [started.as_i64()],
            |r| r.get(0),
        )
        .map_err(IndexError::sqlite("read newest stored time"))?;
        let after = newest.map_or(i64::MIN, |t| {
            t.saturating_sub(KEEP_MS).saturating_sub(HOLD_MS)
        });
        Ok(CrashWindow {
            after,
            after_analysis: after.saturating_sub(LOST_VIDEO_MS),
        })
    }

    /// One step: at most one write transaction, in which at most [`EVENT_BATCH_ROWS`] pending
    /// events, open or closed, and filtered events of `window` get the verdict `None`; and how many
    /// did. Fewer than [`EVENT_BATCH_ROWS`] means none is left; 0 writes nothing. Open filtered
    /// events are not looked at: [`Index::recover_open_step`] comes first and settles them.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn reset_unwatched_step(&mut self, window: &CrashWindow) -> Result<u64, IndexError> {
        let op = "reset unwatched verdicts";
        let CrashWindow {
            after,
            after_analysis,
        } = *window;
        // A read first: with nothing to reset no transaction is begun.
        let any: bool = sql::query_row(
            &self.conn,
            sql::ANY_UNWATCHED,
            [after, after_analysis],
            |r| r.get(0),
        )
        .map_err(IndexError::sqlite(op))?;
        if !any {
            return Ok(0);
        }
        let limit = i64::try_from(EVENT_BATCH_ROWS).unwrap_or(i64::MAX);
        let changed = sql::write_tx(&mut self.conn, op, |w| {
            w.write(sql::RESET_UNWATCHED, params![after, after_analysis, limit])
                .map_err(IndexError::sqlite(op))
        })?;
        Ok(u64::try_from(changed).unwrap_or(u64::MAX))
    }
}
