//! What the sources of one host share ([`Record`]): the logins that failed, the refused
//! credentials, and who is next. Nothing here waits or reads a clock.

use std::collections::{HashMap, HashSet};

use tokio::time::Instant;
use wardenlens_core::camera::CameraId;

use super::super::gate::Fingerprint;
use super::{Limits, Outcome};

/// How many refused credentials are remembered per camera; the oldest goes first.
pub(super) const MAX_REFUSED: usize = 8;

/// How many attempts of a source that connected go first, and how many such attempts there are in a
/// row while another source waits.
const PRIORITY: u32 = 2;

#[derive(Default)]
pub(super) struct Record {
    /// The logins that failed since the host last accepted one, by the camera they were sent for.
    failed: HashMap<CameraId, Failed>,
    /// The credential of the latest login of each camera, if that one was accepted.
    accepted: HashMap<CameraId, Fingerprint>,
    /// Newest first; at most [`MAX_REFUSED`] per camera.
    refused: Vec<Refusal>,
    /// How many refusals there were.
    refusals: u64,
    /// What `refusals` was when the camera last had a login accepted: the ones up to there are over
    /// for it.
    over: HashMap<CameraId, u64>,
    /// A source has the turn.
    taken: bool,
    /// The sources that wait for it, in the order they came.
    waiting: Vec<Waiting>,
    /// How many ever waited.
    arrivals: u64,
    /// How many attempts there were. A turn without a credential is none.
    attempts: u64,
    /// How many of the latest ones in a row went first.
    in_a_row: u32,
    /// The cameras that had one.
    places: HashMap<CameraId, Place>,
    /// The cameras that had a turn without a credential since the latest attempt.
    empty_handed: HashSet<CameraId>,
}

/// What decides when a camera is next.
#[derive(Default, Clone, Copy)]
struct Place {
    /// The number of its latest attempt, 0 for none.
    last: u64,
    /// So many of its attempts go first.
    priority: u32,
}

#[derive(Default)]
struct Failed {
    /// Sent without a clear answer.
    unanswered: Tries,
    /// Refused, and the unanswered ones before that. They slow the other cameras only.
    refused: Tries,
}

#[derive(Default, Clone, Copy)]
struct Tries {
    count: u32,
    /// When the latest was known to have failed.
    last: Option<Instant>,
}

impl Tries {
    fn and(self, other: Self) -> Self {
        Self {
            count: self.count.saturating_add(other.count),
            last: self.last.max(other.last),
        }
    }
}

struct Refusal {
    /// The camera the credential was sent for. It is held back by every state of `siblings`.
    camera: CameraId,
    credential: Fingerprint,
    number: u64,
    siblings: Siblings,
}

/// What a refusal means for the other cameras of the host.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Siblings {
    /// From this time on, one whose own latest login was accepted with the same credential may send
    /// it again.
    Recheck(Instant),
    /// The host refused it twice.
    HeldBack,
    /// The host has accepted it after all.
    Free,
}

struct Waiting {
    number: u64,
    camera: CameraId,
    limits: Limits,
}

/// Whether a source that waits may go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Turn {
    /// It has the turn now.
    Yours,
    /// Not before this time.
    NotBefore(Instant),
    /// Not before the record has changed.
    Later,
}

/// What a camera may do with its stored credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Verdict {
    Send,
    /// Send it once, to find out whether the host still refuses it.
    Recheck,
    /// It was refused for this camera.
    RefusedHere,
    /// It was refused for that other one.
    RefusedFor(CameraId),
}

impl Record {
    /// The logins of all cameras without a clear answer.
    pub(super) fn unanswered(&self) -> u32 {
        self.failed
            .values()
            .fold(0, |sum, f| sum.saturating_add(f.unanswered.count))
    }

    /// The failed logins that slow `camera`: all but its own refusals, because the credential it
    /// sends next is another one.
    fn slowing(&self, camera: &CameraId) -> Tries {
        self.failed.iter().fold(Tries::default(), |sum, (c, f)| {
            let sum = sum.and(f.unanswered);
            if c == camera { sum } else { sum.and(f.refused) }
        })
    }

