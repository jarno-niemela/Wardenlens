//! Files whose deletion failed (ADR 0005 section 6, "Files that cannot be deleted"): they are left
//! out of the plan until a rare retry, so they cannot use up the actions of every tick.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use wardenlens_core::storage::SegmentId;

use crate::evict::Candidate;

/// Ticks between two retries.
const RETRY_TICKS: u32 = 16;
/// Ticks in which deletions failed and none worked, after which nothing of the kind counts as
/// deletable: with thousands of such files the main disk would else fill while each is tried.
const FREEZE_TICKS: u32 = 10;

/// The files of one kind whose deletion failed. It holds only files that existed and failed, so
/// it is bounded by the rows, or by the quarantine listing.
#[derive(Debug)]
pub(crate) struct Stuck<K> {
    /// Failed tries per file.
    failures: HashMap<K, u32>,
    /// Ticks with failures only, since a deletion last worked.
    failing_ticks: u32,
    /// Ticks since the last retry.
    wait: u32,
    /// The next deletions are a retry. It lasts for the first tick that deletes anything.
    retrying: bool,
    /// What this tick saw.
    failed: bool,
    deleted: bool,
}

impl<K> Default for Stuck<K> {
    fn default() -> Self {
        Self {
            failures: HashMap::new(),
            failing_ticks: 0,
            wait: 0,
            retrying: false,
            failed: false,
            deleted: false,
        }
    }
}

impl<K: Eq + Hash + Clone> Stuck<K> {
    /// The files among `all` that must not be chosen for deletion now. A retry lets in those with
    /// the fewest failures, so one file that never goes does not hide the others; when nothing
    /// counts as deletable these are the files never tried.
    pub(crate) fn excluded<'a>(&self, all: impl Iterator<Item = &'a K> + Clone) -> HashSet<K>
    where
        K: 'a,
    {
        let frozen = self.failing_ticks >= FREEZE_TICKS;
        if self.failures.is_empty() && !frozen {
            return HashSet::new();
        }
        let failures = |k: &K| self.failures.get(k).copied().unwrap_or(0);
        let allowed = if self.retrying {
            let fewest = all.clone().map(failures).filter(|n| frozen || *n > 0).min();
            fewest.unwrap_or(0)
        } else {
            0
        };
        let out = |k: &&K| failures(k) > allowed || (frozen && !self.retrying);
        all.filter(out).cloned().collect()
    }

    /// A deletion of `key` worked or failed.
    pub(crate) fn record(&mut self, key: &K, worked: bool) {
        if worked {
            self.deleted = true;
            self.failing_ticks = 0;
            if self.failures.contains_key(key) {
                // The cause is gone: try all of them again.
                self.failures.clear();
            }
        } else {
            self.failed = true;
            let n = self.failures.entry(key.clone()).or_insert(0);
            *n = n.saturating_add(1);
        }
    }

    pub(crate) fn end_tick(&mut self) {
        if self.failed && !self.deleted {
            self.failing_ticks = self.failing_ticks.saturating_add(1);
        }
        if self.retrying && (self.failed || self.deleted) {
            self.retrying = false;
            self.wait = 0;
        } else if !self.failures.is_empty() {
            self.wait = self.wait.saturating_add(1);
            self.retrying = self.wait >= RETRY_TICKS;
        }
        self.failed = false;
        self.deleted = false;
    }
}

/// What could not be deleted, per tier and kind.
#[derive(Debug, Default)]
pub(crate) struct StuckFiles {
    pub(crate) hot: Stuck<SegmentId>,
    pub(crate) archive: Stuck<SegmentId>,
    pub(crate) hot_quarantine: Stuck<Candidate>,
    pub(crate) archive_quarantine: Stuck<Candidate>,
}

