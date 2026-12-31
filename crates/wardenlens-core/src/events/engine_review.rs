//! What a user says about an event (ADR 0017 sections 7, 8 and 12, ticket #841): it is no false alarm.
//!
//! The store comes first, so the engine hears of it when it is stored. `Verdict::Real` is final for
//! everybody ([`Verdict::may_become`]): nothing that comes later, from the judge, a timer, the close or a
//! stop, hides the event again.

use super::engine::{Engine, EngineInput};
use super::{Arrival, Change, Event, Transition, Verdict};

impl Engine {
    /// At `at` the engine hears that a user has made `stored` real, and that this is how it is stored now.
    /// What was due before `at` happens first.
    ///
    /// The engine makes its own event real if it holds it, open or for its time after the close, and
    /// appends one `Updated` to `out` if that is a change. It may know more of the event than the store.
    /// Otherwise it returns the transition that tells of the stored event, numbered as its own are, so that
    /// every subscriber sees one order; it is not to be stored again. `None` also for an event that is
    /// open in the store and not here: nobody would tell of its close.
    pub fn made_real(
        &mut self,
        stored: Event,
        at: Arrival,
        out: &mut Vec<Transition>,
    ) -> Option<Transition> {
        if self.real_if_held(&stored, at, out) || stored.is_open() {
            return None;
        }
        self.shared.seq = self.shared.seq.saturating_add(1);
        Some(Transition {
            seq: self.shared.seq,
            change: Change::Updated,
            event: stored,
        })
    }

    /// As [`Engine::made_real`], for an event that the store had as real before: only the engine's own event
    /// can still differ, so there is nothing to tell of one that it does not hold. Whether it holds it.
    pub fn real_if_held(&mut self, stored: &Event, at: Arrival, out: &mut Vec<Transition>) -> bool {
        self.step(EngineInput::Tick(at), out);
        let now = self.advance(at);
        let (id, camera) = (stored.id(), stored.camera());
        let key = self.keys.get(camera).and_then(|k| k.get(&stored.kind()));
        let is_held = key.is_some_and(|k| k.holds(id, now));
        if is_held {
            let (camera, verdict) = (camera.clone(), Verdict::Real);
            self.step(
                EngineInput::Judged {
                    id,
                    camera,
                    verdict,
                    complete: false,
                    at,
                },
                out,
            );
        }
        is_held
    }
}
