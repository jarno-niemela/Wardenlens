//! Login admission (ADR 0009 section 5.1): 8 slots, one login in flight per peer key, and the
//! drop guard that charges a login that never reached a verification.
//!
//! [`Admissions`] is one small state behind one mutex (the slot count and the set of peer keys in
//! flight), so a request cannot race through a check-then-act: the slot and the per-key entry are
//! taken together or not at all, and released together. It is **not** the throttle's pending
//! count (that exists only once the body is parsed).
//!
//! [`LoginAdmission`] is the guard. Created **armed**; dropped armed it records one failure in the
//! peer scope (`record_peer_failure`, no username) **and only then** releases the key and the
//! slot, so the next request from that key already sees the charge. It is disarmed by the spawn of
//! the job, by a server-side `503` after admission and by the admission peek's own `429`.
//!
//! [`Held`] is a throttle reservation with its own drop-release: a request future dropped between
//! the reservation and the spawn (a client reset during the user read) leaves nothing pending.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use wardenlens_core::throttle::{Commit, PeerKey, Reservation};
use wardenlens_core::time::Timestamp;

use super::SessionService;
use super::job::Resolution;

/// Login requests that may be in flight at once (of the 64 of the connection limit).
pub(super) const LOGIN_SLOTS: usize = 8;

/// Why admission was refused; both are `503 unavailable` with `Retry-After: 5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdmitRefused {
    /// All [`LOGIN_SLOTS`] are taken.
    NoSlot,
    /// This peer key already has a login in flight.
    KeyBusy,
}

#[derive(Default)]
struct State {
    slots: usize,
    keys: HashSet<PeerKey>,
}

/// The slot count and the per-key set.
#[derive(Default)]
pub(super) struct Admissions {
    state: Mutex<State>,
}

impl Admissions {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // Both fields stay consistent across a panic elsewhere: every change is one statement.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn try_admit(&self, key: PeerKey) -> Result<(), AdmitRefused> {
        let mut s = self.state();
        if s.slots >= LOGIN_SLOTS {
            return Err(AdmitRefused::NoSlot);
        }
        if !s.keys.insert(key) {
            return Err(AdmitRefused::KeyBusy);
        }
        s.slots = s.slots.saturating_add(1);
        Ok(())
    }

    pub(super) fn release(&self, key: PeerKey) {
        let mut s = self.state();
        if s.keys.remove(&key) {
            s.slots = s.slots.saturating_sub(1);
        }
    }

    /// The state lock, held by the caller (tests: a release then blocks, so a test can see what
    /// the guard did before it).
    #[cfg(test)]
    pub(super) fn hold(&self) -> impl Drop + '_ {
        self.state()
    }

    /// Slots in use (tests).
    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        self.state().slots
    }

    /// Keys in flight (tests).
    #[cfg(test)]
    pub(super) fn keys_in_flight(&self) -> usize {
        self.state().keys.len()
    }
}

/// One admitted login: a slot, the per-key entry and the charge flag.
pub(super) struct LoginAdmission<U, S> {
    svc: Arc<SessionService<U, S>>,
    key: PeerKey,
    armed: bool,
}

impl<U, S> LoginAdmission<U, S> {
    /// From now on a drop records nothing (the job owns the outcome, or the end is uncharged).
    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl<U, S> Drop for LoginAdmission<U, S> {
    fn drop(&mut self) {
        if self.armed {
            let now = self.svc.clock.now();
            self.svc.throttle().record_peer_failure(now, self.key);
        }
        // Released only after the charge is recorded.
        self.svc.admissions.release(self.key);
    }
}

impl<U, S> SessionService<U, S> {
    pub(super) fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// Resolves a reservation exactly once.
    pub(super) fn commit(&self, r: Reservation, how: Resolution) {
        let now = self.now();
        let mut t = self.throttle();
        let commit = match how {
            Resolution::Failure => t.commit_failure(r, now),
            Resolution::Success => t.commit_success(r, now),
            Resolution::Release => t.release(r, now),
        };
        if commit == Commit::Late {
            tracing::warn!("a login reservation expired before its outcome");
        }
    }

    /// Takes a slot and the key's single in-flight entry, armed.
    pub(super) fn admit(
        self: &Arc<Self>,
        key: PeerKey,
    ) -> Result<LoginAdmission<U, S>, AdmitRefused> {
        self.admissions.try_admit(key)?;
        Ok(LoginAdmission {
            svc: Arc::clone(self),
            key,
            armed: true,
        })
    }
}

/// A reservation that releases itself when dropped unresolved.
pub(super) struct Held<U, S> {
    svc: Arc<SessionService<U, S>>,
    reservation: Option<Reservation>,
}

impl<U, S> Held<U, S> {
    pub(super) fn new(svc: Arc<SessionService<U, S>>, reservation: Reservation) -> Self {
        Self {
            svc,
            reservation: Some(reservation),
        }
    }

    /// Resolves the reservation exactly once.
    pub(super) fn resolve(mut self, how: Resolution) {
        if let Some(r) = self.reservation.take() {
            self.svc.commit(r, how);
        }
    }
}

impl<U, S> Drop for Held<U, S> {
    fn drop(&mut self) {
        if let Some(r) = self.reservation.take() {
            self.svc.commit(r, Resolution::Release);
        }
    }
}
