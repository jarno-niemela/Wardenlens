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
    /// For the steps `todo` over `segments`, without what `excluded` names. Empty when `todo`
    /// deletes nothing on the archive.
    pub(crate) fn new(
        todo: &[Step],
        segments: &[StoredSegment],
        subjects: &Subjects,
        excluded: impl Fn(SegmentId) -> bool,
    ) -> Self {
        let (mut needed, mut passing) = (false, HashSet::new());
        for step in todo {
            match step.kind {
                Kind::DeleteArchived { after_move } => {
                    needed = true;
                    if after_move {
                        passing.insert(step.id);
                    }
                }
                Kind::DeleteQuarantined(_) => needed = true,
                Kind::Move { .. } | Kind::DeleteHot => {}
            }
        }
        if !needed {
            return Self::default();
        }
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