    /// How many logins `camera` may send in one attempt.
    pub(super) fn allowed(&self, camera: &CameraId, limits: Limits) -> u32 {
        let failed = self.slowing(camera).count;
        limits.quick.saturating_sub(failed).max(1)
    }

    /// The time before which `camera` may send no login.
    pub(super) fn hold(&self, camera: &CameraId, limits: Limits) -> Option<Instant> {
        let slowing = self.slowing(camera);
        let last = slowing.last.filter(|_| slowing.count >= limits.quick)?;
        last.checked_add(limits.wait)
    }

    /// A source begins to wait for the turn. Returns its number.
    pub(super) fn arrive(&mut self, camera: &CameraId, limits: Limits) -> u64 {
        self.arrivals = self.arrivals.saturating_add(1);
        self.waiting.push(Waiting {
            number: self.arrivals,
            camera: camera.clone(),
            limits,
        });
        self.arrivals
    }

    /// The source with this number does not wait any more.
    pub(super) fn leave(&mut self, number: u64) {
        self.waiting.retain(|w| w.number != number);
    }

    /// Gives the turn to the source with this number if it is free and that source is next.
    pub(super) fn ask(&mut self, number: u64, now: Instant) -> Turn {
        let held = |w: &Waiting| self.hold(&w.camera, w.limits).filter(|until| *until > now);
        let own = self.waiting.iter().find(|w| w.number == number);
        if let Some(until) = own.and_then(held) {
            return Turn::NotBefore(until);
        }
        let ready = self.waiting.iter().filter(|w| held(w).is_none());
        // Of equal ones the first, which is the one that came first.
        let next = ready.min_by_key(|w| self.rank(&w.camera));
        if self.taken || next.is_none_or(|w| w.number != number) {
            return Turn::Later;
        }
        self.taken = true;
        Turn::Yours
    }

    /// Who goes first: the least one.
    fn rank(&self, camera: &CameraId) -> (bool, bool, u64) {
        let place = self.places.get(camera).copied().unwrap_or_default();
        let others_first = self.in_a_row >= PRIORITY;
        (
            // Without this, sources that never have a credential would stay the oldest ones.
            self.empty_handed.contains(camera),
            (place.priority > 0) == others_first,
            place.last,
        )
    }

    /// The turn of `camera` is over: with an attempt that ended like this, or without one, because no
    /// credential was given.
    pub(super) fn release(&mut self, camera: &CameraId, attempt: Option<Outcome>) {
        self.taken = false;
        let Some(outcome) = attempt else {
            self.empty_handed.insert(camera.clone());
            return;
        };
        self.empty_handed.clear();
        self.attempts = self.attempts.saturating_add(1);
        let place = self.places.entry(camera.clone()).or_default();
        place.last = self.attempts;
        self.in_a_row = if place.priority > 0 {
            self.in_a_row.saturating_add(1)
        } else {
            0
        };
        place.priority = match outcome {
            Outcome::Connected => PRIORITY,
            Outcome::Refused => 0,
            Outcome::LoggedIn | Outcome::Unconfirmed(_) => place.priority.saturating_sub(1),
        };
    }

