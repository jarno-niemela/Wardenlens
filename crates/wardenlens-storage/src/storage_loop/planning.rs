//! Making the plan of a tick, and planning again.

use wardenlens_core::storage::{
    ArchiveState, ArchiveStatus, Carried, HotState, Plan, PlanInput, SegmentId, SegmentIndex,
    StoredSegment, Tier, effective_reserve_bytes, hot_floor, plan_carried,
};
use wardenlens_core::time::Timestamp;

use super::hot_state::{capped_budget, needs_hot_alert};
use super::quarantine::HotNeed;
use super::report::TickReport;
use super::rows::Truncated;
use super::run::{ArchiveQuarantine, Ended, MAX_FREE_TRIES, PlanMode, Run, TickState};
use super::{StorageLoop, Writes};
use crate::candidates::Candidates;
use crate::error::TickError;
use crate::evict;
use crate::fs::Fs;
use crate::probe::{ArchiveProbe, ProbeResult, VolumeUsage};
use crate::steps::{Kind, Limits, Place, Subjects, delete_before_moves, given_up_bytes, steps};
use crate::stuck::Tries;

fn archive_state(p: &ArchiveProbe) -> ArchiveState {
    match p {
        ArchiveProbe::Available(space) => ArchiveState::Available(*space),
        _ => ArchiveState::Unavailable,
    }
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The plan and its actions, then the row cap (retention, never a safety action: it runs
    /// last and has a bound of its own, so it cannot consume the plan's actions).
    pub(super) fn run_plan(
        &mut self,
        now: Timestamp,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> Result<(), TickError> {
        let planned = self.plan_and_execute(now, current, executed, report);
        let files = usize::try_from(self.unreadable_deleted.take().unwrap_or(0));
        let files = files.unwrap_or(usize::MAX);
        if files > 0 {
            self.observer.unreadable_deleted(files);
        }
        for tier in [Tier::Hot, Tier::Archive] {
            let files = self.evicted.take(tier);
            if files > 0 {
                self.observer.quarantine_eviction(tier, files);
            }
        }
        self.stuck.end_tick();
        self.hot_quarantine = None;
        planned?;
        if !report.hot_probe_failed {
            self.enforce_row_cap(current, report);
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one loop: plan, quarantine first, execute, replan"
    )]
    fn plan_and_execute(
        &mut self,
        now: Timestamp,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> Result<(), TickError> {
        let mut tick = TickState {
            free_tries: MAX_FREE_TRIES,
            ..TickState::default()
        };
        loop {
            if !self.share.open() {
                // None of these is tried any more in this tick.
                tick.archive_quarantine = Some(Vec::new());
            }
            current.hot.map_err(TickError::HotVolume)?;
            let (segments, truncated) = self.load_segments()?;
            report.segments_truncated |= truncated.any();
            let hot_total = segments
                .iter()
                .filter(|s| s.tier == Tier::Hot)
                .try_fold(0_u64, |a, s| a.checked_add(s.bytes))
                .unwrap_or(u64::MAX);
            let planned_available = current.archive.is_available();
            // An archive cut to its prefix would understate its total, and with it the room the
            // planner computes (free plus archive video): see `with_unseen_archive`.
            // If the true total cannot be read, the archive counts as unavailable for this tick's
            // archive-driven decisions (no moves, no archive evictions).
            let (loaded, standin, degraded) = if truncated.archive && planned_available {
                if let Ok((all, id)) = self.with_unseen_archive(&segments) {
                    (all, id, false)
                } else {
                    report.index_errors = report.index_errors.saturating_add(1);
                    (segments, None, true)
                }
            } else {
                (segments, None, false)
            };
            let low = current.hot.is_ok_and(|space| {
                evict::below_floor(Tier::Hot, &space, &self.cfg.policy, hot_total)
            });
            let mut carried = self.carried(&loaded, truncated, standin, low);
            carried.unmovable.extend(&tick.unmovable);
            // The loaded rows and the quarantined files: every executed id must be one of them (the
            // `with_unseen_archive` stand-in, or any unloaded id, is never executed).
            let (plan_segments, subjects) =
                Self::with_quarantine(loaded, standin, tick.archive_quarantine.as_ref());
            // While the "archive returned" pass is pending no move runs and no archive video is
            // evicted on behalf of one (only the archive's own floor evictions stay). The hot side
            // keeps its plain plan until a pass has been unfinished; then it is planned as if the
            // archive were unavailable (below), so a pass that never finishes cannot starve the
            // hot volume (never ENOSPC).
            let hold = self.returned_pending && planned_available;
            // A hold that has outlived a pass that could not finish no longer waits: the hot side
            // is planned as if the archive were unavailable (the floor and reserve deletes run, so
            // the recorder cannot fill the volume), still with no move. The first held tick of a
            // healthy return keeps the plain hold: its pass finishes that very tick.
            let hold_degraded = hold && self.returned_unfinished > 0;
            let mode = PlanMode {
                archive_unknown: degraded,
                held: hold_degraded,
                archive_only: false,
            };
            let planned =
                self.make_plan(current, &plan_segments, now, hot_total, mode, &carried)?;
            // From a truncated hot prefix the rolling buffer's budget is understated: refuse the
            // hot video it gives up (and say so) rather than lose video on a wrong number. An
            // archive-only truncation does not touch the hot numbers.
            // Degraded (the archive's true total unknown): the plan treated the archive as
            // unavailable, so its floor and reserve hot deletes run (ENOSPC safety outranks a
            // possible move); they are not refused.
            let refuse_hot = truncated.hot && planned.hot == HotState::RollingBuffer;
            let mut todo = steps(&planned, &subjects, Limits { hold, refuse_hot });
            let mut account = planned.archive_account;
            let mut archive_status = planned.archive;
            if hold {
                // The archive's own-floor evictions stay while held (they are not on behalf of a
                // move): the same plan with the hot video out of sight and the archive trusted as
                // the probe saw it. They come after what the hot volume needs.
                let mode = PlanMode {
                    archive_unknown: degraded,
                    held: false,
                    archive_only: true,
                };
                let own =
                    self.make_plan(current, &plan_segments, now, hot_total, mode, &carried)?;
                todo.extend(steps(&own, &subjects, Limits::default()));
                account = own.archive_account;
                archive_status = own.archive;
            }
            report.rolling_deletes_refused |= refuse_hot;
            // Quarantine before video. The archive's is part of the plan once it is listed, which a
            // plan that needs space there causes. Of the hot volume, evict as much as the plan would
            // give up of its video, then plan again. A plan is discarded then: nothing of it
            // (budget, state) is kept, and the replan sees the freed space through the re-probe.
            let needs_space = todo
                .iter()
                .any(|s| matches!(s.kind, Kind::DeleteArchived { .. }))
                || matches!(
                    archive_status,
                    ArchiveStatus::Full | ArchiveStatus::BelowFloor
                );
            if tick.archive_quarantine.is_none() && needs_space {
                let files = self.quarantine(Tier::Archive, Tries::Retry, report).files;
                let found = !files.is_empty();
                tick.archive_quarantine = Some(files.into_iter().map(Some).collect());
                if found {
                    continue;
                }
            }
            let given_up = given_up_bytes(&todo);
            let need = if given_up > 0 {
                let done = std::mem::replace(&mut tick.hot_quarantine_done, true);
                (!done).then_some(HotNeed::GivenUp(given_up))
            } else {
                // A retry of one that was given up waited for this plan. It goes on waiting for a time
                // while a rolling buffer has nothing to give up: the files go in place of video.
                let quarantine = &self.stuck.hot_quarantine;
                let rolls = needs_hot_alert(planned.hot, planned.archive, false);
                let due = quarantine.retrying() && (!rolls || quarantine.overdue());
                due.then(|| HotNeed::Floor(self.hot_video_bytes()))
            };
            if need.is_some_and(|need| self.evict_hot(&need, current, executed, report)) {
                continue;
            }
            let moves = todo.iter().any(|s| matches!(s.kind, Kind::Move { .. }));
            let mut owed = None;
            if (moves || hold) && self.writes == Writes::FailedLast {
                self.writes = Writes::TryAgain;
                let mode = PlanMode {
                    held: true,
                    ..PlanMode::default()
                };
                let alone =
                    self.make_plan(current, &plan_segments, now, hot_total, mode, &carried)?;
                let refuse_hot = truncated.hot && alone.hot == HotState::RollingBuffer;
                let limits = Limits {
                    hold: false,
                    refuse_hot,
                };
                if let Some(first) = steps(&alone, &subjects, limits).into_iter().next() {
                    owed = Some(first.id);
                    delete_before_moves(&mut todo, first);
                }
            }
            // The plan that is executed: only now are its rolling budget and states kept.
            // Only the budget is withheld when the hot deletes were refused (it was computed from
            // an understated total); the states are always reported.
            if !refuse_hot {
                (self.rolling_budget, self.rolling_ceiling) =
                    capped_budget(planned.rolling_budget, planned.rolling_ceiling);
            }
            report.hot = Some(planned.hot);
            // From a truncated hot prefix the plan's hot total understates the video, so the
            // reserve's reachability is judged by the true totals from the index instead.
            let reserve_unreachable = if truncated.hot {
                current.hot.is_ok_and(|space| {
                    hot_floor(
                        space.capacity_bytes,
                        space.free_bytes,
                        self.hot_video_bytes(),
                        &self.cfg.policy,
                    )
                    .reserve_unreachable
                })
            } else {
                planned.reserve_floor_unreachable
            };
            report.hot_alert = needs_hot_alert(planned.hot, planned.archive, reserve_unreachable);
            report.archive_full = planned.archive == ArchiveStatus::Full;
            let failed = &tick.failed;
            let excluded = |id| carried.undeletable.contains(&id) || failed.contains(&(id, false));
            let listed = tick.archive_quarantine.as_deref().unwrap_or_default();
            let last_try = |id| match subjects.get(&id) {
                Some((Place::Quarantine(at), _)) => {
                    let file = listed.get(*at).and_then(Option::as_ref);
                    file.map_or(0, |(c, _)| self.stuck.archive_quarantine.last_try(c))
                }
                _ => self.stuck.archive.last_try(&id),
            };
            let frozen = self.stuck.archive.frozen();
            let candidates =
                Candidates::new(&todo, &plan_segments, &subjects, excluded, last_try, frozen);
            let mut run = Run {
                account,
                candidates,
                hot_left: hot_total,
                hot_short: 0,
                owed,
                refused: false,
                planned_available,
                max_actions: self.cfg.max_actions_per_tick,
                reserve: self.reserve(current, hot_total),
                tick: &mut tick,
                current,
                executed,
                report,
            };
            let done = self.execute_steps(&todo, &plan_segments, &carried, &mut run);
            self.hot_after_last_tick = Some(run.hot_left);
            match done {
                Err(Ended::Replan) => {}
                Ok(()) | Err(Ended::OutOfActions) => return Ok(()),
                Err(Ended::HotProbeFailed) => {
                    report.hot_probe_failed = true;
                    return Ok(());
                }
            }
        }
    }

    fn make_plan(
        &self,
        current: &ProbeResult,
        segments: &[StoredSegment],
        now: Timestamp,
        hot_total: u64,
        mode: PlanMode,
        carried: &Carried,
    ) -> Result<Plan, TickError> {
        let PlanMode {
            archive_unknown,
            held,
            archive_only,
        } = mode;
        let hot_space = current.hot.map_err(TickError::HotVolume)?;
        // No cap on `ingested`: it only seeds the rolling budget (`hot_total - ingested`), which
        // matters only when the floor is unreachable, i.e. `free + hot_total < floor <= capacity`.
        // An ingest above the used space (`capacity - free`) would give `hot_total >= ingested >
        // capacity - free`, so `free + hot_total > capacity`: the floor is reachable and the
        // seed is never used. A cap could therefore never change a plan.
        let ingested = self
            .hot_after_last_tick
            .map_or(0, |after| hot_total.saturating_sub(after));
        // `archive_only` plans with the hot video out of sight: the planner then plans no move and
        // no eviction on behalf of one, only what the archive's own floor needs.
        let visible: Vec<StoredSegment>;
        let used: &[StoredSegment] = if archive_only {
            visible = segments
                .iter()
                .filter(|s| s.tier != Tier::Hot)
                .copied()
                .collect();
            &visible
        } else {
            segments
        };
        // Held ticks plan with the archive unavailable: the planner's reserve floor and, when the
        // floor is unreachable, the rolling buffer apply.
        let policy = self.cfg.policy;
        let input = PlanInput {
            hot: hot_space,
            archive: if archive_unknown || held {
                ArchiveState::Unavailable
            } else {
                archive_state(&current.archive)
            },
            segments: used,
            now,
            policy,
            ingested_bytes: ingested,
            rolling_budget: self.rolling_budget,
            rolling_ceiling: self.rolling_ceiling,
        };
        plan_carried(&input, carried).map_err(TickError::Plan)
    }

    /// What earlier ticks left for the next plan of the loaded rows. While the archive is frozen
    /// all its video counts as undeletable, except while files that may refuse can be tried. When the
    /// main disk is `low` and its own video is to be tried again, that goes first. So does
    /// `standin` (the rows not loaded) when none of the loaded ones can go.
    fn carried(
        &mut self,
        rows: &[StoredSegment],
        truncated: Truncated,
        standin: Option<SegmentId>,
        low: bool,
    ) -> Carried {
        let tries = if low && self.stuck.hot.has_retry() {
            Tries::Sure
        } else {
            self.share.archive()
        };
        let of = |tier| rows.iter().filter(move |s| s.tier == tier).map(|s| &s.id);
        let hot_complete = !truncated.hot;
        let mut undeletable =
            self.stuck
                .hot
                .held_back(of(Tier::Hot), hot_complete, self.share.hot_video());
        let archive = of(Tier::Archive);
        let complete = !truncated.archive;
        undeletable.extend(self.stuck.archive.held_back(archive, complete, tries));
        let left = of(Tier::Archive).any(|id| Some(*id) != standin && !undeletable.contains(id));
        if !left || (self.stuck.archive.frozen() && tries == Tries::Sure) {
            undeletable.extend(of(Tier::Archive).copied().chain(standin));
        }
        Carried {
            room_made: self.room_made,
            undeletable,
            retried: of(Tier::Hot)
                .map(|id| (*id, self.stuck.hot.last_try(id)))
                .filter(|(_, n)| *n > 0)
                .collect(),
            unmovable: self.stuck.unmovable(of(Tier::Hot), hot_complete),
        }
    }

    /// `segments` plus the archive's quarantined files as its oldest segments, so that the plan
    /// deletes them before video and counts the space they give back. Returns what every id stands
    /// for; `standin` is not in it.
    fn with_quarantine(
        mut segments: Vec<StoredSegment>,
        standin: Option<SegmentId>,
        quarantine: Option<&ArchiveQuarantine>,
    ) -> (Vec<StoredSegment>, Subjects) {
        let mut subjects: Subjects = segments
            .iter()
            .filter(|s| Some(s.id) != standin)
            .map(|s| {
                let place = match s.tier {
                    Tier::Hot => Place::Hot,
                    _ => Place::Archive,
                };
                (s.id, (place, s.bytes))
            })
            .collect();
        let mut last_id = segments.iter().map(|s| s.id.as_u64()).max().unwrap_or(0);
        for (at, file) in quarantine.into_iter().flatten().enumerate() {
            let (Some((_, bytes)), Some(id)) = (file, last_id.checked_add(1)) else {
                continue;
            };
            last_id = id;
            let id = SegmentId::new(id);
            segments.push(StoredSegment {
                id,
                tier: Tier::Archive,
                bytes: *bytes,
                ended_at: Timestamp::from_unix_millis(i64::MIN),
            });
            subjects.insert(id, (Place::Quarantine(at), *bytes));
        }
        (segments, subjects)
    }

    /// The emergency reserve in force (ADR 0005 section 6), for `hot_video` bytes of hot video.
    pub(super) fn reserve(&self, current: &ProbeResult, hot_video: u64) -> u64 {
        let policy = &self.cfg.policy;
        current.hot.map_or(0, |space| {
            let capacity = space.capacity_bytes;
            let floor = hot_floor(capacity, space.free_bytes, hot_video, policy).floor_bytes;
            effective_reserve_bytes(capacity, policy.emergency_reserve_bytes).min(floor)
        })
    }
}
