//! Carrying out the steps of a plan, and what goes in place of a step that refused.

use wardenlens_core::storage::{Carried, SegmentId, SegmentIndex, StoredSegment, Tier};

use super::run::{Effect, Ended, MAX_FREE_TRIES, Run};
use super::{StorageLoop, Writes};
use crate::candidates::hot_spares;
use crate::fs::Fs;
use crate::mover::Mover;
use crate::probe::VolumeUsage;
use crate::steps::{Kind, Reason, Step};

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// Carry out `todo`, probing again after every action. The account of `run` is stepped with what
    /// really happened. A deletion on the archive only says why space is needed there: whether it
    /// still is, and which file goes, is judged by the account and the candidates of `run`. A move
    /// for which the room could not be made is left out.
    pub(super) fn execute_steps(
        &mut self,
        todo: &[Step],
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        for (at, step) in todo.iter().enumerate() {
            match step.kind {
                Kind::Move { .. } => {
                    // The archive just came back: the pass of section 9 runs before any move.
                    if run.tick.failed.contains(&(step.id, true)) || self.returned_pending {
                        continue;
                    }
                    if run.tick.free_tries == 0 {
                        self.free_the_reserve(segments, carried, run)?;
                    }
                    if self.writes == Writes::FailedLast && *run.executed < run.max_actions {
                        // The new plan puts a deletion on the main disk before this try.
                        return Err(Ended::Replan);
                    }
                    if run.shortfall(step.bytes) > 0 {
                        // Something this move counted on did not happen: a new plan has other room
                        // for it, or gives it up.
                        if run.may_replan() {
                            return Err(Ended::Replan);
                        }
                        run.report.skipped = run.report.skipped.saturating_add(1);
                        continue;
                    }
                }
                Kind::DeleteHot => {
                    if run.tick.failed.contains(&(step.id, false)) {
                        continue;
                    }
                    if run.hot_short > 0
                        && self.stuck.hot.retrying()
                        && self.stuck.hot.tries(&step.id) == 0
                        && run.may_replan()
                    {
                        // The files that refused before came first: without them the floor may be
                        // out of reach, and good video would go for nothing.
                        return Err(Ended::Replan);
                    }
                }
                Kind::DeleteArchived { .. } | Kind::DeleteQuarantined(_) => {
                    if step.reason == Reason::OwnFloor {
                        self.free_the_reserve(segments, carried, run)?;
                    }
                    self.delete_on_archive(todo.get(at..).unwrap_or_default(), step.reason, run)?;
                    continue;
                }
            }
            match self.take_step(step, run)? {
                Effect::Undeletable if run.owed == Some(step.id) => {
                    self.delete_next(segments, carried, run)?;
                }
                Effect::Undeletable => run.hot_short = run.hot_short.saturating_add(step.bytes),
                effect @ (Effect::Unmovable | Effect::Unreadable) => {
                    if effect == Effect::Unmovable {
                        // It may be chance: at the earliest a later tick deletes it.
                        run.tick.failed.insert((step.id, false));
                    }
                    run.tick.unmovable.push(step.id);
                    run.refused = true;
                }
                Effect::None | Effect::Done | Effect::MovedIn => {}
            }
        }
        self.delete_spares(todo, segments, carried, run)?;
        self.free_the_reserve(segments, carried, run)?;
        if run.refused && run.may_replan() {
            return Err(Ended::Replan);
        }
        Ok(())
    }

    /// Delete the oldest files of the archive while `reason` holds. One that refuses is passed over.
    fn delete_on_archive(
        &mut self,
        rest: &[Step],
        reason: Reason,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        while run.still_due(reason)
            && let Some(next) = run.candidates.take_next(run.relies_on_doubtful(reason))
        {
            self.announce(rest, &next, run);
            let effect = self.take_step(&Step { reason, ..next }, run)?;
            if effect == Effect::Undeletable && run.tick.probes_left > 0 {
                run.tick.probes_left = run.tick.probes_left.saturating_sub(1);
                if run.tick.probes_left == 0 {
                    // The other half of the actions is for the main disk, with a plan that expects
                    // nothing from the archive.
                    run.tick.refusal_replans = run.tick.refusal_replans.saturating_add(1);
                    return Err(Ended::Replan);
                }
            }
            if effect == Effect::Done && reason == Reason::WaitingMoves {
                break;
            }
        }
        Ok(())
    }

    /// The deletion owed before the next move while writes fail refused: delete the oldest
    /// row of the main disk that can go. When none can, the move is tried all the same.
    fn delete_next(
        &mut self,
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        // Still owed when the actions run out here.
        self.writes = Writes::FailedLast;
        let failed = &run.tick.failed;
        let excluded = |id| carried.undeletable.contains(&id) || failed.contains(&(id, false));
        for next in hot_spares(&[], segments, excluded) {
            if self.take_step(&next, run)? != Effect::Undeletable {
                // It may be in the plan too. It is gone, or the index refused: either way this
                // plan neither moves nor deletes it.
                run.tick.failed.extend([(next.id, true), (next.id, false)]);
                break;
            }
        }
        self.writes = Writes::TryAgain;
        Ok(())
    }

    /// Delete the next rows of the main disk in place of those that refused. If the archive could
    /// take them, a new plan is needed instead.
    fn delete_spares(
        &mut self,
        todo: &[Step],
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        if run.hot_short == 0 {
            return Ok(());
        }
        let failed = &run.tick.failed;
        let excluded = |id| carried.undeletable.contains(&id) || failed.contains(&(id, false));
        for spare in hot_spares(todo, segments, excluded) {
            if run.hot_short == 0 {
                break;
            }
            if !run.archive_cannot_take(spare.bytes) {
                run.refused = true;
                break;
            }
            if self.take_step(&spare, run)? == Effect::Done {
                run.hot_short = run.hot_short.saturating_sub(spare.bytes);
            }
        }
        Ok(())
    }

    /// What the moves could not do: while the hot volume is below its emergency reserve, delete
    /// its oldest segments whose moves failed twice because the file cannot be read. Never in
    /// place of a move that is still possible: a plan that can find one comes first, and a file
    /// that can be read by now moves. Deletes in one go, once a tick.
    fn free_the_reserve(
        &mut self,
        segments: &[StoredSegment],
        carried: &Carried,
        run: &mut Run<'_>,
    ) -> Result<(), Ended> {
        // Before the pass of section 9 no move was tried.
        if !run.below_reserve() || self.returned_pending {
            return Ok(());
        }
        if run.refused && run.may_replan() {
            return Err(Ended::Replan);
        }
        if self.unreadable_deleted.is_some() {
            return Ok(());
        }
        let failed = &run.tick.failed;
        let excluded = |id| {
            !self.stuck.often_unread(id)
                || carried.undeletable.contains(&id)
                || failed.contains(&(id, false))
        };
        let mut oldest = hot_spares(&[], segments, excluded);
        oldest.truncate(MAX_FREE_TRIES);
        let mover = Mover {
            fs: &self.fs,
            index: &self.index,
        };
        let readable: Vec<SegmentId> = oldest
            .iter()
            .map(|s| s.id)
            .filter(|id| !mover.unreadable(*id))
            .collect();
        if !readable.is_empty() {
            for id in readable {
                self.stuck.read_again(id);
            }
            run.refused = true;
            return Ok(());
        }
        self.unreadable_deleted = Some(0);
        // Space may come back late: what was deleted counts, seen or not.
        let free = run.current.hot.map_or(0, |space| space.free_bytes);
        let mut gap = run.reserve.saturating_sub(free);
        for step in oldest {
            if gap == 0 || !run.below_reserve() {
                break;
            }
            // Counted first: the tick may end with this very action.
            let before = run.report.deleted;
            let done = self.take_step(&step, run);
            let gone = run.report.deleted.saturating_sub(before);
            self.unreadable_deleted = self.unreadable_deleted.map(|n| n.saturating_add(gone));
            if done? == Effect::Done {
                gap = gap.saturating_sub(step.bytes);
            }
        }
        Ok(())
    }

    /// Tell the observer once a tick, before the first file of the archive's quarantine goes.
    fn announce(&self, rest: &[Step], first: &Step, run: &mut Run<'_>) {
        let left = run.max_actions.saturating_sub(*run.executed);
        if run.tick.announced || left == 0 || !matches!(first.kind, Kind::DeleteQuarantined(_)) {
            return;
        }
        run.tick.announced = true;
        let files = rest.iter().take(left);
        let files = files.filter(|s| matches!(s.kind, Kind::DeleteQuarantined(_)));
        self.observer
            .quarantine_eviction(Tier::Archive, files.count());
    }
}
