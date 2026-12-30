//! What a user says about an event (ADR 0017 sections 7 and 8, ticket #841): it is no false alarm.
//!
//! `Verdict::Real` is final for everybody ([`Verdict::may_become`]), so nothing that comes later, from
//! the judge, a timer, the close or a stop, hides the event again.

use super::engine::{Engine, EngineInput};
use super::verdict::JUDGED_KIND;
use super::{Arrival, Change, Event, EventId, EventKind, Transition, Verdict};
use crate::camera::CameraId;

/// What the engine did with a user's word that an event is real.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    /// The event is real now, or was already.
    Real,
    /// The event is of a kind that is never judged.
    WrongKind,
    /// The engine does not hold the event: it closed more than 30 s ago, or it never existed. The
    /// store knows, and the engine will say nothing about that event any more.
    NotHeld,
}

impl Engine {
    /// A user says at `at` that event `id` is no false alarm. What was due before `at` happens first. A
    /// change is appended to `out` as one `Updated`.
    pub fn make_real(&mut self, id: EventId, at: Arrival, out: &mut Vec<Transition>) -> Review {
        self.step(EngineInput::Tick(at), out);
        let now = self.advance(at);
        let Some((camera, kind)) = self.holder_of(id, now) else {
            return Review::NotHeld;
        };
        if kind != JUDGED_KIND {
            return Review::WrongKind;
        }
        let verdict = Verdict::Real;
        self.step(
            EngineInput::Judged {
                id,
                camera,
                verdict,
                at,
            },
            out,
        );
        Review::Real
    }

    /// The camera and the kind of event `id`, if it is held at `now`. O(keys): for a user's click, not
    /// for the hot path.
    fn holder_of(&self, id: EventId, now: u64) -> Option<(CameraId, EventKind)> {
        self.keys.iter().find_map(|(camera, kinds)| {
            let (kind, _) = kinds.iter().find(|(_, k)| k.holds(id, now))?;
            Some((camera.clone(), *kind))
        })
    }

    /// The transition that tells of `event`, which the engine does not hold and the store has changed. It
    /// gets its number from the engine, so that every subscriber sees one order.
    pub fn announce(&mut self, event: Event) -> Transition {
        self.shared.seq = self.shared.seq.saturating_add(1);
        Transition {
            seq: self.shared.seq,
            change: Change::Updated,
            event,
        }
    }
}
