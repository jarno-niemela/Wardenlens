//! What may be deleted instead when a file refuses: the archive's files, and the main disk's rows
//! that a plan leaves alone, both oldest first.

use std::collections::{HashMap, HashSet, VecDeque};

use wardenlens_core::storage::{SegmentId, StoredSegment, Tier};
use wardenlens_core::time::Timestamp;

use crate::steps::{Kind, Place, Reason, Step, Subjects};

/// The files of the archive that may be deleted now, in the order of the plan. The loop takes the
/// first each time a deletion is due, so nothing goes before something older that can go.
#[derive(Debug, Default)]
pub(crate) struct Candidates {
    queue: VecDeque<(Timestamp, Step)>,
    /// What the plan moves in and deletes again: a candidate from the moment it has arrived.
    passing: HashMap<SegmentId, Timestamp>,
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
    /// For the steps `todo` over `segments`, without what `excluded` names.
    pub(crate) fn new(
        todo: &[Step],
        segments: &[StoredSegment],
        subjects: &Subjects,
        excluded: impl Fn(SegmentId) -> bool,
    ) -> Self {
        if todo.is_empty() {
            return Self::default();
        }
        let passes = |s: &&Step| s.kind == Kind::DeleteArchived { after_move: true };
        let passing: HashSet<SegmentId> = todo.iter().filter(passes).map(|s| s.id).collect();
        let mut queue = Vec::new();
        let mut arriving = HashMap::new();
        for s in segments {
            let kind = match subjects.get(&s.id) {
                Some((Place::Archive, _)) => Kind::DeleteArchived { after_move: false },
                Some((Place::Quarantine(at), _)) => Kind::DeleteQuarantined(*at),
                Some((Place::Hot, _)) if passing.contains(&s.id) => {
                    arriving.insert(s.id, s.ended_at);
                    continue;
                }
                _ => continue,
            };
            if !excluded(s.id) {
                queue.push((s.ended_at, deletion(s.id, s.bytes, kind)));
            }
        }
        queue.sort_unstable_by_key(|(ended_at, s)| (*ended_at, s.id));
        Self {
            queue: queue.into(),
            passing: arriving,
        }
    }

    /// A segment has moved into the archive.
    pub(crate) fn arrived(&mut self, id: SegmentId, bytes: u64) {
        if let Some(ended_at) = self.passing.remove(&id) {
            let older = |(at, s): &(Timestamp, Step)| (*at, s.id) < (ended_at, id);
            let step = deletion(id, bytes, Kind::DeleteArchived { after_move: true });
            let at = self.queue.partition_point(older);
            self.queue.insert(at, (ended_at, step));
        }
    }

    pub(crate) fn take_oldest(&mut self) -> Option<Step> {
        self.queue.pop_front().map(|(_, step)| step)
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
        let mut c = Candidates::new(&todo, &segments, &subjects, two);
        c.arrived(SegmentId::new(7), 10);
        c.arrived(SegmentId::new(8), 10);
        let all: Vec<Step> = std::iter::from_fn(|| c.take_oldest()).collect();
        assert_eq!(all[1].kind, after);
        assert_eq!(ids(all), [1, 7, 5]);
        assert!(c.is_empty());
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
