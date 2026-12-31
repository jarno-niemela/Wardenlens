//! One action: a move or a deletion, what it did, and what is remembered of it.

use wardenlens_core::storage::{SegmentId, SegmentIndex, Tier};

use super::report::TickReport;
use super::run::{Effect, Ended, Run, TickState};
use super::{MAX_REPLANS, StorageLoop, Writes};
use crate::fs::Fs;
use crate::mover::{Mover, Outcome, Skip};
use crate::probe::{ProbeResult, VolumeUsage};
use crate::steps::{Kind, Reason, Step};

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// Carry out one step, if an action is left, and probe again.
    pub(super) fn take_step(&mut self, step: &Step, run: &mut Run<'_>) -> Result<Effect, Ended> {
        if *run.executed >= run.max_actions {
            run.report.truncated = true;
            return Err(Ended::OutOfActions);
        }
        *run.executed = run.executed.saturating_add(1);
        let effect = self.execute_step(step, run.tick, run.current, run.report);
        if effect == Effect::Unreadable && run.tick.free_tries > 0 && run.below_reserve() {
            run.tick.free_tries = run.tick.free_tries.saturating_sub(1);
            *run.executed = run.executed.saturating_sub(1);
        }
        let worked = matches!(effect, Effect::Done | Effect::MovedIn);
        let on_archive = matches!(
            step.kind,
            Kind::DeleteArchived { .. } | Kind::DeleteQuarantined(_)
        );
        if effect == Effect::Undeletable {
            self.share.spend();
        }
        if on_archive {
            run.tick.archive_closed |= effect == Effect::None;
        }
        match step.kind {
            // Its id is only good for this plan; the file itself is not tried again.
            Kind::DeleteQuarantined(_) => {}
            kind if !worked => {
                let is_move = matches!(kind, Kind::Move { .. });
                run.tick.failed.insert((step.id, is_move));
            }
            Kind::Move { .. } | Kind::DeleteHot => {
                run.hot_left = run.hot_left.saturating_sub(step.bytes);
            }
            Kind::DeleteArchived { .. } => {}
        }
        if let Some(account) = &mut run.account {
            if effect == Effect::MovedIn {
                account.moved_in(step.bytes);
                run.candidates.arrived(step.id, step.bytes);
            } else if on_archive && worked {
                match step.reason {
                    Reason::OwnFloor => account.deleted(step.bytes),
                    Reason::Move(..) | Reason::WaitingMoves => account.deleted_for_move(step.bytes),
                }
            }
            self.room_made = account.room_made();
        }
        // Re-probe after every action.
        *run.current = self.probe_now(false);
        if run.current.hot.is_err() {
            return Err(Ended::HotProbeFailed);
        }
        if run.current.archive.is_available() != run.planned_available
            && run.tick.replans < MAX_REPLANS
        {
            run.tick.replans = run.tick.replans.saturating_add(1);
            run.report.replans = run.tick.replans;
            return Err(Ended::Replan);
        }
        Ok(effect)
    }

    /// One action. A file that refuses is remembered.
    fn execute_step(
        &mut self,
        step: &Step,
        tick: &mut TickState,
        current: &ProbeResult,
        report: &mut TickReport,
    ) -> Effect {
        let available = current.archive.is_available();
        match step.kind {
            Kind::DeleteQuarantined(at) => {
                let files = tick.archive_quarantine.as_mut();
                let Some((file, _)) = files.and_then(|f| f.get_mut(at)).and_then(Option::take)
                else {
                    return Effect::None;
                };
                if !available {
                    report.skipped = report.skipped.saturating_add(1);
                    Effect::None
                } else if self.evict_one(Tier::Archive, &file, report) {
                    Effect::Done
                } else {
                    Effect::Undeletable
                }
            }
            Kind::Move { given_up } => {
                let outcome = self.execute(step.id, true, available);
                self.account(outcome, report);
                if matches!(outcome, Outcome::Moved | Outcome::MovedHotLeft) {
                    // Whether the main disk let the file go.
                    let gone = outcome == Outcome::Moved;
                    self.stuck.hot.record(&step.id, gone);
                }
                match outcome {
                    Outcome::Moved | Outcome::MovedHotLeft => Effect::MovedIn,
                    Outcome::Unreadable if given_up => {
                        // The archive could not keep it anyway: the main disk gets its space in
                        // this very action.
                        self.delete_row(step, available, report)
                    }
                    // The cause may be the archive or the index. When the move of a given-up
                    // segment fails so in two ticks, the next plan deletes it.
                    Outcome::Unverified | Outcome::IndexError
                        if given_up || outcome == Outcome::Unverified =>
                    {
                        self.stuck.not_moved(step.id, false);
                        Effect::Unmovable
                    }
                    Outcome::Unreadable => {
                        self.stuck.not_moved(step.id, true);
                        Effect::Unreadable
                    }
                    _ if outcome.succeeded() => Effect::Done,
                    _ => {
                        self.stuck.retried_in_vain(step.id);
                        Effect::None
                    }
                }
            }
            Kind::DeleteHot | Kind::DeleteArchived { .. } => {
                self.delete_row(step, available, report)
            }
        }
    }

    /// Delete the segment of `step` from its tier.
    fn delete_row(&mut self, step: &Step, available: bool, report: &mut TickReport) -> Effect {
        let on_archive = matches!(step.kind, Kind::DeleteArchived { .. });
        let outcome = if on_archive {
            self.execute(step.id, false, available)
        } else {
            // A copy on the archive goes too, but an archive that refuses never keeps the main disk
            // from getting free: then only the main disk's file goes, as if it were unavailable.
            let both = available && !self.stuck.archive.refusing();
            match self.execute(step.id, false, both) {
                Outcome::DeleteFailed if both => self.execute(step.id, false, false),
                outcome => outcome,
            }
        };
        self.account(outcome, report);
        let worked = outcome.succeeded();
        if matches!(
            outcome,
            Outcome::IndexError | Outcome::Skipped(Skip::ArchiveUnavailable | Skip::NoRow)
        ) {
            // This says nothing about the file.
            return Effect::None;
        }
        let stuck = if on_archive {
            &mut self.stuck.archive
        } else {
            &mut self.stuck.hot
        };
        stuck.record(&step.id, worked);
        if worked {
            Effect::Done
        } else {
            Effect::Undeletable
        }
    }

    pub(super) fn execute(&self, id: SegmentId, is_move: bool, archive_available: bool) -> Outcome {
        let mover = Mover {
            fs: &self.fs,
            index: &self.index,
        };
        if is_move {
            mover.move_segment(id, archive_available)
        } else {
            mover.delete_segment(id, archive_available)
        }
    }

    pub(super) fn account(&mut self, outcome: Outcome, report: &mut TickReport) {
        let bump = |c: &mut u32| *c = c.saturating_add(1);
        match outcome {
            Outcome::Moved => {
                bump(&mut report.moved);
                self.failures = 0;
                self.writes = Writes::Work;
            }
            Outcome::MovedHotLeft => {
                bump(&mut report.moved);
                bump(&mut report.hot_unlink_left);
                self.failures = 0;
                self.writes = Writes::Work;
            }
            Outcome::RolledForward => bump(&mut report.rolled_forward),
            Outcome::RowDropped(_) => bump(&mut report.rows_dropped),
            Outcome::SourceQuarantined => bump(&mut report.source_quarantined),
            Outcome::Unverified | Outcome::Unreadable => bump(&mut report.unverified),
            Outcome::ArchiveFailure(_) => {
                bump(&mut report.archive_failures);
                self.failures = self.failures.saturating_add(1);
                if self.writes == Writes::TryAgain {
                    self.writes = Writes::FailedLast;
                }
            }
            Outcome::IndexError => bump(&mut report.index_errors),
            Outcome::Deleted => bump(&mut report.deleted),
            Outcome::DeletedTwinLeft => {
                bump(&mut report.deleted);
                bump(&mut report.twins_left);
            }
            Outcome::DeleteFailed => bump(&mut report.delete_failed),
            Outcome::Skipped(_) => bump(&mut report.skipped),
        }
    }
}
