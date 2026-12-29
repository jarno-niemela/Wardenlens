//! What a start of the service does to the stored sessions (ADR 0020 section 1; ticket #877): the
//! configured limits are applied to the rows once, so that `expires_at_ms` alone says when a
//! session ends.

use wardenlens_core::session::SessionLimits;
use wardenlens_core::time::UnixMs;

use crate::auth::delete_ended;
use crate::error::IndexError;
use crate::{Index, sql};

/// The idle default of the versions before #877 (12 h), which only their own code applied.
const OLD_DEFAULT_IDLE_MS: i64 = 43_200_000;
/// The absolute default of those versions (7 days): what `expires_at_ms` holds in their rows.
const OLD_DEFAULT_ABSOLUTE_MS: i64 = 604_800_000;

/// How a start treats the rows that an earlier version wrote under its defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldSessions {
    /// No session limit is configured: a row that the former 12 h idle default had ended is
    /// deleted, or the new default would bring it back.
    EndByOldDefaults,
    /// A limit is configured, and it applies to old and new rows alike.
    AsConfigured,
}

fn millis(d: wardenlens_core::time::DurationMs) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

impl Index {
    /// Applies the limits to every stored session, in one transaction: ends the old rows as `old`
    /// says, lowers each end to what `limits` allow (never raises one: only a use does) and
    /// deletes the ended rows. Returns how many sessions were deleted. When no row changes nothing
    /// is committed, so a start with nothing to do also works on a full disk.
    ///
    /// `now` is `None` when the wall clock is outside the supported range. Then nothing is known
    /// to have ended and the ends are only lowered.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`].
    pub fn apply_session_limits(
        &mut self,
        now: Option<UnixMs>,
        limits: &SessionLimits,
        old: OldSessions,
    ) -> Result<u64, IndexError> {
        const OP: &str = "apply session limits";
        let mut removed = 0;
        sql::write_tx_opt(&mut self.conn, OP, |w| {
            let mut deleted = 0;
            // Before the ends are lowered: afterwards an old row no longer looks like one.
            if let (Some(now), OldSessions::EndByOldDefaults) = (now, old) {
                let cutoff = now.as_i64().saturating_sub(OLD_DEFAULT_IDLE_MS);
                deleted = w
                    .write(
                        sql::DELETE_ENDED_BY_OLD_DEFAULTS,
                        [OLD_DEFAULT_ABSOLUTE_MS, cutoff],
                    )
                    .map_err(IndexError::sqlite(OP))?;
            }
            let mut lowered = w
                .write(sql::LOWER_TO_IDLE_LIMIT, [millis(limits.idle())])
                .map_err(IndexError::sqlite(OP))?;
            if let Some(absolute) = limits.absolute() {
                let n = w
                    .write(sql::LOWER_TO_ABSOLUTE_LIMIT, [millis(absolute)])
                    .map_err(IndexError::sqlite(OP))?;
                lowered = lowered.saturating_add(n);
            }
            let ended = now.map_or(Ok(0), |now| delete_ended(w, now, OP))?;
            removed = ended.saturating_add(u64::try_from(deleted).unwrap_or(u64::MAX));
            Ok((removed > 0 || lowered > 0).then_some(()))
        })?;
        Ok(removed)
    }
}
