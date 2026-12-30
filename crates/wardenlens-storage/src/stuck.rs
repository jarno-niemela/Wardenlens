//! Files whose deletion failed (ADR 0005 section 6, "Files that cannot be deleted"): they are left
//! out of the plan until a rare retry, so they cannot use up the actions of every tick.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use wardenlens_core::storage::SegmentId;

use crate::evict::Candidate;

/// Ticks between two retries.
const RETRY_TICKS: u32 = 16;
/// Ticks in which deletions failed and none worked, after which nothing of the kind counts as
/// deletable: with thousands of such files the main disk would else fill while each is tried. The
/// main disk's own video is never frozen: there is nothing to fall back to.
const FREEZE_TICKS: u32 = 10;

/// Failed moves after which a file that cannot be read may be deleted for the emergency reserve.
const UNREAD_TRIES: u32 = 2;

/// The files of one kind that refused. A file that is gone leaves with the next complete listing,
/// so this is bounded by the rows, or by the quarantine listing.
///
/// `failing_ticks` only decides whether all of the kind is held back (frozen); `wait` runs while
/// anything is held back, and when it is over `retrying` lets files in for the next tick that
/// deletes, frozen or not. Rows are asked for with [`failed_among`](Self::failed_among) (for the
/// archive's the loop itself adds the freeze), quarantined files with [`excluded`](Self::excluded).
#[derive(Debug)]
pub(crate) struct Stuck<K> {
    /// Failed tries per file.
    failures: HashMap<K, u32>,
    /// Failures of a file that do not count yet.
    forgiven: u32,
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
            forgiven: 0,
            failing_ticks: 0,
            wait: 0,
            retrying: false,
            failed: false,
            deleted: false,
        }
    }
}

impl<K: Eq + Hash + Clone> Stuck<K> {
    /// Only failures since a deletion last worked, in one whole tick or in this one so far.
    pub(crate) const fn refusing(&self) -> bool {
        self.failing_ticks > 0 || (self.failed && !self.deleted)
    }

    /// Nothing of this kind counts as deletable.
    pub(crate) const fn frozen(&self) -> bool {
        self.failing_ticks >= FREEZE_TICKS
    }

    /// The files among `all` that failed and must not be chosen now. A retry lets in those with
    /// the fewest failures, so one file that never goes does not hide the others. When `all` is
    /// `complete`, files that are not in it are forgotten.
    pub(crate) fn failed_among<'a>(
        &mut self,
        all: impl Iterator<Item = &'a K>,
        complete: bool,
    ) -> HashSet<K>
    where
        K: 'a,
    {
        if self.failures.is_empty() {
            return HashSet::new();
        }
        let mut found: HashSet<K> = all
            .filter(|k| self.failures.contains_key(*k))
            .cloned()
            .collect();
        if complete {
            self.failures.retain(|k, _| found.contains(k));
        }
        let failures = |k: &K| self.failures.get(k).copied().unwrap_or(0);
        found.retain(|k| failures(k) > self.forgiven);
        if self.retrying {
            let fewest = found.iter().map(failures).min().unwrap_or(0);
            found.retain(|k| failures(k) > fewest);
        }
        found
    }

    /// As [`failed_among`](Self::failed_among), but everything while frozen. A retry then takes
    /// the files never tried first.
    pub(crate) fn excluded<'a>(
        &mut self,
        all: impl Iterator<Item = &'a K> + Clone,
        complete: bool,
    ) -> HashSet<K>
    where
        K: 'a,
    {
        if !self.frozen() {
            return self.failed_among(all, complete);
        }
        let untried = |k: &&K| !self.failures.contains_key(*k);
        if !self.retrying {
            return all.cloned().collect();
        }
        if all.clone().any(|k| untried(&k)) {
            return all.filter(|k| !untried(k)).cloned().collect();
        }
        self.failed_among(all, complete)
    }

    /// Whether `key` refused before: a retry begins with these.
    pub(crate) fn refused(&self, key: &K) -> bool {
        self.failures.contains_key(key)
    }

    /// Try all of them again: the archive came or went, and with it perhaps the cause. The count of
    /// failing ticks stays, or an archive that comes and goes would never be given up. While frozen
    /// this is a retry; if the last one was in the tick before, it waits one tick, so that such an
    /// archive does not take every action.
    fn forget(&mut self) {
        self.failures.clear();
        self.retrying = self.frozen() && self.wait > 0;
        self.wait = 0;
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
        } else if self.frozen() || !self.failures.is_empty() {
            self.wait = self.wait.saturating_add(1);
            self.retrying = self.wait >= RETRY_TICKS;
        }
        self.failed = false;
        self.deleted = false;
    }
}

