//! Deleting quarantined files.

use std::collections::HashSet;

use wardenlens_core::storage::{SegmentIndex, Tier};

use super::StorageLoop;
use super::report::TickReport;
use crate::evict::{self, Candidate, SizedQuarantine};
use crate::fs::Fs;
use crate::probe::{ProbeResult, VolumeUsage};

/// What [`StorageLoop::evict_files`] did.
#[derive(Debug, Default)]
struct Evicted {
    /// Files deleted.
    files: usize,
    /// A file refused.
    refused: bool,
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The quarantine of `tier` without what cannot be deleted.
    pub(super) fn quarantine(&mut self, tier: Tier, report: &mut TickReport) -> SizedQuarantine {
        let sized = evict::scan_sized(&self.fs, tier);
        report.quarantine_incomplete |= sized.incomplete;
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        let excluded = stuck.excluded(sized.files.iter().map(|(c, _)| c), !sized.incomplete);
        let mut sized = sized.without(&excluded);
        // Only a retry finds any that failed before.
        sized.files.sort_by_key(|(c, _)| stuck.tries(c));
        sized
    }

    /// Before the plan: delete quarantined files of the hot volume when it is below its floor,
    /// oldest first, when reaching the floor is possible at all (section 6 eviction order; the plan
    /// may then need to move or delete less video, or none). They never move, so they do not wait
    /// for the archive. Counts toward the per-tick bound, failed attempts included.
    pub(super) fn evict_hot_quarantine(
        &mut self,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) {
        let Ok(totals) = self.index.totals() else {
            // Without the true totals the reachability cannot be judged: skip, and count the
            // index error.
            report.index_errors = report.index_errors.saturating_add(1);
            return;
        };
        let (Ok(mut space), policy, video) = (current.hot, self.cfg.policy, totals.hot.bytes)
        else {
            return;
        };
        if !evict::below_floor(Tier::Hot, &space, &policy, video) {
            return;
        }
        let mut sized = self.quarantine(Tier::Hot, report);
        loop {
            let refused = |c: &Candidate| self.stuck.hot_quarantine.tries(c) > 0;
            let Some(sel) = evict::select(&sized, refused, &space, &policy, video) else {
                return;
            };
            let done = self.evict_files(&sel.files, Some(sel.goal), current, executed, report);
            if !done.refused {
                return;
            }
            // Choose again without it: the floor may be out of reach now. Space may come back
            // late, so what was deleted counts, seen or not.
            let gone: HashSet<Candidate> = sel.files.iter().take(done.files).cloned().collect();
            let before = sized.total;
            sized = sized.without(&gone);
            let freed = before.saturating_sub(sized.total);
            space.free_bytes = space.free_bytes.saturating_add(freed);
            sized = sized.without(&sel.files.into_iter().skip(done.files).take(1).collect());
        }
    }

    /// After a plan that gives up `need` bytes of hot video: delete the hot quarantine
    /// first, oldest first, up to `need` bytes (all of it when that is less). No reachability
    /// gate: the plan gives up video anyway, so the evidence goes first. Returns whether anything
    /// was deleted (the caller plans again).
    pub(super) fn evict_hot_for_deletes(
        &mut self,
        need: u64,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> bool {
        let files = evict::prefix(&self.quarantine(Tier::Hot, report).files, need);
        self.evict_files(&files, None, current, executed, report)
            .files
            > 0
    }

    /// Delete `files` of the hot quarantine in their order. With a `goal`, stop early at that many
    /// free bytes, and at a file that refuses: the goal may be out of reach without it. The
    /// observer is told before the first deletion, with the number that can actually be attempted within the
    /// per-tick bound.
    fn evict_files(
        &mut self,
        files: &[Candidate],
        goal: Option<u64>,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> Evicted {
        let mut evicted = Evicted::default();
        if files.is_empty() {
            return evicted;
        }
        let room = self.cfg.max_actions_per_tick.saturating_sub(*executed);
        if room == 0 {
            report.truncated = true;
            return evicted;
        }
        self.observer
            .quarantine_eviction(Tier::Hot, files.len().min(room));
        for c in files {
            if *executed >= self.cfg.max_actions_per_tick {
                report.truncated = true;
                break;
            }
            *executed = executed.saturating_add(1);
            if !self.evict_one(Tier::Hot, c, report) {
                evicted.refused = true;
                if goal.is_some() {
                    break;
                }
                continue;
            }
            evicted.files = evicted.files.saturating_add(1);
            *current = self.probe_now(false);
            if let Some(goal) = goal {
                match current.hot {
                    Ok(s) if s.free_bytes < goal => {}
                    _ => break,
                }
            }
        }
        evicted
    }

    pub(super) fn evict_one(&mut self, tier: Tier, c: &Candidate, report: &mut TickReport) -> bool {
        let dir = c.dir();
        let worked = self.fs.unlink(tier, &dir, &c.name).is_ok();
        if worked {
            // Best effort: a file that comes back after a power cut is evicted again.
            let _ = self.fs.sync_dir(tier, &dir);
            report.quarantine_evicted = report.quarantine_evicted.saturating_add(1);
        }
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        stuck.record(c, worked);
        worked
    }
}
