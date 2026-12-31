//! How many `motion` events of each camera got which verdict since the start (ADR 0017 section 8). In memory only.

use std::collections::{BTreeMap, VecDeque};

use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{Event, EventId, FilterReason, Verdict};

/// Closed events per camera that a late verdict can still move from one count to another. The engine keeps
/// at most 14 for one.
const MOVABLE: usize = 16;

/// The closed `motion` events of one camera, by their verdict now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct VerdictCounts {
    pub(crate) real: u64,
    /// Shown without a judgement: no analysis, no evidence in time, or doubt.
    pub(crate) none: u64,
    /// By [`FilterReason`], in the order of [`FilterReason::ALL`].
    pub(crate) filtered: [u64; FilterReason::ALL.len()],
}

impl VerdictCounts {
    /// `None` for `Pending`, which is no result.
    fn of(&mut self, verdict: Verdict) -> Option<&mut u64> {
        match verdict {
            Verdict::Pending => None,
            Verdict::Real => Some(&mut self.real),
            Verdict::None => Some(&mut self.none),
            Verdict::Filtered(reason) => {
                let place = FilterReason::ALL.iter().position(|r| *r == reason)?;
                self.filtered.get_mut(place)
            }
        }
    }
}

#[derive(Debug, Default)]
struct OfCamera {
    counts: VerdictCounts,
    latest: VecDeque<(EventId, Verdict)>,
}

/// Counts every closed `motion` event once.
#[derive(Debug, Default)]
pub(super) struct Tally(BTreeMap<CameraId, OfCamera>);

impl Tally {
    /// Heeds the state of an event after a change.
    pub(super) fn count(&mut self, event: &Event) {
        let (id, now) = (event.id(), event.verdict());
        if event.is_open() || !Verdict::applies_to(event.kind()) {
            return;
        }
        if !self.0.contains_key(event.camera()) {
            self.0.insert(event.camera().clone(), OfCamera::default());
        }
        let Some(OfCamera { counts, latest }) = self.0.get_mut(event.camera()) else {
            return;
        };
        if let Some((_, counted)) = latest.iter_mut().find(|(known, _)| *known == id) {
            if let Some(count) = counts.of(std::mem::replace(counted, now)) {
                *count = count.saturating_sub(1);
            }
        } else {
            if latest.len() >= MOVABLE {
                latest.pop_front();
            }
            latest.push_back((id, now));
        }
        if let Some(count) = counts.of(now) {
            *count = count.saturating_add(1);
        }
    }

    /// As [`Tally::count`], for an event of any age: one that is not remembered was counted long ago, and its verdict of
    /// then is not known, so it stays where it is.
    pub(super) fn correct(&mut self, event: &Event) {
        let is_known = |of: &OfCamera| of.latest.iter().any(|(id, _)| *id == event.id());
        if self.0.get(event.camera()).is_some_and(is_known) {
            self.count(event);
        }
    }

    pub(super) fn counts(&self) -> Vec<(CameraId, VerdictCounts)> {
        let of = |(camera, of): (&CameraId, &OfCamera)| (camera.clone(), of.counts);
        self.0.iter().map(of).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{T0, ev};
    use super::*;

    /// A service that runs for months remembers no more events than it needs.
    #[test]
    fn only_the_events_that_can_still_change_are_remembered() {
        let mut tally = Tally::default();
        for id in 1..=100 {
            let end = Some((T0 + 1, wardenlens_core::events::EndReason::Stopped));
            tally.count(&ev(id, "cam-a", T0, end));
        }
        let of = tally.0.values().next().unwrap();
        assert_eq!((of.latest.len(), of.counts.none), (MOVABLE, 100));
    }
}