impl StuckFiles {
    pub(crate) fn end_tick(&mut self) {
        self.hot.end_tick();
        self.archive.end_tick();
        self.hot_quarantine.end_tick();
        self.archive_quarantine.end_tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(s: &Stuck<u32>, all: std::ops::Range<u32>) -> Vec<u32> {
        let all: Vec<u32> = all.collect();
        let mut v: Vec<u32> = s.excluded(all.iter()).into_iter().collect();
        v.sort_unstable();
        v
    }

    fn idle(s: &mut Stuck<u32>, ticks: u32) {
        for _ in 0..ticks {
            s.end_tick();
        }
    }

    #[test]
    fn a_failed_file_is_left_out_until_the_retry_and_again_after_it_fails() {
        let mut s = Stuck::default();
        s.record(&1, false);
        s.record(&2, true);
        assert_eq!(out(&s, 0..4), vec![1]);
        idle(&mut s, 15);
        assert_eq!(out(&s, 0..4), vec![1]);
        idle(&mut s, 1);
        assert_eq!(out(&s, 0..4), Vec::<u32>::new());
        // The retry waits until something is deleted.
        idle(&mut s, 40);
        assert_eq!(out(&s, 0..4), Vec::<u32>::new());
        s.record(&1, false);
        idle(&mut s, 16);
        assert_eq!(out(&s, 0..4), vec![1]);
        idle(&mut s, 1);
        assert_eq!(out(&s, 0..4), Vec::<u32>::new());
    }

    #[test]
    fn a_retry_takes_the_files_with_the_fewest_failures_and_one_success_frees_all() {
        let mut s = Stuck::default();
        for k in [1, 2, 3] {
            s.record(&k, false);
        }
        s.record(&9, true);
        idle(&mut s, 16);
        s.record(&1, false);
        idle(&mut s, 1);
        assert_eq!(out(&s, 0..4), vec![1, 2, 3]);
        idle(&mut s, 16);
        assert_eq!(
            out(&s, 0..4),
            vec![1],
            "1 failed twice: the others go first"
        );
        s.record(&0, true);
        assert_eq!(
            out(&s, 0..4),
            vec![1],
            "another file says nothing about these"
        );
        s.record(&2, true);
        assert_eq!(out(&s, 0..4), Vec::<u32>::new());
    }

    #[test]
    fn after_ten_ticks_of_failures_only_nothing_counts_as_deletable() {
        let mut s = Stuck::default();
        for k in 0..10 {
            assert_eq!(out(&s, 0..20).len(), usize::try_from(k).unwrap());
            s.record(&k, false);
            s.end_tick();
        }
        assert_eq!(out(&s, 0..20).len(), 20);
        idle(&mut s, 6);
        // The retry takes those never tried; when all were, those with the fewest failures.
        assert_eq!(out(&s, 0..20), (0..10).collect::<Vec<_>>());
        assert_eq!(out(&s, 0..10), Vec::<u32>::new());
        s.record(&10, false);
        s.end_tick();
        assert_eq!(out(&s, 0..20).len(), 20, "still nothing");
        idle(&mut s, 16);
        s.record(&11, true);
        s.end_tick();
        assert_eq!(
            out(&s, 0..20),
            (0..11).collect::<Vec<_>>(),
            "it works again"
        );
    }

    #[test]
    fn a_deletion_that_works_restarts_the_count_of_failing_ticks() {
        let mut s = Stuck::default();
        for k in 0..30 {
            s.record(&k, false);
            if k % 9 == 8 {
                s.record(&100, true);
            }
            s.end_tick();
            assert!(out(&s, 90..95).is_empty(), "{k}");
        }
    }

    #[test]
    fn a_tick_with_a_deletion_that_worked_is_no_tick_of_failures_only() {
        let mut s = Stuck::default();
        s.record(&0, false);
        s.record(&100, true);
        s.end_tick();
        for k in 1..10 {
            s.record(&k, false);
            s.end_tick();
        }
        assert_eq!(out(&s, 90..95), Vec::<u32>::new());
        s.record(&10, false);
        s.end_tick();
        assert_eq!(out(&s, 90..95).len(), 5);
    }

    #[test]
    fn every_kind_of_file_has_its_own_retry() {
        let file = Candidate::for_test(1);
        let mut s = StuckFiles::default();
        let id = SegmentId::new(1);
        s.hot.record(&id, false);
        s.archive.record(&id, false);
        s.hot_quarantine.record(&file, false);
        s.archive_quarantine.record(&file, false);
        let out = |s: &StuckFiles| {
            [
                s.hot.excluded([id].iter()).len(),
                s.archive.excluded([id].iter()).len(),
                s.hot_quarantine.excluded([file.clone()].iter()).len(),
                s.archive_quarantine.excluded([file.clone()].iter()).len(),
            ]
        };
        assert_eq!(out(&s), [1; 4]);
        for _ in 0..RETRY_TICKS {
            s.end_tick();
        }
        assert_eq!(out(&s), [0; 4]);
    }
}
