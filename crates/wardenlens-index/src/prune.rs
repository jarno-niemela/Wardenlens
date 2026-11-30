//! Event retention (ADR 0007 section 8, rules 1 to 3): [`Index::prune_plan`] and
//! [`Index::prune_step`], and [`Index::prune_events`] as the loop over them.
//!
//! A run reads `event_counts` **once** ([`Index::prune_plan`], 0.4 ms, never a scan of `events`),
//! then each [`Index::prune_step`] runs **at most one delete statement of at most 250 rows in its
//! own write transaction** (one lock acquisition), through the indexed path. The caller that shares
//! the index (the cli's `Mutex<Index>`) takes the lock per step, so a recorder's insert waits for
//! one statement and never for a run; the whole-run function holds `&mut Index` throughout and is
//! for tests and tools. A camera's loop stops as soon as a statement deletes fewer rows than its
//! `LIMIT`, so a camera that cannot give up its quota (open rows are never pruned) cannot spin,
//! and nothing re-reads the counts within the run.
//!
//! 1. Recording rule: closed events that ended before the camera's oldest remaining segment.
//! 2. Per-camera cap: the oldest closed rows beyond `PrunePolicy::max_rows_per_camera`.
//! 3. Global backstop: at most `BACKSTOP_ROWS` rows in all, lowering the largest cameras first
//!    (`wardenlens_core::events::backstop_cuts`).
//!
//! **Quotas are fixed by the plan.** Rows inserted between steps are never over-deleted: a step
//! deletes at most what is left of its camera's quota, whatever the table now holds. There is no
//! age rule: nothing here depends on the wall clock, so no clock error can delete history.

use wardenlens_core::events::{BACKSTOP_ROWS, PrunePolicy, PruneReport, backstop_cuts};
use wardenlens_core::time::UnixMs;

use crate::error::IndexError;
use crate::events::EVENT_BATCH_ROWS;
use crate::{Index, sql};

/// What a whole run did: core's report and whether the counts read was cut short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneRun {
    /// Rows deleted, by rule.
    pub report: PruneReport,
    /// True when more cameras than one run reads had events: the cameras after the limit (by
    /// camera id) were not pruned in this run. Not silent: the caller logs it.
    pub counts_truncated: bool,
}

/// One camera's quotas once rule 1 is done.
#[derive(Debug, Clone, Copy)]
struct Quota {
    cap_left: u64,
    backstop_left: u64,
}

/// A camera's oldest segment start, as far as this run has read it.
#[derive(Debug, Clone, Copy)]
enum Seg {
    Unread,
    NoSegments,
    At(i64),
}

/// What one pass of the step loop did.
enum Moved {
    /// A statement deleted rows; the report says which rule's.
    Wrote(PruneReport),
    /// The plan moved on without a write.
    Passed,
}

#[derive(Debug, Clone)]
enum Phase {
    /// Rule 1 at camera `cam`; `oldest` is the camera's oldest segment start once read.
    Recording {
        cam: usize,
        oldest: Seg,
    },
    /// Rules 2 and 3 at camera `cam`.
    Cutting {
        cam: usize,
        quotas: Vec<Quota>,
    },
    Done,
}

/// The state of one retention run between [`Index::prune_step`] calls.
#[derive(Debug, Clone)]
pub struct PrunePlan {
    counts: Vec<(String, u64)>,
    truncated: bool,
    cap: u64,
    backstop: u64,
    phase: Phase,
}

impl PrunePlan {
    /// True when the counts read was cut short (see [`PruneRun::counts_truncated`]).
    #[must_use]
    pub fn counts_truncated(&self) -> bool {
        self.truncated
    }

    /// Computes every camera's quotas from the counts as rule 1 left them.
    fn quotas(&self) -> Vec<Quota> {
        let cap_cuts: Vec<u64> = self
            .counts
            .iter()
            .map(|(_, n)| n.saturating_sub(self.cap))
            .collect();
        let after_cap: Vec<u64> = self
            .counts
            .iter()
            .zip(&cap_cuts)
            .map(|((_, n), c)| n.saturating_sub(*c))
            .collect();
        let backstop = backstop_cuts(&after_cap, self.backstop);
        cap_cuts
            .iter()
            .zip(&backstop)
            .map(|(c, b)| Quota {
                cap_left: *c,
                backstop_left: *b,
            })
            .collect()
    }
}

fn to_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

