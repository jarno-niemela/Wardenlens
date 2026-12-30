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
/// main disk's own video is never frozen: there is nothing to fall back to. Nor is its quarantine
/// below the emergency reserve.
const FREEZE_TICKS: u32 = 10;

/// Failed moves after which a file that cannot be read may be deleted for the emergency reserve.
const UNREAD_TRIES: u32 = 2;

/// The files of one kind that refused. A file that is gone leaves with the next complete listing,
/// so this is bounded by the rows, or by the quarantine listing.
///
/// `failing_ticks` only decides whether all of the kind is held back (frozen). The wait of `retry`
/// runs while anything is held back, and a retry that is due lets in everything, frozen or not, so
/// nothing is held back for ever. In a retry the files go in the order of their last try, the
/// longest ago first ([`last_try`](Self::last_try)): each of them has its turn, also while others
/// go on failing. Failed moves are the exception: their retry lets in only those whose last try is
/// the longest ago ([`failed_among`](Self::failed_among)), and as every failure in it counts as a
/// try, the others have their turn in a later one. Rows are asked for with [`held_back`](Self::held_back) (for the
/// archive's the loop itself adds the freeze), quarantined files with [`excluded`](Self::excluded).
#[derive(Debug)]
pub(crate) struct Stuck<K> {
    failures: HashMap<K, Failure>,
    /// The number of this tick, from 1.
    tick: u32,
    /// Failures of a file that do not count yet.
    forgiven: u32,
    /// Ticks with failures only, since a deletion last worked.
    failing_ticks: u32,
    retry: Retry,
    /// Failures in this tick.
    failed: usize,
    /// The tick before had failures.
    failed_before: bool,
    /// A deletion worked in this tick.
    deleted: bool,
}

/// What is known of a file whose tries failed.
#[derive(Debug, Clone, Copy, Default)]
struct Failure {
    /// Failed tries.
    tries: u32,
    /// The tick of the last one.
    last: u32,
}

/// When the files that are held back are tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retry {
    /// Ticks since the last retry in which anything was held back.
    Waited(u32),
    /// Until a tick in which something refuses (a move: fails, whatever the cause). One that only deletes may not have come to the
    /// files that refused before. The number counts the ticks it has lasted.
    Due(u32),
}

impl<K> Default for Stuck<K> {
    fn default() -> Self {
        Self {
            failures: HashMap::new(),
            tick: 1,
            forgiven: 0,
            failing_ticks: 0,
            retry: Retry::Waited(0),
            failed: 0,
            failed_before: false,
            deleted: false,
        }
    }
}

impl<K: Eq + Hash + Clone> Stuck<K> {
    /// Only failures since a deletion last worked, in one whole tick or in this one so far.
    pub(crate) const fn refusing(&self) -> bool {
        self.failing_ticks > 0 || (self.failed > 0 && !self.deleted)
    }

    /// Whether failures leave half of the `actions` of a tick to others, or with one action every
    /// second tick.
    pub(crate) const fn leaves_half(&self, actions: usize) -> bool {
        self.failed < actions.div_ceil(2) && !(actions == 1 && self.failed_before)
    }

    /// Nothing of this kind counts as deletable.
    pub(crate) const fn frozen(&self) -> bool {
        self.failing_ticks >= FREEZE_TICKS
    }

    /// The next deletions are a retry.
    pub(crate) fn retrying(&self) -> bool {
        matches!(self.retry, Retry::Due(_))
    }

    /// A retry after a freeze, in its first ticks: it begins with the files that never refused,
    /// when a plan gives up video for want of them.
    pub(crate) const fn thawing(&self) -> bool {
        self.frozen() && matches!(self.retry, Retry::Due(n) if n < RETRY_TICKS)
    }

    /// How often `key` failed.
    pub(crate) fn tries(&self, key: &K) -> u32 {
        self.failures.get(key).map_or(0, |f| f.tries)
    }

    /// The number of the tick in which `key` last failed; 0 when it did not. A retry begins with
    /// the files that failed, the lowest number first, so none that goes on failing hides another.
    pub(crate) fn last_try(&self, key: &K) -> u32 {
        self.failures.get(key).map_or(0, |f| f.last)
    }

