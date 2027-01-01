//! What may be deleted instead when a file refuses: the archive's files, and the main disk's rows
//! that a plan leaves alone, both oldest first.

use std::collections::{HashMap, HashSet, VecDeque};

use wardenlens_core::storage::{SegmentId, StoredSegment, Tier};
use wardenlens_core::time::Timestamp;

use crate::steps::{Kind, Place, Reason, Step, Subjects};

/// The files of the archive that may be deleted now, in the order of the plan. The loop takes the
/// first each time a deletion is due, so nothing goes before something older that can go. In a
/// retry the video that refused before comes before the other video, and any file that may refuse
/// comes first of all while the others are not enough: it decides what can still be reached.
#[derive(Debug, Default)]
pub(crate) struct Candidates {
    queue: VecDeque<Entry>,
    /// Bytes of `queue`, and of the archive's rows that are not loaded.
    bytes: u64,
    /// The part of `bytes` in files that may refuse.
    doubtful: u64,
    /// What the plan moves in and deletes again: a candidate from the moment it has arrived.
    passing: HashMap<SegmentId, Timestamp>,
}

#[derive(Debug)]
struct Entry {
    rank: Rank,
    step: Step,
    /// It refused before, or nothing of its kind goes at present.
    doubtful: bool,
}

type Rank = (Turn, Timestamp, SegmentId);

/// The derived order counts: quarantined files come before all video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Turn {
    Quarantined,
    /// The tick of its last refusal: the longest ago goes first.
    Refused(u32),
    Good,
}

const fn deletion(id: SegmentId, bytes: u64, kind: Kind) -> Step {
    let reason = Reason::OwnFloor;
    Step {
        id,
        bytes,
        kind,
        reason,
    }
}

impl Candidates {
    /// For the steps `todo` over `segments`, without what `excluded` names. `last_try` tells
    /// in which tick a file last refused (0: never); with `frozen` no video of the archive went for long.
    pub(crate) fn new(
        todo: &[Step],
        segments: &[StoredSegment],
        subjects: &Subjects,
        excluded: impl Fn(SegmentId) -> bool,
        last_try: impl Fn(SegmentId) -> u32,
        frozen: bool,
    ) -> Self {
        if todo.is_empty() {
            return Self::default();
        }
        let passes = |s: &&Step| s.kind == Kind::DeleteArchived { after_move: true };
        let passing: HashSet<SegmentId> = todo.iter().filter(passes).map(|s| s.id).collect();
        let mut queue = Vec::new();
        let mut arriving = HashMap::new();
        let (mut bytes, mut doubtful) = (0_u64, 0_u64);
        for s in segments {
            let place = subjects.get(&s.id).map(|(place, _)| *place);
            let kind = match place {
                Some(Place::Hot) => {
                    if passing.contains(&s.id) {
                        arriving.insert(s.id, s.ended_at);
                    }
                    continue;
                }
                _ if excluded(s.id) => continue,
                None => {
                    bytes = bytes.saturating_add(s.bytes);
                    continue;
                }
                Some(Place::Archive) => Kind::DeleteArchived { after_move: false },
                Some(Place::Quarantine(at)) => Kind::DeleteQuarantined(at),
            };
            bytes = bytes.saturating_add(s.bytes);
            let refused = last_try(s.id);
            let turn = match (kind, refused) {
                (Kind::DeleteQuarantined(_), _) => Turn::Quarantined,
                (_, 0) => Turn::Good,
                (_, n) => Turn::Refused(n),
            };
            let entry = Entry {
                rank: (turn, s.ended_at, s.id),
                step: deletion(s.id, s.bytes, kind),
                doubtful: refused > 0 || (frozen && turn != Turn::Quarantined),
            };
            if entry.doubtful {
                doubtful = doubtful.saturating_add(s.bytes);
            }
            queue.push(entry);
        }
        queue.sort_unstable_by_key(|e| e.rank);
        Self {
            queue: queue.into(),
            bytes,
            doubtful,
            passing: arriving,
        }
    }

    /// A segment has moved into the archive.
    pub(crate) fn arrived(&mut self, id: SegmentId, bytes: u64) {
        if let Some(ended_at) = self.passing.remove(&id) {
            let rank = (Turn::Good, ended_at, id);
            let step = deletion(id, bytes, Kind::DeleteArchived { after_move: true });
            let at = self.queue.partition_point(|e| e.rank < rank);
            let entry = Entry {
                rank,
                step,
                doubtful: false,
            };
            self.queue.insert(at, entry);
            self.bytes = self.bytes.saturating_add(bytes);
        }
    }

    /// The next file to delete; with `doubtful` the first that may refuse. Also whether it waits
    /// when the share of such files is spent: quarantined files do too.
    pub(crate) fn take_next(&mut self, doubtful: bool) -> Option<(Step, bool)> {
        let first = self.queue.iter().position(|e| e.doubtful || !doubtful);
        let Entry { step, doubtful, .. } = self.queue.remove(first.unwrap_or(0))?;
        self.bytes = self.bytes.saturating_sub(step.bytes);
        if doubtful {
            self.doubtful = self.doubtful.saturating_sub(step.bytes);
        }
        let waits = doubtful || matches!(step.kind, Kind::DeleteQuarantined(_));
        Some((step, waits))
    }

    /// The part of [`bytes`](Self::bytes) that nothing speaks against.
    pub(crate) const fn sure_bytes(&self) -> u64 {
        self.bytes.saturating_sub(self.doubtful)
    }