impl Index {
    /// Runs retention once: [`Index::prune_step`] to the end. An open event is never pruned. `now`
    /// is not used (see the module docs: no age rule).
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`], [`IndexError::CorruptRow`] for a damaged
    /// counter row. Statements that ran before the failure stay committed (each is its own
    /// transaction), so a failed run is a smaller run and the next one finishes it.
    pub fn prune_events(
        &mut self,
        policy: &PrunePolicy,
        now: UnixMs,
    ) -> Result<PruneReport, IndexError> {
        Ok(self.prune_events_run(policy, now)?.report)
    }

    /// [`Index::prune_events`] that also says whether the counts read was cut short.
    ///
    /// # Errors
    /// As [`Index::prune_events`].
    pub fn prune_events_run(
        &mut self,
        policy: &PrunePolicy,
        _now: UnixMs,
    ) -> Result<PruneRun, IndexError> {
        self.prune_with_backstop(*policy, BACKSTOP_ROWS)
    }

    /// The run with the backstop as a parameter, so a test can reach rule 3 without a million rows.
    /// Production passes [`BACKSTOP_ROWS`] only.
    pub(crate) fn prune_with_backstop(
        &mut self,
        policy: PrunePolicy,
        backstop_rows: u64,
    ) -> Result<PruneRun, IndexError> {
        let mut plan = self.prune_plan_with_backstop(policy, backstop_rows)?;
        let mut report = PruneReport::default();
        while let Some(d) = self.prune_step(&mut plan)? {
            report.recording_rule = report.recording_rule.saturating_add(d.recording_rule);
            report.camera_cap = report.camera_cap.saturating_add(d.camera_cap);
            report.backstop = report.backstop.saturating_add(d.backstop);
        }
        Ok(PruneRun {
            report,
            counts_truncated: plan.truncated,
        })
    }

    /// The plan of one retention run: the one read of `event_counts`. Read-only, no lock beyond
    /// the read.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`], [`IndexError::CorruptRow`].
    pub fn prune_plan(&self, policy: &PrunePolicy) -> Result<PrunePlan, IndexError> {
        self.prune_plan_with_backstop(*policy, BACKSTOP_ROWS)
    }

    pub(crate) fn prune_plan_with_backstop(
        &self,
        policy: PrunePolicy,
        backstop: u64,
    ) -> Result<PrunePlan, IndexError> {
        let (counts, truncated) = self.event_counts()?;
        Ok(PrunePlan {
            counts,
            truncated,
            cap: u64::from(policy.max_rows_per_camera()),
            backstop,
            phase: Phase::Recording {
                cam: 0,
                oldest: Seg::Unread,
            },
        })
    }

    /// One step: **at most one** delete statement of at most [`EVENT_BATCH_ROWS`] rows, in its own
    /// write transaction, and the rows it deleted by rule (exactly one field is non-zero). Cameras
    /// that need no write (no segments, nothing to delete) are passed over by reads inside the same
    /// call. `None` when the run is done. Rows inserted, closed or deleted between steps are safe:
    /// the plan's quotas are fixed, and a camera's loop still stops at its first short statement.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`]. The plan did not advance past the failed
    /// statement; call again to retry it.
    pub fn prune_step(&mut self, plan: &mut PrunePlan) -> Result<Option<PruneReport>, IndexError> {
        loop {
            let moved = match plan.phase.clone() {
                Phase::Done => return Ok(None),
                Phase::Recording { cam, oldest } => self.step_recording(plan, cam, oldest)?,
                Phase::Cutting { cam, quotas } => self.step_cutting(plan, cam, quotas)?,
            };
            if let Moved::Wrote(r) = moved {
                return Ok(Some(r));
            }
        }
    }

    fn step_recording(
        &mut self,
        plan: &mut PrunePlan,
        cam: usize,
        oldest: Seg,
    ) -> Result<Moved, IndexError> {
        let Some((camera, _)) = plan.counts.get(cam).cloned() else {
            plan.phase = Phase::Cutting {
                cam: 0,
                quotas: plan.quotas(),
            };
            return Ok(Moved::Passed);
        };
        let oldest = match oldest {
            Seg::Unread => match self.oldest_segment_start(&camera)? {
                Some(o) => Seg::At(o),
                None => Seg::NoSegments,
            },
            known => known,
        };
        let next_camera = Phase::Recording {
            cam: cam.saturating_add(1),
            oldest: Seg::Unread,
        };
        // A camera without segments does not match (a new camera or a stopped recorder does not
        // wipe its events).
        let Seg::At(bound) = oldest else {
            plan.phase = next_camera;
            return Ok(Moved::Passed);
        };
        let d = self.delete_batch(
            sql::PRUNE_BEFORE_SEGMENT,
            &camera,
            Some(bound),
            EVENT_BATCH_ROWS,
        )?;
        plan.phase = if d < EVENT_BATCH_ROWS {
            next_camera
        } else {
            Phase::Recording { cam, oldest }
        };
        if d == 0 {
            return Ok(Moved::Passed);
        }
        // The counts were read once: keep them in step with what rule 1 deleted.
        if let Some((_, n)) = plan.counts.get_mut(cam) {
            *n = n.saturating_sub(to_u64(d));
        }
        let mut r = PruneReport::default();
        r.recording_rule = to_u64(d);
        Ok(Moved::Wrote(r))
    }

    fn step_cutting(
        &mut self,
        plan: &mut PrunePlan,
        cam: usize,
        mut quotas: Vec<Quota>,
    ) -> Result<Moved, IndexError> {
        let (Some((camera, _)), Some(q)) = (plan.counts.get(cam), quotas.get(cam).copied()) else {
            plan.phase = Phase::Done;
            return Ok(Moved::Passed);
        };
        let camera = camera.clone();
        let cap_stage = q.cap_left > 0;
        let left = if cap_stage {
            q.cap_left
        } else {
            q.backstop_left
        };
        if left == 0 {
            plan.phase = Phase::Cutting {
                cam: cam.saturating_add(1),
                quotas,
            };
            return Ok(Moved::Passed);
        }
        let limit = usize::try_from(left).map_or(EVENT_BATCH_ROWS, |l| l.min(EVENT_BATCH_ROWS));
        let d = self.delete_batch(sql::PRUNE_OLDEST_CLOSED, &camera, None, limit)?;
        let d64 = to_u64(d);
        let mut next = q;
        if cap_stage {
            next.cap_left = left.saturating_sub(d64);
        } else {
            next.backstop_left = left.saturating_sub(d64);
        }
        if d < limit {
            // Nothing older and closed is left: this camera has nothing more to give.
            next = Quota {
                cap_left: 0,
                backstop_left: 0,
            };
        }
        if let Some(slot) = quotas.get_mut(cam) {
            *slot = next;
        }
        plan.phase = Phase::Cutting { cam, quotas };
        if d == 0 {
            return Ok(Moved::Passed);
        }
        let mut r = PruneReport::default();
        if cap_stage {
            r.camera_cap = d64;
        } else {
            r.backstop = d64;
        }
        Ok(Moved::Wrote(r))
    }
}