/// What refused, per tier and kind.
#[derive(Debug)]
pub(crate) struct StuckFiles {
    pub(crate) hot: Stuck<SegmentId>,
    pub(crate) archive: Stuck<SegmentId>,
    pub(crate) hot_quarantine: Stuck<Candidate>,
    pub(crate) archive_quarantine: Stuck<Candidate>,
    /// Segments of the main disk that could not be moved for a reason of their own.
    pub(crate) moves: Stuck<SegmentId>,
    /// How often the move of one of these failed because its file cannot be read.
    unread: HashMap<SegmentId, u32>,
}

impl Default for StuckFiles {
    fn default() -> Self {
        Self {
            hot: Stuck::default(),
            archive: Stuck::default(),
            hot_quarantine: Stuck::default(),
            archive_quarantine: Stuck::default(),
            // A read can fail once: the next tick tries the same segment again.
            moves: Stuck {
                forgiven: 1,
                ..Stuck::default()
            },
            unread: HashMap::new(),
        }
    }
}

impl StuckFiles {
    /// The segments among the rows `hot` that cannot be moved now ([`Stuck::failed_among`]).
    pub(crate) fn unmovable<'a>(
        &mut self,
        hot: impl Iterator<Item = &'a SegmentId>,
        complete: bool,
    ) -> HashSet<SegmentId> {
        let found = self.moves.failed_among(hot, complete);
        let known = &self.moves.failures;
        self.unread.retain(|id, _| known.contains_key(id));
        found
    }

    /// The move of `id` failed for a reason of its own; `unread` when its file cannot be read.
    pub(crate) fn not_moved(&mut self, id: SegmentId, unread: bool) {
        self.moves.record(&id, false);
        if unread {
            let n = self.unread.entry(id).or_insert(0);
            *n = n.saturating_add(1);
        }
    }

    /// Whether the file of `id` could not be read twice: the first time may be chance.
    pub(crate) fn often_unread(&self, id: SegmentId) -> bool {
        self.unread.get(&id).is_some_and(|n| *n >= UNREAD_TRIES)
    }

    /// The file of `id` can be read after all: it moves as any other.
    pub(crate) fn read_again(&mut self, id: SegmentId) {
        self.moves.failures.remove(&id);
        self.unread.remove(&id);
    }

    pub(crate) fn end_tick(&mut self) {
        self.hot.end_tick();
        self.archive.end_tick();
        self.hot_quarantine.end_tick();
        self.archive_quarantine.end_tick();
        self.moves.end_tick();
    }

    /// The archive came or went: what failed there is tried again. The main disk's files keep their
    /// marks, or one that refuses would be tried in every tick of an archive that comes and goes.
    pub(crate) fn archive_changed(&mut self) {
        self.archive.forget();
        self.archive_quarantine.forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(s: &mut Stuck<u32>, all: std::ops::Range<u32>) -> Vec<u32> {
        let all: Vec<u32> = all.collect();
        let mut v: Vec<u32> = s.excluded(all.iter(), false).into_iter().collect();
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
        assert_eq!(out(&mut s, 0..4), vec![1]);
        idle(&mut s, 15);
        assert_eq!(out(&mut s, 0..4), vec![1]);
        idle(&mut s, 1);
        assert_eq!(out(&mut s, 0..4), Vec::<u32>::new());
        // The retry waits until something is deleted.
        idle(&mut s, 40);
        assert_eq!(out(&mut s, 0..4), Vec::<u32>::new());
        s.record(&1, false);
        idle(&mut s, 16);
        assert_eq!(out(&mut s, 0..4), vec![1]);
        idle(&mut s, 1);
        assert_eq!(out(&mut s, 0..4), Vec::<u32>::new());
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
        assert_eq!(out(&mut s, 0..4), vec![1, 2, 3]);
        idle(&mut s, 16);
        assert_eq!(
            out(&mut s, 0..4),
            vec![1],
            "1 failed twice: the others go first"
        );
        s.record(&0, true);
        assert_eq!(
            out(&mut s, 0..4),
            vec![1],
            "another file says nothing about these"
        );
        s.record(&2, true);
        assert_eq!(out(&mut s, 0..4), Vec::<u32>::new());
    }

    #[test]
    fn after_ten_ticks_of_failures_only_nothing_counts_as_deletable() {
        let mut s = Stuck::default();
        for k in 0..10 {
            assert_eq!(out(&mut s, 0..20).len(), usize::try_from(k).unwrap());
            s.record(&k, false);
            s.end_tick();
        }
        assert_eq!(out(&mut s, 0..20).len(), 20);
        idle(&mut s, 6);
        // The retry takes those never tried; when all were, those with the fewest failures.
        assert_eq!(out(&mut s, 0..20), (0..10).collect::<Vec<_>>());
        assert_eq!(out(&mut s, 0..10), Vec::<u32>::new());
        s.record(&10, false);
        s.end_tick();
        assert_eq!(out(&mut s, 0..20).len(), 20, "still nothing");
        idle(&mut s, 16);
        s.record(&11, true);
        s.end_tick();
        assert_eq!(
            out(&mut s, 0..20),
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
            assert!(out(&mut s, 90..95).is_empty(), "{k}");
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
        assert_eq!(out(&mut s, 90..95), Vec::<u32>::new());
        s.record(&10, false);
        s.end_tick();
        assert_eq!(out(&mut s, 90..95).len(), 5);
    }

    /// One deletion of each kind fails.
    fn fail(s: &mut StuckFiles, id: SegmentId, file: &Candidate) {
        s.hot.record(&id, false);
        s.archive.record(&id, false);
        s.hot_quarantine.record(file, false);
        s.archive_quarantine.record(file, false);
    }

    /// How many files of each kind are left out, asked for as the loop does.
    fn held_back(s: &mut StuckFiles, id: SegmentId, file: &Candidate) -> [usize; 4] {
        [
            s.hot.failed_among([id].iter(), true).len(),
            s.archive.failed_among([id].iter(), true).len(),
            s.hot_quarantine.excluded([file].into_iter(), true).len(),
            s.archive_quarantine
                .excluded([file].into_iter(), true)
                .len(),
        ]
    }

    #[test]
    fn every_kind_of_file_has_its_own_retry() {
        let file = Candidate::for_test(1);
        let id = SegmentId::new(1);
        let mut s = StuckFiles::default();
        fail(&mut s, id, &file);
        s.not_moved(id, false);
        assert_eq!(s.unmovable([id].iter(), true).len(), 0);
        s.not_moved(id, false);
        assert_eq!(held_back(&mut s, id, &file), [1; 4]);
        assert_eq!(s.unmovable([id].iter(), true).len(), 1);
        for _ in 0..RETRY_TICKS {
            s.end_tick();
        }
        assert_eq!(held_back(&mut s, id, &file), [0; 4]);
        assert_eq!(s.unmovable([id].iter(), true).len(), 0);
    }

    #[test]
    fn a_segment_that_left_takes_its_failed_reads_along() {
        let [one, two] = [1, 2].map(SegmentId::new);
        let mut s = StuckFiles::default();
        for id in [one, two] {
            s.not_moved(id, true);
            s.not_moved(id, true);
        }
        assert!(s.often_unread(one) && s.often_unread(two));
        assert_eq!(s.unmovable([two].iter(), true), HashSet::from([two]));
        assert_eq!(s.unread.len(), 1);
        s.read_again(two);
        assert!(!s.often_unread(two));
        assert_eq!(s.unmovable([two].iter(), true), HashSet::new());
    }

    #[test]
    fn a_file_that_is_gone_is_forgotten_but_only_by_a_complete_listing() {
        let mut s = Stuck::<u32>::default();
        s.record(&1, false);
        s.record(&2, false);
        assert_eq!(s.failed_among([1].iter(), false), HashSet::from([1]));
        assert_eq!(s.failures.len(), 2);
        assert_eq!(s.failed_among([1].iter(), true), HashSet::from([1]));
        assert_eq!(s.failures.len(), 1);
    }

    #[test]
    fn when_the_archive_comes_or_goes_only_its_own_files_are_tried_again() {
        let file = Candidate::for_test(1);
        let id = SegmentId::new(1);
        let mut s = StuckFiles::default();
        fail(&mut s, id, &file);
        for _ in 0..5 {
            s.end_tick();
        }
        s.archive_changed();
        assert_eq!(held_back(&mut s, id, &file), [1, 0, 1, 0]);
        // Those of the main disk keep their own retry; the archive's starts anew.
        fail(&mut s, id, &file);
        for _ in 0..RETRY_TICKS - 5 {
            s.end_tick();
        }
        assert_eq!(held_back(&mut s, id, &file), [0, 1, 0, 1]);
        for _ in 0..5 {
            s.end_tick();
        }
        assert_eq!(held_back(&mut s, id, &file), [0; 4]);
    }

    #[test]
    fn a_frozen_quarantine_is_tried_again_after_the_archive_changed() {
        let file = |n| Candidate::for_test(n);
        let all: Vec<Candidate> = (0..20).map(file).collect();
        let mut s = StuckFiles::default();
        let out = |s: &mut StuckFiles| s.archive_quarantine.excluded(all.iter(), true).len();
        for n in 0..10 {
            s.archive_quarantine.record(&file(n), false);
            s.end_tick();
        }
        assert_eq!(out(&mut s), 20, "frozen");
        s.archive_changed();
        assert_eq!(out(&mut s), 0, "a retry at once");
        // It fails: still frozen, and another change right after it does not make a retry due.
        s.archive_quarantine.record(&file(0), false);
        s.end_tick();
        s.archive_changed();
        assert_eq!(out(&mut s), 20);
        // The retry comes by itself although nothing is marked.
        for _ in 0..RETRY_TICKS - 1 {
            s.end_tick();
        }
        assert_eq!(out(&mut s), 20);
        s.end_tick();
        assert_eq!(out(&mut s), 0);
        s.archive_quarantine.record(&file(0), true);
        s.end_tick();
        assert_eq!(out(&mut s), 0, "not frozen any more");
    }
}
