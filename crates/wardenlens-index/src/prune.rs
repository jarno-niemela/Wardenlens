//! Event retention (ADR 0007 section 8, rules 1 to 3, and rule 0 of ADR 0017 section 6): [`Index::prune_plan`] and
//! [`Index::prune_step`], and [`Index::prune_events`] as the loop over them.
//!
//! A run reads `event_counts` **once** ([`Index::prune_plan`], 0.4 ms, never a scan of `events`),
//! then each [`Index::prune_step`] begins **at most one write transaction, a delete of at most 250
//! rows** (one lock acquisition), through the indexed path. The caller that shares the index (the
//! cli's `Mutex<Index>`) takes the lock per step, so a recorder's insert waits for one statement and
//! never for a run. The whole-run function holds `&mut Index` throughout and is for tests and tools.
//!
//! **What a step may read.** A write transaction is begun only after a cheap indexed read showed
//! there is something to delete (a transaction that deletes nothing is a rollback that costs a
//! lock), so a step is: some reads, then at most one delete. A step passes over at most
//! [`STEP_READS`] cameras by reads alone and then returns an all-zero report ("progress, call
//! again"), so one call is bounded whatever the number of cameras. `None` means the run is done.
//!
//! 0. Filtered events: the closed ones of a camera beyond its 20 newest by start and id. The delete
//!    counts them itself, every time, so rows that arrive or go between steps need no quota.
//! 1. Recording rule: closed events that ended before the camera's oldest remaining segment. The
//!    segment is read in the delete itself, every time (a segment that appears mid-run is honoured).
//! 2. Per-camera cap: the oldest closed rows beyond `PrunePolicy::max_rows_per_camera`.
//! 3. Global backstop: at most `BACKSTOP_ROWS` rows in all, lowering the largest cameras first
//!    (`wardenlens_core::events::backstop_cuts`).
//!
//! **Quotas are ceilings, the live count is the floor.** The plan fixes how many rows each camera
//! gives up, and each step also reads the camera's live count and never takes it below the level the
//! plan gave it (the cap, then the backstop level). Rows inserted between steps are not over-deleted
//! (the quota), and rows someone else deleted between steps are not deleted again (the live count),
//! so two plans stepped in turn cannot cut a camera below its cap either. Use one plan at a time:
//! that is the intended use, and the floors only make a second one harmless.
//!
//! **Cameras beyond the read limit.** A run reads at most 65,536 cameras. When more have events the
//! run reports it ([`PruneRun::counts_truncated`]) and remembers the last camera it read: the next
//! plan starts after it, and the one after that starts over, so every camera is pruned eventually.
//! (The backstop's water-filling then sees only the cameras of that read.)
//!
//! There is no age rule: nothing here depends on the wall clock, so no clock error can delete
//! history.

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
    /// True when more cameras than one read holds had events (65,536): the cameras after the last
    /// one read were not looked at in this run. The next plan resumes after that camera, so they
    /// are pruned by a later run; the caller logs it.
    pub counts_truncated: bool,
}

/// Most cameras one [`Index::prune_step`] call passes over by reads alone before it returns an
/// all-zero report.
pub const STEP_READS: usize = 64;

/// One camera's quotas and floors once rules 0 and 1 are done.
#[derive(Debug, Clone, Copy)]
struct Quota {
    cap_left: u64,
    /// The count the cap leaves the camera at.
    cap_floor: u64,
    backstop_left: u64,
    /// The count the backstop leaves the camera at.
    final_floor: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Filtered,
    Recording,
    CutCap,
    CutBackstop,
    Done,
}

/// The state of one retention run between [`Index::prune_step`] calls.
#[derive(Debug, Clone)]
pub struct PrunePlan {
    counts: Vec<(String, u64)>,
    truncated: bool,
    cap: u64,
    backstop: u64,
    stage: Stage,
    cam: usize,
    quotas: Vec<Quota>,
}

impl PrunePlan {
    /// True when the counts read was cut short (see [`PruneRun::counts_truncated`]).
    #[must_use]
    pub fn counts_truncated(&self) -> bool {
        self.truncated
    }

