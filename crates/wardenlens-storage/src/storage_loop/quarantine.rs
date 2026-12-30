//! Deleting quarantined files.

use wardenlens_core::storage::{SegmentIndex, Tier};

use super::StorageLoop;
use super::report::TickReport;
use crate::evict::{self, Candidate, Goals, HotEviction, SizedQuarantine};
use crate::fs::Fs;
use crate::probe::{ProbeResult, VolumeUsage};

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The quarantine of `tier` without what cannot be deleted. With `at_once` the files that never
    /// refused do not wait, however many others did. In a retry the files that failed
    /// before come last, the one whose last try is the longest ago first of them.
    pub(super) fn quarantine(
        &mut self,
        tier: Tier,
        at_once: bool,
        report: &mut TickReport,
    ) -> SizedQuarantine {
        let sized = evict::scan_sized(&self.fs, tier);
        report.quarantine_incomplete |= sized.incomplete;
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        let (all, complete) = (sized.files.iter().map(|(c, _)| c), !sized.incomplete);
        let excluded = stuck.excluded(all, complete, at_once);
        let mut sized = sized.without(&excluded);
        sized.files.sort_by_key(|(c, _)| stuck.last_try(c));
        sized
    }

    /// Before the plan: delete quarantined files of the hot volume when it is below its floor
    /// (section 6 eviction order; the plan may then need to move or delete less video, or none).
    /// [`HotEviction`] chooses each file. They never move, so they do not wait for the archive.
    /// Counts toward the per-tick bound, failed attempts included ([`take_action`](Self::take_action)).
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
        let (Ok(space), policy, video) = (current.hot, self.cfg.policy, totals.hot.bytes) else {
            return;
        };
        if !evict::below_floor(Tier::Hot, &space, &policy, video) {
            return;
        }
        let reserve = self.reserve(current, video);
        let Some(goals) = Goals::new(&space, &policy, video, reserve) else {
            return;
        };
        let sized = self.quarantine(Tier::Hot, space.free_bytes < reserve, report);
        let for_video = video > 0 && self.stuck.hot_quarantine.thawing();
        let refused = |c: &Candidate| self.stuck.hot_quarantine.tries(c) > 0;
        let mut eviction =
            HotEviction::new(sized, refused, goals, space.free_bytes, video, for_video);
        while let Some((file, bytes)) = eviction.next() {
            if !self.take_action(video > 0, executed, report) {
                return;
            }
            if self.evict_one(Tier::Hot, &file, report) {
                *current = self.probe_now(false);
                let Ok(space) = current.hot else { return };
                eviction.freed(bytes, space.free_bytes);
            } else {
                eviction.refused(bytes);
            }
        }
    }

    /// After a plan that gives up `need` bytes of hot video: delete the hot quarantine
    /// first, oldest first, up to `need` bytes (all of it when that is less); one that refuses is
    /// passed over. No reachability gate: the plan gives up video anyway, so the evidence goes
    /// first. Returns whether anything was deleted (the caller plans again).
    pub(super) fn evict_hot_for_deletes(
        &mut self,
        need: u64,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> bool {
        let reserve = self.reserve(current, self.hot_video_bytes());
        let low = current.hot.is_ok_and(|s| s.free_bytes < reserve);
        let mut freed = 0_u64;
        for (file, bytes) in self.quarantine(Tier::Hot, low, report).files {
            if freed >= need || !self.take_action(true, executed, report) {
                break;
            }
            if self.evict_one(Tier::Hot, &file, report) {
                freed = freed.saturating_add(bytes);
                *current = self.probe_now(false);
            }
        }
        freed > 0
    }

    /// Take one action for a quarantined file of the hot volume; `false` when none is left for it.
    /// While there is `video`, files that refuse take at most half of a tick's actions, so that a
    /// folder that refuses never stops the moves and deletions of the video.
    fn take_action(&self, video: bool, executed: &mut usize, report: &mut TickReport) -> bool {
        let actions = self.cfg.max_actions_per_tick;
        if *executed >= actions || (video && !self.stuck.hot_quarantine.leaves_half(actions)) {
            report.truncated = true;
            return false;
        }
        *executed = executed.saturating_add(1);
        true
    }

    pub(super) fn evict_one(&mut self, tier: Tier, c: &Candidate, report: &mut TickReport) -> bool {
        let dir = c.dir();
        let worked = self.fs.unlink(tier, &dir, &c.name).is_ok();
        if worked {
            // Best effort: a file that comes back after a power cut is evicted again.
            let _ = self.fs.sync_dir(tier, &dir);
            report.quarantine_evicted = report.quarantine_evicted.saturating_add(1);
            self.evicted.count(tier);
        }
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        stuck.record(c, worked);
        worked
    }
}
