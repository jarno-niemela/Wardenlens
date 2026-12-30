//! Deleting quarantined files.

use wardenlens_core::storage::{SegmentIndex, Tier};

use super::StorageLoop;
use super::report::TickReport;
use crate::evict::{self, Candidate, Goal, Goals, HotEviction, SizedQuarantine};
use crate::fs::Fs;
use crate::probe::{ProbeResult, VolumeUsage};
use crate::stuck::Tries;

/// What quarantined files of the main disk are deleted for.
pub(super) enum HotNeed {
    /// The volume's floor, with so many bytes of indexed video.
    Floor(u64),
    /// So many bytes of video that a plan gives up. The files go in its place.
    GivenUp(u64),
}

impl<I: SegmentIndex, F: Fs, U: VolumeUsage> StorageLoop<I, F, U> {
    /// The quarantine of `tier` without what is not to be tried now. In a retry the files that
    /// failed before come last, the one whose last try is the longest ago first of them.
    pub(super) fn quarantine(
        &mut self,
        tier: Tier,
        tries: Tries,
        report: &mut TickReport,
    ) -> SizedQuarantine {
        let sized = evict::scan_sized(&self.fs, tier);
        report.quarantine_incomplete |= sized.incomplete;
        let stuck = match tier {
            Tier::Hot => &mut self.stuck.hot_quarantine,
            _ => &mut self.stuck.archive_quarantine,
        };
        let (all, complete) = (sized.files.iter().map(|(c, _)| c), !sized.incomplete);
        let excluded = stuck.excluded(all, complete, tries);
        let mut sized = sized.without(&excluded);
        sized.files.sort_by_key(|(c, _)| stuck.last_try(c));
        sized
    }

    /// A tick begins: share out its actions, and delete quarantined files of the hot volume when it
    /// is below its floor (section 6 eviction order; the plan may then need to move or delete less
    /// video, or none). Once given up they wait for the plan, unless no video is left that can go.
    pub(super) fn begin_actions(
        &mut self,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) {
        let actions = self.cfg.max_actions_per_tick;
        let Ok(totals) = self.index.totals() else {
            // Without the true totals the reachability cannot be judged: skip, and count the
            // index error.
            self.share.begin(actions, true);
            report.index_errors = report.index_errors.saturating_add(1);
            return;
        };
        // Video that refuses to be deleted does not free the disk by a move either.
        let refusing = u64::try_from(self.stuck.hot.len()).unwrap_or(u64::MAX);
        let video = refusing < totals.hot.segments;
        self.share.begin(actions, video);
        if !video || !self.stuck.hot_quarantine.frozen() {
            let need = HotNeed::Floor(totals.hot.bytes);
            self.evict_hot(&need, current, executed, report);
        }
    }

    /// Delete quarantined files of the hot volume for `need`; [`HotEviction`] chooses each. They
    /// never move, so they do not wait for the archive. Failed attempts count as actions too, and
    /// all of it ends when the share of what may refuse is spent. Returns whether anything was
    /// deleted.
    pub(super) fn evict_hot(
        &mut self,
        need: &HotNeed,
        current: &mut ProbeResult,
        executed: &mut usize,
        report: &mut TickReport,
    ) -> bool {
        let Ok(space) = current.hot else { return false };
        let hot_video = match need {
            HotNeed::Floor(video) => *video,
            HotNeed::GivenUp(_) => self.hot_video_bytes(),
        };
        let (policy, reserve) = (self.cfg.policy, self.reserve(current, hot_video));
        let goal = match need {
            HotNeed::GivenUp(bytes) => Goal::Bytes(*bytes),
            HotNeed::Floor(_) => {
                let below = evict::below_floor(Tier::Hot, &space, &policy, hot_video);
                let goals = Goals::new(&space, &policy, hot_video, reserve);
                let Some(goals) = goals.filter(|_| below) else {
                    return false;
                };
                Goal::Floor {
                    goals,
                    free: space.free_bytes,
                    hot_video,
                }
            }
        };
        let tries = self.share.hot_quarantine(space.free_bytes < reserve);
        let sized = self.quarantine(Tier::Hot, tries, report);
        let refused = |c: &Candidate| self.stuck.hot_quarantine.tries(c) > 0;
        let mut eviction = HotEviction::new(sized, refused, goal);
        let mut any = false;
        while let Some((file, bytes)) = eviction.next() {
            if *executed >= self.cfg.max_actions_per_tick || !self.share.open() {
                report.truncated = true;
                break;
            }
            *executed = executed.saturating_add(1);
            if self.evict_one(Tier::Hot, &file, report) {
                any = true;
                *current = self.probe_now(false);
                let Ok(space) = current.hot else { break };
                eviction.freed(bytes, space.free_bytes);
            } else {
                self.share.spend();
                eviction.refused(bytes);
            }
        }
        any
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