    /// Computes every camera's quotas and floors from the counts as rules 0 and 1 left them.
    fn make_quotas(&mut self) {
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
        self.quotas = cap_cuts
            .iter()
            .zip(&after_cap)
            .zip(&backstop)
            .map(|((c, a), b)| Quota {
                cap_left: *c,
                cap_floor: *a,
                backstop_left: *b,
                final_floor: a.saturating_sub(*b),
            })
            .collect();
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
            report.filtered = report.filtered.saturating_add(d.filtered);
            report.recording_rule = report.recording_rule.saturating_add(d.recording_rule);
            report.camera_cap = report.camera_cap.saturating_add(d.camera_cap);
            report.backstop = report.backstop.saturating_add(d.backstop);
        }
        Ok(PruneRun {
            report,
            counts_truncated: plan.truncated,
        })
    }

    /// The plan of one retention run: the one read of `event_counts` (after the camera the last
    /// truncated run stopped at, if any). Read-only.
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
        let after = self.prune_after.take().unwrap_or_default();
        let (counts, truncated) = match self.event_counts(&after) {
            Ok(v) => v,
            Err(e) => {
                // Not read: the next plan starts where this one would have.
                self.prune_after.set((!after.is_empty()).then_some(after));
                return Err(e);
            }
        };
        let resume = if truncated {
            counts.last().map(|(c, _)| c.clone())
        } else {
            None
        };
        self.prune_after.set(resume);
        Ok(PrunePlan {
            counts,
            truncated,
            cap: u64::from(policy.max_rows_per_camera()),
            backstop,
            stage: Stage::Filtered,
            cam: 0,
            quotas: Vec::new(),
        })
    }

    /// One step: **at most one write transaction**, a delete of at most [`EVENT_BATCH_ROWS`] rows,
    /// begun only after a read showed rows to delete; and the rows it deleted by rule (exactly one
    /// field is non-zero). A call that deleted nothing but made progress returns an all-zero report
    /// (it passed over up to [`STEP_READS`] cameras by reads and was cut off): call again. `None`
    /// when the run is done. Rows inserted, closed or deleted between steps are safe, see the
    /// module docs.
    ///
    /// # Errors
    /// [`IndexError::Busy`], [`IndexError::Sqlite`]. The plan did not advance past the failed
    /// statement; call again to retry it.
    pub fn prune_step(&mut self, plan: &mut PrunePlan) -> Result<Option<PruneReport>, IndexError> {
        let mut reads = STEP_READS;
        loop {
            if plan.stage == Stage::Done {
                return Ok(None);
            }
            if reads == 0 {
                return Ok(Some(PruneReport::default()));
            }
            let wrote = match plan.stage {
                Stage::Filtered | Stage::Recording => self.step_by_rule(plan, &mut reads)?,
                Stage::CutCap | Stage::CutBackstop | Stage::Done => {
                    self.step_cutting(plan, &mut reads)?
                }
            };
            if wrote.is_some() {
                return Ok(wrote);
            }
        }
    }

    /// Rules 0 and 1: what goes is decided in the delete itself, for one camera after the other.
    fn step_by_rule(
        &mut self,
        plan: &mut PrunePlan,
        reads: &mut usize,
    ) -> Result<Option<PruneReport>, IndexError> {
        let filtered = plan.stage == Stage::Filtered;
        let (find, delete) = if filtered {
            (sql::EXCESS_FILTERED, sql::PRUNE_FILTERED)
        } else {
            // A camera without segments has no bound: nothing to delete (a new camera or a stopped
            // recorder does not wipe its events).
            (sql::EVENTS_BEFORE_SEGMENT, sql::PRUNE_BEFORE_SEGMENT)
        };
        let cam = plan.cam;
        let Some((camera, _)) = plan.counts.get(cam) else {
            if filtered {
                plan.stage = Stage::Recording;
            } else {
                plan.make_quotas();
                plan.stage = Stage::CutCap;
            }
            plan.cam = 0;
            return Ok(None);
        };
        let camera = camera.clone();
        *reads = reads.saturating_sub(1);
        if !self.exists(find, Some(&camera))? {
            plan.cam = cam.saturating_add(1);
            return Ok(None);
        }
        let d = self.delete_batch(delete, &camera, EVENT_BATCH_ROWS)?;
        if d < EVENT_BATCH_ROWS {
            plan.cam = cam.saturating_add(1);
        }
        if d == 0 {
            return Ok(None);
        }
        // The counts were read once: keep them in step with what these rules deleted.
        if let Some((_, n)) = plan.counts.get_mut(cam) {
            *n = n.saturating_sub(to_u64(d));
        }
        let mut r = PruneReport::default();
        if filtered {
            r.filtered = to_u64(d);
        } else {
            r.recording_rule = to_u64(d);
        }
        Ok(Some(r))
    }

    fn step_cutting(
        &mut self,
        plan: &mut PrunePlan,
        reads: &mut usize,
    ) -> Result<Option<PruneReport>, IndexError> {
        let cam = plan.cam;
        let backstop_stage = plan.stage == Stage::CutBackstop;
        let (Some((camera, _)), Some(q)) = (plan.counts.get(cam), plan.quotas.get_mut(cam)) else {
            plan.stage = Stage::Done;
            return Ok(None);
        };
        let (left, floor) = if backstop_stage {
            (q.backstop_left, q.final_floor)
        } else {
            (q.cap_left, q.cap_floor)
        };
        if left == 0 {
            // This stage is spent: the next stage, then the next camera (no read).
            if backstop_stage {
                plan.stage = Stage::CutCap;
                plan.cam = cam.saturating_add(1);
            } else {
                plan.stage = Stage::CutBackstop;
            }
            return Ok(None);
        }
        let camera = camera.clone();
        *reads = reads.saturating_sub(1);
        // Never below the level the plan gave the camera, whoever deleted rows since the plan.
        let live = self.live_event_count(&camera)?;
        let target = left.min(live.saturating_sub(floor));
        let Some(q) = plan.quotas.get_mut(cam) else {
            return Ok(None);
        };
        if target == 0 {
            if backstop_stage {
                q.backstop_left = 0;
            } else {
                q.cap_left = 0;
            }
            return Ok(None);
        }
        let limit = usize::try_from(target).map_or(EVENT_BATCH_ROWS, |l| l.min(EVENT_BATCH_ROWS));
        let d = self.delete_batch(sql::PRUNE_OLDEST_CLOSED, &camera, limit)?;
        let d64 = to_u64(d);
        let Some(q) = plan.quotas.get_mut(cam) else {
            return Ok(None);
        };
        if backstop_stage {
            q.backstop_left = left.saturating_sub(d64);
        } else {
            q.cap_left = left.saturating_sub(d64);
        }
        if d < limit {
            // Nothing older and closed is left: this camera has nothing more to give.
            q.cap_left = 0;
            q.backstop_left = 0;
        }
        if d == 0 {
            return Ok(None);
        }
        let mut r = PruneReport::default();
        if backstop_stage {
            r.backstop = d64;
        } else {
            r.camera_cap = d64;
        }
        Ok(Some(r))
    }
}
