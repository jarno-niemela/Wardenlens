//! The write queue of ADR 0007 section 6: an in-memory map keyed by event id that keeps the latest
//! transition per id, plus a FIFO of ids, with a soft and a hard limit. Pure and synchronous: the
//! hub owns it under the open-set mutex, so a step's `submit` calls and the open-set update are one
//! unit, and the orphan sweep reads the queue's ids in the same acquisition as the open set's.

use std::collections::{BTreeSet, HashMap, VecDeque};

use wardenlens_core::events::{EventId, Transition};

/// Entries after which a transition of an open event for a **new** id is dropped (one per key at the
/// registry's cap, ADR 0007 section 6).
pub(crate) const SOFT_LIMIT: usize = 8_192;
/// Entries after which the oldest closed event is dropped to make room for a new one.
pub(crate) const HARD_LIMIT: usize = 65_536;

/// What the queue dropped instead of storing. Every field only grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct QueueCounters {
    /// An open event with a new id refused at the soft limit (`events_write_overflow`); the
    /// event's `Closed` upserts the row later.
    pub(crate) write_overflow: u64,
    /// A closed event dropped at the hard ceiling (`events_lost_closed`): a health error.
    pub(crate) lost_closed: u64,
}

/// The queue. See the module documentation.
#[derive(Debug, Default)]
pub(crate) struct WriteQueue {
    entries: HashMap<EventId, Transition>,
    fifo: VecDeque<EventId>,
    /// Ids taken by [`WriteQueue::take_batch`] whose commit has not been reported yet.
    in_flight: BTreeSet<EventId>,
    counters: QueueCounters,
}

impl WriteQueue {
    /// Queues `t`. A transition for an id already queued replaces the queued one in place (it
    /// carries the whole event) unless it is older (a lower `seq`); the id keeps its FIFO position.
    pub(crate) fn submit(&mut self, t: Transition) {
        let id = t.event.id();
        if let Some(slot) = self.entries.get_mut(&id) {
            if t.seq >= slot.seq {
                *slot = t;
            }
            return;
        }
        // By the event, not by the change: a late verdict is an `Updated` of a closed event, and it may
        // have replaced the queued close.
        if t.event.is_open() && self.entries.len() >= SOFT_LIMIT {
            self.counters.write_overflow = self.counters.write_overflow.saturating_add(1);
            return;
        }
        if self.entries.len() >= HARD_LIMIT && !self.drop_oldest_closed() {
            // Everything queued is open, which the soft limit makes impossible at the ceiling; fail
            // closed rather than grow.
            self.counters.lost_closed = self.counters.lost_closed.saturating_add(1);
            return;
        }
        self.fifo.push_back(id);
        self.entries.insert(id, t);
    }

    fn drop_oldest_closed(&mut self) -> bool {
        let Some(pos) = self
            .fifo
            .iter()
            .position(|id| self.entries.get(id).is_some_and(|t| !t.event.is_open()))
        else {
            return false;
        };
        if let Some(id) = self.fifo.remove(pos) {
            self.entries.remove(&id);
        }
        self.counters.lost_closed = self.counters.lost_closed.saturating_add(1);
        true
    }

    /// Takes up to `n` entries in FIFO order and records their ids as in flight until
    /// [`WriteQueue::finish`].
    pub(crate) fn take_batch(&mut self, n: usize) -> Vec<Transition> {
        let mut out = Vec::new();
        while out.len() < n {
            let Some(id) = self.fifo.pop_front() else {
                break;
            };
            if let Some(t) = self.entries.remove(&id) {
                self.in_flight.insert(id);
                out.push(t);
            }
        }
        out
    }

    /// The batch with these ids was committed, or dropped for good.
    pub(crate) fn finish(&mut self, ids: impl IntoIterator<Item = EventId>) {
        for id in ids {
            self.in_flight.remove(&id);
        }
    }

    /// Entries waiting (not counting those in flight).
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing waits and nothing is in flight.
    pub(crate) fn is_idle(&self) -> bool {
        self.entries.is_empty() && self.in_flight.is_empty()
    }

    /// Every id the orphan sweep must keep: queued and in flight.
    pub(crate) fn ids(&self) -> impl Iterator<Item = EventId> + '_ {
        self.entries
            .keys()
            .copied()
            .chain(self.in_flight.iter().copied())
    }

    /// Whether a write of the event waits or is under way.
    pub(crate) fn holds(&self, id: EventId) -> bool {
        self.entries.contains_key(&id) || self.in_flight.contains(&id)
    }

    pub(crate) fn counters(&self) -> QueueCounters {
        self.counters
    }
}