    /// The refusals that are not over for `camera`.
    fn refused_for<'a>(&'a self, camera: &CameraId) -> impl Iterator<Item = &'a Refusal> {
        let over = self.over.get(camera).copied().unwrap_or(0);
        self.refused.iter().filter(move |r| r.number > over)
    }

    /// Whether `camera` itself was refused and nothing was accepted for it since.
    pub(super) fn was_refused(&self, camera: &CameraId) -> bool {
        self.refused_for(camera).any(|r| r.camera == *camera)
    }

    pub(super) fn verdict(
        &self,
        camera: &CameraId,
        credential: &Fingerprint,
        now: Instant,
    ) -> Verdict {
        let had_it_accepted = self
            .accepted
            .get(camera)
            .is_some_and(|c| c.same(credential));
        let mut verdict = Verdict::Send;
        for r in self.refused_for(camera) {
            if !r.credential.same(credential) {
                continue;
            }
            if r.camera == *camera {
                return Verdict::RefusedHere;
            }
            match r.siblings {
                Siblings::Free => {}
                Siblings::Recheck(from) if had_it_accepted && now >= from => {
                    verdict = Verdict::Recheck;
                }
                Siblings::Recheck(_) | Siblings::HeldBack => {
                    return Verdict::RefusedFor(r.camera.clone());
                }
            }
        }
        verdict
    }

    /// The host refused `credential` after `sent` logins with it in one attempt.
    pub(super) fn refuse(
        &mut self,
        camera: &CameraId,
        credential: Fingerprint,
        sent: u32,
        next: Option<Instant>,
        now: Instant,
    ) {
        let failed = self.failed.entry(camera.clone()).or_default();
        let this = Tries {
            count: sent,
            last: Some(now),
        };
        failed.refused = failed
            .refused
            .and(std::mem::take(&mut failed.unanswered))
            .and(this);
        self.accepted.remove(camera);
        let mut siblings = next.map_or(Siblings::HeldBack, Siblings::Recheck);
        // Each entry of a credential that is refused again says so: any one of them may be dropped.
        for r in &mut self.refused {
            if r.siblings != Siblings::Free && r.credential.same(&credential) {
                r.siblings = Siblings::HeldBack;
                siblings = Siblings::HeldBack;
            }
        }
        // The new one stands for an earlier one of the same two, which would take up a place.
        self.refused
            .retain(|r| r.camera != *camera || !r.credential.same(&credential));
        self.refusals = self.refusals.saturating_add(1);
        let refusal = Refusal {
            camera: camera.clone(),
            credential,
            number: self.refusals,
            siblings,
        };
        self.refused.insert(0, refusal);
        let mut kept = 0_usize;
        self.refused.retain(|r| {
            kept = kept.saturating_add(usize::from(r.camera == *camera));
            r.camera != *camera || kept <= MAX_REFUSED
        });
    }

    /// The host accepted the login of `camera`, which is connected.
    pub(super) fn accept(&mut self, camera: &CameraId, credential: Option<Fingerprint>) {
        self.log_in(camera, credential);
        self.over.insert(camera.clone(), self.refusals);
        let Some(credential) = credential else {
            return;
        };
        self.refused
            .retain(|r| r.camera != *camera || !r.credential.same(&credential));
        for r in &mut self.refused {
            if r.credential.same(&credential) {
                r.siblings = Siblings::Free;
            }
        }
    }

    /// The host accepted the login of `camera`, which did not connect then.
    pub(super) fn log_in(&mut self, camera: &CameraId, credential: Option<Fingerprint>) {
        self.failed.clear();
        if let Some(credential) = credential {
            self.accepted.insert(camera.clone(), credential);
        }
    }

    /// `sent` more logins of `camera` have no clear answer.
    pub(super) fn no_answer(&mut self, camera: &CameraId, sent: u32, now: Instant) {
        if sent == 0 {
            return;
        }
        let failed = self.failed.entry(camera.clone()).or_default();
        failed.unanswered = failed.unanswered.and(Tries {
            count: sent,
            last: Some(now),
        });
        self.accepted.remove(camera);
    }

    /// An attempt with `credential` has ended. If it is still open whether the host refuses it,
    /// the next one to find out comes at `next`.
    pub(super) fn put_off(&mut self, credential: &Fingerprint, next: Option<Instant>) {
        for r in &mut self.refused {
            if matches!(r.siblings, Siblings::Recheck(_)) && r.credential.same(credential) {
                r.siblings = next.map_or(Siblings::HeldBack, Siblings::Recheck);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn refusals_kept(&self) -> usize {
        self.refused.len()
    }

    #[cfg(test)]
    pub(super) fn waiting(&self) -> usize {
        self.waiting.len()
    }
}

#[cfg(test)]
mod tests;
