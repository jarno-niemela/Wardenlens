//! The bounded append queue in front of the `SourceBuffer` (ADR 0008 section 8; task #305).
//!
//! A `SourceBuffer` takes one append at a time, so units wait here while one is in progress. The queue is bounded in
//! bytes and in units. **When it is full it drops to the next init segment or keyframe**: every queued fragment goes
//! (they could only be decoded by a client that has them all), and fragments are refused until a keyframe or a new
//! init segment arrives, so what is appended next can always start a decoder. An init segment still waiting to be
//! appended survives an overflow of fragments: nothing plays without it. A **new** init segment starts a new stream
//! and replaces everything queued, older init segments included, so at most one init segment ever waits.

use std::collections::VecDeque;

use super::{MAX_UNIT, Unit, UnitKind};

/// The most bytes the queue holds: two of the largest unit a stream can carry ([`MAX_UNIT`]), so the largest init
/// segment and a keyframe of the largest size fit together, and a unit that is refused is refused for the stream's
/// state and never for its own size.
pub const MAX_QUEUE_BYTES: usize = 2 * MAX_UNIT;

/// The most units the queue holds.
pub const MAX_QUEUE_UNITS: usize = 256;

/// What [`AppendQueue::push`] did with a unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// The unit is queued.
    Queued,
    /// The queue was full: `dropped` queued fragments were discarded, and the unit was queued (it is an entry point).
    OverflowResumed {
        /// How many fragments were discarded.
        dropped: usize,
    },
    /// The queue was full and the unit is not an entry point: it and `dropped` queued fragments were discarded, and
    /// fragments are refused until the next keyframe or init segment.
    OverflowSkipping {
        /// How many queued fragments were discarded (the refused unit is not counted).
        dropped: usize,
    },
    /// The unit was refused because the queue is skipping to the next keyframe.
    Skipped,
}

/// A queue of units to append, bounded in bytes and in units.
#[derive(Debug, Default)]
pub struct AppendQueue {
    items: VecDeque<Unit>,
    bytes: usize,
    skipping: bool,
}

impl AppendQueue {
    /// An empty queue.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            items: VecDeque::new(),
            bytes: 0,
            skipping: false,
        }
    }

    /// Units waiting.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether no unit waits.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Bytes waiting.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether fragments are being refused until the next keyframe or init segment.
    #[must_use]
    pub const fn is_skipping(&self) -> bool {
        self.skipping
    }

    /// Queues `unit` under the rules in the module docs.
    pub fn push(&mut self, unit: Unit) -> Pushed {
        match unit.kind {
            UnitKind::Init => {
                // A new init segment starts a new stream: everything queued, an older init included, belongs to the
                // old one. At most one init waits, whatever a body or a socket sends.
                let dropped = self.items.len();
                self.items.clear();
                self.bytes = 0;
                self.skipping = false;
                self.enqueue(unit);
                if dropped > 0 {
                    Pushed::OverflowResumed { dropped }
                } else {
                    Pushed::Queued
                }
            }
            UnitKind::Fragment { keyframe } => {
                if self.skipping {
                    if !keyframe {
                        return Pushed::Skipped;
                    }
                    self.skipping = false;
                }
                if self.fits(&unit) {
                    self.enqueue(unit);
                    return Pushed::Queued;
                }
                let dropped = self.drop_fragments();
                if keyframe && self.fits(&unit) {
                    self.enqueue(unit);
                    Pushed::OverflowResumed { dropped }
                } else {
                    self.skipping = true;
                    Pushed::OverflowSkipping { dropped }
                }
            }
        }
    }

    /// The next unit to append.
    pub fn pop(&mut self) -> Option<Unit> {
        let unit = self.items.pop_front()?;
        self.bytes = self.bytes.saturating_sub(unit.bytes.len());
        Some(unit)
    }

    fn fits(&self, unit: &Unit) -> bool {
        self.items.len() < MAX_QUEUE_UNITS
            && self
                .bytes
                .checked_add(unit.bytes.len())
                .is_some_and(|total| total <= MAX_QUEUE_BYTES)
    }

    fn enqueue(&mut self, unit: Unit) {
        self.bytes = self.bytes.saturating_add(unit.bytes.len());
        self.items.push_back(unit);
    }

    /// Drops every queued fragment and keeps the init segments; returns how many fragments went.
    fn drop_fragments(&mut self) -> usize {
        let before = self.items.len();
        self.items.retain(Unit::is_init);
        self.bytes = self.items.iter().map(|u| u.bytes.len()).sum();
        before.saturating_sub(self.items.len())
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
