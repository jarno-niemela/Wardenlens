//! Event retention (ADR 0007 section 8, rules 1 to 3): `Index::prune_events`.
//!
//! A run reads `event_counts` **once** (0.4 ms, never a scan of `events`), computes in memory and
//! outside any lock what each camera gives up, then executes each camera's deletes through the
//! indexed path, **at most 250 rows per statement and each statement its own transaction** (one
//! lock acquisition, so the writer's batches run between statements). A camera's loop stops as soon
//! as a statement deletes fewer rows than its `LIMIT`, so a camera that cannot give up its quota
//! (open rows are never pruned) cannot spin, and nothing re-reads the counts within the run.
//!
//! 1. Recording rule: closed events that ended before the camera's oldest remaining segment.
//! 2. Per-camera cap: the oldest closed rows beyond `PrunePolicy::max_rows_per_camera`.
//! 3. Global backstop: at most `BACKSTOP_ROWS` rows in all, lowering the largest cameras first
//!    (`wardenlens_core::events::backstop_cuts`).
//!
//! There is no age rule: nothing here depends on the wall clock, so no clock error can delete
//! history.

use wardenlens_core::events::{BACKSTOP_ROWS, PrunePolicy, PruneReport, backstop_cuts};
use wardenlens_core::time::UnixMs;

use crate::error::IndexError;
use crate::events::EVENT_BATCH_ROWS;
use crate::{Index, sql};

impl Index {
    /// Runs retention once: rules 1 to 3 in that order, returning how many rows each deleted. An
    /// open event is never pruned. `now` is not used (see the module docs: no age rule).
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`], [`IndexError::CorruptRow`] for a damaged
    /// counter row. Statements that ran before the failure stay committed (each is its own
    /// transaction), so a failed run is a smaller run and the next one finishes it.
    pub fn prune_events(
        &mut self,
        policy: &PrunePolicy,
        _now: UnixMs,
    ) -> Result<PruneReport, IndexError> {
        self.prune_with_backstop(*policy, BACKSTOP_ROWS)
    }

    /// [`Index::prune_events`] with the backstop as a parameter, so a test can reach rule 3 without
    /// a million rows. Production passes [`BACKSTOP_ROWS`] only.
    pub(crate) fn prune_with_backstop(
        &mut self,
        policy: PrunePolicy,
        backstop_rows: u64,
    ) -> Result<PruneReport, IndexError> {
        let mut report = PruneReport::default();
        let mut counts = self.event_counts()?;
        // Rule 1, per camera. A camera without segments does not match (a new camera or a stopped
        // recorder does not wipe its events).
        for (camera, n) in &mut counts {
            let Some(oldest) = self.oldest_segment_start(camera)? else {
                continue;
            };
            let mut deleted = 0u64;
            loop {
                let d = self.delete_batch(
                    sql::PRUNE_BEFORE_SEGMENT,
                    camera,
                    Some(oldest),
                    EVENT_BATCH_ROWS,
                )?;
                deleted = deleted.saturating_add(u64::try_from(d).unwrap_or(u64::MAX));
                if d < EVENT_BATCH_ROWS {
                    break;
                }
            }
            report.recording_rule = report.recording_rule.saturating_add(deleted);
            // The counts were read once: keep them in step with what rule 1 just deleted.
            *n = n.saturating_sub(deleted);
        }
        // Rules 2 and 3: the quotas, from the one read of the counts.
        let cap = u64::from(policy.max_rows_per_camera());
        let cap_cuts: Vec<u64> = counts.iter().map(|(_, n)| n.saturating_sub(cap)).collect();
        let after_cap: Vec<u64> = counts
            .iter()
            .zip(&cap_cuts)
            .map(|((_, n), c)| n.saturating_sub(*c))
            .collect();
        let backstop = backstop_cuts(&after_cap, backstop_rows);
        for (((camera, _), cap_cut), backstop_cut) in counts.iter().zip(&cap_cuts).zip(&backstop) {
            let d = self.cut(camera, *cap_cut)?;
            report.camera_cap = report.camera_cap.saturating_add(d.0);
            if d.1 {
                continue; // nothing older and closed is left: the backstop has nothing to take either
            }
            let d = self.cut(camera, *backstop_cut)?;
            report.backstop = report.backstop.saturating_add(d.0);
        }
        Ok(report)
    }

    /// Deletes up to `quota` of the camera's oldest closed rows, 250 per statement. Returns how many
    /// went and whether a statement deleted fewer rows than its `LIMIT` (nothing older is left).
    fn cut(&mut self, camera: &str, quota: u64) -> Result<(u64, bool), IndexError> {
        let mut left = quota;
        let mut done = 0u64;
        while left > 0 {
            let limit = usize::try_from(left).map_or(EVENT_BATCH_ROWS, |l| l.min(EVENT_BATCH_ROWS));
            let d = self.delete_batch(sql::PRUNE_OLDEST_CLOSED, camera, None, limit)?;
            let d64 = u64::try_from(d).unwrap_or(u64::MAX);
            done = done.saturating_add(d64);
            left = left.saturating_sub(d64);
            if d < limit {
                return Ok((done, left > 0));
            }
        }
        Ok((done, false))
    }
}