    /// The files among `all` that failed; when a retry is due, only those that failed in this very
    /// tick: none is tried twice in it. When `all` is `complete`, files that are not in it are
    /// forgotten.
    pub(crate) fn held_back<'a>(
        &mut self,
        all: impl Iterator<Item = &'a K>,
        complete: bool,
    ) -> HashSet<K>
    where
        K: 'a,
    {
        let mut failed = self.known_among(all, complete);
        if self.retrying() {
            failed.retain(|k| self.last_try(k) == self.tick);
        }
        failed
    }

    /// The files among `all` that failed and must not be chosen now. A retry lets in those whose
    /// last try is the longest ago, so files that go on failing, new ones too, never hide another.
    /// When `all` is `complete`, files that are not in it are forgotten.
    pub(crate) fn failed_among<'a>(
        &mut self,
        all: impl Iterator<Item = &'a K>,
        complete: bool,
    ) -> HashSet<K>
    where
        K: 'a,
    {
        let mut found = self.known_among(all, complete);
        if self.retrying() {
            let first = found.iter().map(|k| self.last_try(k)).min().unwrap_or(0);
            found.retain(|k| self.last_try(k) > first);
        }
        found
    }

    /// The files among `all` that failed, those forgiven left out.
    fn known_among<'a>(&mut self, all: impl Iterator<Item = &'a K>, complete: bool) -> HashSet<K>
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
        found.retain(|k| self.tries(k) > self.forgiven);
        found
    }

    /// As [`held_back`](Self::held_back), but everything while frozen, unless they
    /// are needed `at_once`.
    pub(crate) fn excluded<'a>(
        &mut self,
        all: impl Iterator<Item = &'a K> + Clone,
        complete: bool,
        at_once: bool,
    ) -> HashSet<K>
    where
        K: 'a,
    {
        if self.frozen() && !self.retrying() && !at_once {
            return all.cloned().collect();
        }
        self.held_back(all, complete)
    }

    /// Try all of them again: the archive came or went, and with it perhaps the cause. The count of
    /// failing ticks stays, or an archive that comes and goes would never be given up. While frozen
    /// this is a retry; if the last one was in the tick before, it waits one tick, so that such an
    /// archive does not take every action.
    fn forget(&mut self) {
        self.failures.clear();
        self.retry = match self.retry {
            Retry::Waited(1..) | Retry::Due(_) if self.frozen() => Retry::Due(0),
            _ => Retry::Waited(0),
        };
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
            self.failed = self.failed.saturating_add(1);
            let failure = self.failures.entry(key.clone()).or_default();
            failure.tries = failure.tries.saturating_add(1);
            failure.last = self.tick;
        }
    }

    pub(crate) fn end_tick(&mut self) {
        self.tick = self.tick.saturating_add(1);
        self.failed_before = self.failed > 0;
        if self.failed_before && !self.deleted {
            self.failing_ticks = self.failing_ticks.saturating_add(1);
        }
        let holds = self.frozen() || !self.failures.is_empty();
        self.retry = match self.retry {
            Retry::Due(_) if self.failed_before => Retry::Waited(0),
            Retry::Due(n) => Retry::Due(n.saturating_add(1)),
            Retry::Waited(n) if holds && n.saturating_add(1) >= RETRY_TICKS => Retry::Due(0),
            Retry::Waited(n) if holds => Retry::Waited(n.saturating_add(1)),
            waited @ Retry::Waited(_) => waited,
        };
        self.failed = 0;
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

    /// The move of `id` failed, and not for a reason of its own. When it was let in by a retry that
    /// counts too: the next one lets in others, however long the archive or the index refuses `id`.
    pub(crate) fn retried_in_vain(&mut self, id: SegmentId) {
        if self.moves.tries(&id) > self.moves.forgiven {
            self.not_moved(id, false);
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
        let mut v: Vec<u32> = s.excluded(all.iter(), false, false).into_iter().collect();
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
    fn a_retry_takes_the_files_in_the_order_of_their_last_try_and_one_success_frees_all() {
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
        // All are let in; 1 was tried last, so the others go first.
        assert!(s.last_try(&1) > s.last_try(&2) && s.last_try(&2) == s.last_try(&3));
        assert_eq!(out(&mut s, 0..4), Vec::<u32>::new());
        assert_eq!([1, 2, 3].map(|k| s.tries(&k)), [2, 1, 1]);
        s.record(&0, true);
        assert_eq!(s.tries(&1), 2, "another file says nothing about these");
        s.record(&2, true);
        assert_eq!([1, 2, 3].map(|k| s.tries(&k)), [0; 3]);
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
        // The retry takes all, those never tried first.
        assert_eq!(out(&mut s, 0..20), Vec::<u32>::new());
        assert_eq!((s.tries(&9), s.tries(&10)), (1, 0));
        s.record(&10, false);
        s.end_tick();
        assert_eq!(out(&mut s, 0..20).len(), 20, "still nothing");
        idle(&mut s, 16);
        s.record(&11, true);
        s.end_tick();
        assert_eq!(out(&mut s, 0..20), Vec::<u32>::new(), "the retry goes on");
        s.record(&3, false);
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
            s.hot.held_back([id].iter(), true).len(),
            s.archive.held_back([id].iter(), true).len(),
            s.hot_quarantine
                .excluded([file].into_iter(), true, false)
                .len(),
            s.archive_quarantine
                .excluded([file].into_iter(), true, false)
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
    fn a_retried_move_that_fails_for_any_cause_gives_the_others_their_turn() {
        let [one, two] = [1, 2].map(SegmentId::new);
        let mut s = StuckFiles::default();
        // The one with more failures failed last.
        for (id, times) in [(two, 2), (one, 3)] {
            for _ in 0..times {
                s.not_moved(id, true);
            }
            s.end_tick();
        }
        let held = |s: &mut StuckFiles| s.unmovable([one, two].iter(), true);
        let wait = |s: &mut StuckFiles| (0..RETRY_TICKS).for_each(|_| s.end_tick());
        wait(&mut s);
        assert_eq!(held(&mut s), HashSet::from([one]));
        s.retried_in_vain(two);
        s.end_tick();
        assert_eq!(held(&mut s), HashSet::from([one, two]), "the retry is over");
        wait(&mut s);
        assert_eq!(held(&mut s), HashSet::from([two]), "the other one's turn");
        // It is no failed read.
        assert_eq!(s.unread[&two], 2);
    }

    #[test]
    fn files_that_begin_to_fail_later_never_take_the_turn_of_one_that_failed_before() {
        // Every round one more file fails twice; the one of round 0 is tried in every retry it is
        // let in, and all of them go on failing.
        let mut s = StuckFiles::default();
        let all: Vec<_> = (0..40).map(SegmentId::new).collect();
        let mut tried = vec![0; all.len()];
        for round in 0..all.len() {
            for _ in 0..2 {
                s.not_moved(all[round], true);
                s.end_tick();
            }
            for _ in 0..RETRY_TICKS {
                s.end_tick();
            }
            let held = s.unmovable(all.iter(), true);
            let let_in: Vec<_> = (0..=round).filter(|n| !held.contains(&all[*n])).collect();
            assert_eq!(let_in.len(), 1, "round {round}: {let_in:?}");
            tried[let_in[0]] += 1;
            s.not_moved(all[let_in[0]], true);
            s.end_tick();
        }
        assert!(tried[..20].iter().all(|n| *n > 0), "{tried:?}");
    }

    #[test]
    fn a_failure_of_the_archive_says_nothing_about_a_segment_that_is_not_held_back() {
        let [new, once] = [1, 2].map(SegmentId::new);
        let mut s = StuckFiles::default();
        s.not_moved(once, false);
        for id in [new, once] {
            for _ in 0..3 {
                s.retried_in_vain(id);
            }
        }
        assert_eq!([new, once].map(|id| s.moves.tries(&id)), [0, 1]);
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
        let out = |s: &mut StuckFiles| s.archive_quarantine.excluded(all.iter(), true, false).len();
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