    /// Bytes that can still be deleted.
    pub(crate) const fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// The rows of the main disk that `todo` leaves alone, oldest first, without what `excluded` names.
pub(crate) fn hot_spares(
    todo: &[Step],
    segments: &[StoredSegment],
    excluded: impl Fn(SegmentId) -> bool,
) -> VecDeque<Step> {
    let named: HashSet<SegmentId> = todo.iter().map(|s| s.id).collect();
    let mut spares: Vec<&StoredSegment> = segments
        .iter()
        .filter(|s| s.tier == Tier::Hot && !named.contains(&s.id) && !excluded(s.id))
        .collect();
    spares.sort_unstable_by_key(|s| (s.ended_at, s.id));
    spares
        .into_iter()
        .map(|s| deletion(s.id, s.bytes, Kind::DeleteHot))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(id, tier, time)`, 10 bytes each.
    fn world(rows: &[(u64, Tier, i64)]) -> (Vec<StoredSegment>, Subjects) {
        let segments: Vec<StoredSegment> = rows
            .iter()
            .map(|(id, tier, at)| StoredSegment {
                id: SegmentId::new(*id),
                tier: *tier,
                bytes: 10,
                ended_at: Timestamp::from_unix_millis(*at),
            })
            .collect();
        let place = |s: &StoredSegment| match s.tier {
            Tier::Hot => Place::Hot,
            _ => Place::Archive,
        };
        let subjects = segments.iter().map(|s| (s.id, (place(s), s.bytes)));
        let subjects = subjects.collect();
        (segments, subjects)
    }

    fn ids(steps: impl IntoIterator<Item = Step>) -> Vec<u64> {
        steps.into_iter().map(|s| s.id.as_u64()).collect()
    }

    #[test]
    fn the_archives_oldest_come_first_and_arrivals_take_their_place() {
        // Two rows were archived out of order: 5 and 6 are newer than 7 on the hot tier.
        let rows = [
            (6, Tier::Archive, 60),
            (1, Tier::Archive, 10),
            (5, Tier::Archive, 50),
            (2, Tier::Archive, 20),
            (7, Tier::Hot, 40),
            (8, Tier::Hot, 45),
        ];
        let (segments, mut subjects) = world(&rows);
        // A row that is not loaded is never a candidate.
        subjects.remove(&SegmentId::new(6));
        let after = Kind::DeleteArchived { after_move: true };
        let todo = [deletion(SegmentId::new(7), 10, after)];
        let two = |id: SegmentId| id.as_u64() == 2;
        let tries = |id: SegmentId| match id.as_u64() {
            1 => 2,
            5 => 1,
            _ => 0,
        };
        let mut c = Candidates::new(&todo, &segments, &subjects, two, tries, false);
        // 1, 5 and the one that is not loaded.
        assert_eq!(c.bytes(), 30);
        c.arrived(SegmentId::new(7), 10);
        c.arrived(SegmentId::new(8), 10);
        assert_eq!(c.bytes(), 40);
        let all: Vec<Step> =
            std::iter::from_fn(|| c.take_next(false).map(|(step, _)| step)).collect();
        assert_eq!(all[2].kind, after);
        // 5 refused once and 1 twice.
        assert_eq!(ids(all), [5, 1, 7]);
        assert!(c.is_empty());
        assert_eq!(c.bytes(), 10);
    }

    #[test]
    fn a_file_that_may_refuse_comes_first_when_it_is_asked_for() {
        let rows = [
            (1, Tier::Archive, 10),
            (2, Tier::Archive, 20),
            (3, Tier::Archive, 30),
            (4, Tier::Archive, 40),
        ];
        let (segments, mut subjects) = world(&rows);
        for (id, at) in [(1, 0), (2, 1)] {
            subjects.insert(SegmentId::new(id), (Place::Quarantine(at), 10));
        }
        let todo = [deletion(SegmentId::new(9), 10, Kind::DeleteHot)];
        // 2 is quarantined and refused, 4 is video that refused.
        let tries = |id: SegmentId| u32::from(id.as_u64().is_multiple_of(2));
        let new = |frozen| Candidates::new(&todo, &segments, &subjects, |_| false, tries, frozen);
        let mut c = new(false);
        let mut taken = Vec::new();
        for (doubtful, sure) in [(true, 20), (false, 10), (true, 10), (true, 0)] {
            taken.extend(c.take_next(doubtful).map(|(step, _)| step));
            assert_eq!(c.sure_bytes(), sure, "{taken:?}");
        }
        assert_eq!(ids(taken), [2, 1, 4, 3]);
        // While no video goes, all of it may refuse; the quarantine has its own count.
        assert_eq!(new(true).sure_bytes(), 10);
    }

    #[test]
    fn spares_are_the_hot_rows_the_plan_leaves_alone_oldest_first() {
        let rows = [
            (4, Tier::Hot, 40),
            (1, Tier::Archive, 10),
            (3, Tier::Hot, 30),
            (2, Tier::Hot, 20),
            (5, Tier::Hot, 50),
        ];
        let (segments, _) = world(&rows);
        let todo = [deletion(SegmentId::new(2), 10, Kind::DeleteHot)];
        let four = |id: SegmentId| id.as_u64() == 4;
        assert_eq!(ids(hot_spares(&todo, &segments, four)), [3, 5]);
    }
}
