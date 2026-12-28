//! The logins of all sources on one host (#784).
//!
//! A camera or recorder locks out a source address, whatever the camera channel, while each driver
//! counts only its own logins. The sources of one host and port therefore share a [`Guard`], and
//! each holds a [`Seat`] at it:
//!
//! * **One attempt at a time.** An attempt has the turn from before its credential is read until it
//!   has ended, so no credential is sent while another is unanswered.
//! * **Who is next** is decided when the turn is free and nobody has to wait: first a source that
//!   connected, for its next two attempts, but after two such attempts in a row one without that
//!   priority; of each kind the one whose latest attempt was the longest ago, or that had none. So
//!   with N siblings a source waits for at most 3N + 2 attempts, and for N when they never
//!   connect. Not counted are the attempts of a refused source whose stored credential was changed:
//!   its own refusals do not slow it, so it may ask while the others are held by the wait of the
//!   host. A turn without a credential is no attempt and changes no place, but that source goes
//!   behind the others until there was one. ADR 0012 5.4 has all exceptions.
//! * **A refused credential** is not given to that camera again until the host has accepted another
//!   login of it. The other cameras do not send it either, with one exception: one whose latest
//!   login was accepted with it may send it again after the wait of the driver. Accepted, it is
//!   free for the others; refused, it is held back for all; without an answer, the next such
//!   camera may try after another wait.
//! * **Failed logins**, those without a clear answer and the refused ones, are counted for the host,
//!   with the limit and the wait of the driver. An accepted login ends the count. A refusal does not
//!   slow its own camera, which sends another credential next.
//!
//! A source alone on its host gets every turn at once, and its count here is its driver's, except
//! that this one outlives the driver: a new one after a denial does not start at zero.

mod record;

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;
use wardenlens_core::camera::{CameraId, Credential, Host};

use self::record::{Record, Turn, Verdict};
use super::gate::{Fingerprint, FingerprintKey};

/// The guards of a run of the service, one per host and port.
pub(crate) struct Hosts {
    key: FingerprintKey,
    guards: Mutex<HashMap<(Host, NonZeroU16), Arc<Guard>>>,
}

impl Hosts {
    /// `key` makes the fingerprints of the refused credentials.
    pub(crate) fn new(key: FingerprintKey) -> Self {
        Self {
            key,
            guards: Mutex::default(),
        }
    }

    /// The guard that every source at `host` and `port` shares.
    pub(crate) fn guard(&self, host: &Host, port: NonZeroU16) -> Arc<Guard> {
        let mut guards = lock(&self.guards);
        let guard = guards.entry((host.clone(), port)).or_insert_with(|| {
            Arc::new(Guard {
                key: self.key.clone(),
                record: Mutex::default(),
                changed: Notify::new(),
            })
        });
        Arc::clone(guard)
    }
}

/// What the sources of one host share. See the module documentation.
pub(crate) struct Guard {
    key: FingerprintKey,
    record: Mutex<Record>,
    /// Wakes the waiting sources when the turn is free or one of them is gone.
    changed: Notify,
}

/// How often a driver sends a credential without a clear answer; see
/// [`VendorDriver`](super::VendorDriver).
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    pub(super) quick: u32,
    pub(super) wait: Duration,
    /// Its requests are counted ([`Seat::may_ask`]).
    pub(super) metered: bool,
}

/// One source at its host's guard. It is shared by the source, its gate and its connector.
pub(super) struct Seat {
    camera: CameraId,
    guard: Arc<Guard>,
    limits: Limits,
    attempt: Mutex<Attempt>,
}

/// The current attempt of a source, and what outlives it.
#[derive(Default)]
struct Attempt {
    /// It has the turn of the host, from before the credential is read until it has ended.
    has_turn: bool,
    /// The credential was given to the driver in this attempt.
    given: bool,
    /// How many credentials the attempt may send.
    allowed: u32,
    /// The requests a metered driver has begun; the first carries no credential.
    asked: u32,
    /// The latest credential that was given, until it is refused.
    offered: Option<Fingerprint>,
    /// The stored credential, if the log says that another camera of the host was refused with it.
    held_back: Option<Fingerprint>,
}

impl Attempt {
    fn logins_asked(&self) -> u32 {
        self.asked.saturating_sub(1)
    }
}

/// How an attempt ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The source is connected.
    Connected,
    /// The camera refused the credential.
    Refused,
    /// The camera accepted the login, but the source did not connect.
    LoggedIn,
    /// This many more logins have no clear answer.
    Unconfirmed(u32),
}

/// Where a host stands after an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Standing {
    /// The logins of all its cameras without a clear answer.
    pub(super) unanswered: u32,
    /// The next login of this camera waits.
    pub(super) waits: bool,
}

/// The stored credential was refused, for this camera or for another one of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Refused;

/// A source in the line of its host. Dropped, it leaves the line.
struct Place<'a> {
    guard: &'a Guard,
    number: u64,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        lock(&self.guard.record).leave(self.number);
        // It may have been the next one.
        self.guard.changed.notify_waiters();
    }
}

impl Seat {
    pub(super) fn new(camera: CameraId, guard: Arc<Guard>, limits: Limits) -> Self {
        Self {
            camera,
            guard,
            limits,
            attempt: Mutex::default(),
        }
    }

    /// Waits until this source may send a credential, and keeps the others from it until
    /// [`Self::settle`] or [`Self::abandon`]. Dropped, it gives up its place.
    pub(super) async fn take_turn(&self) {
        let place = Place {
            guard: &self.guard,
            number: lock(&self.guard.record).arrive(&self.camera, self.limits),
        };
        loop {
            // Made before the question, so that no change after the answer is missed.
            let changed = self.guard.changed.notified();
            let turn = lock(&self.guard.record).ask(place.number, Instant::now());
            match turn {
                Turn::Yours => break,
                Turn::NotBefore(time) => {
                    tokio::select! {
                        () = tokio::time::sleep_until(time) => {}
                        () = changed => {}
                    }
                }
                Turn::Later => changed.await,
            }
        }
        let mut attempt = lock(&self.attempt);
        attempt.has_turn = true;
        attempt.given = false;
        attempt.asked = 0;
    }

    /// Whether `credential` may be given to the driver, and then how often it may be sent.
    pub(super) fn offer(&self, credential: &Credential) -> Result<(), Refused> {
        let fingerprint = self.guard.key.fingerprint(credential);
        let is_it = |other: Option<Fingerprint>| other.is_some_and(|o| o.same(&fingerprint));
        let record = lock(&self.guard.record);
        let mut attempt = lock(&self.attempt);
        let verdict = record.verdict(&self.camera, &fingerprint, Instant::now());
        attempt.allowed = match &verdict {
            Verdict::Send => record.allowed(&self.camera, self.limits),
            Verdict::Recheck => 1,
            Verdict::RefusedHere => return Err(Refused),
            Verdict::RefusedFor(other) => {
                if !is_it(attempt.held_back.replace(fingerprint)) {
                    tracing::warn!(camera = %self.camera, refused_for = %other, "the host of the camera refused the same login for another camera; the event source does not send it until the stored credential of the camera changes or the host accepts that login again");
                }
                return Err(Refused);
            }
        };
        let was_held_back = attempt.held_back.take();
        if verdict == Verdict::Recheck {
            tracing::info!(camera = %self.camera, "the event source sends the login that the host refused for another camera once more, because the host had accepted it for this one");
        } else if was_held_back.is_some_and(|h| !h.same(&fingerprint))
            || (record.was_refused(&self.camera) && !is_it(attempt.offered))
        {
            tracing::info!(camera = %self.camera, "the stored credential of the camera changed; its event source tries it");
        }
        attempt.offered = Some(fingerprint);
        attempt.given = true;
        Ok(())
    }

    /// A metered driver begins a request. `false` when it would carry one credential too many.
    pub(super) fn may_ask(&self) -> bool {
        let mut attempt = lock(&self.attempt);
        let may = attempt.logins_asked() < attempt.allowed;
        if may {
            attempt.asked = attempt.asked.saturating_add(1);
        }
        may
    }

    /// The attempt has ended: the next source may go on. Without an attempt it changes nothing.
    pub(super) fn settle(&self, outcome: Outcome) -> Standing {
        let now = Instant::now();
        let mut record = lock(&self.guard.record);
        let mut attempt = lock(&self.attempt);
        let offered = attempt.offered;
        match outcome {
            // A metered camera that asked for no login says nothing about the earlier ones.
            Outcome::Connected if self.limits.metered && attempt.logins_asked() == 0 => {}
            Outcome::Connected => record.accept(&self.camera, offered),
            Outcome::LoggedIn => record.log_in(&self.camera, offered),
            Outcome::Refused => {
                if let Some(refused) = attempt.offered.take() {
                    let sent = attempt.logins_asked().max(1);
                    let next = now.checked_add(self.limits.wait);
                    record.refuse(&self.camera, refused, sent, next, now);
                }
            }
            // The driver counts a request that the meter then stopped.
            Outcome::Unconfirmed(sent) => {
                record.no_answer(&self.camera, sent.min(attempt.allowed), now);
            }
        }
        self.end(&mut record, &mut attempt, (offered, outcome), now);
        Standing {
            unanswered: record.unanswered(),
            waits: record.hold(&self.camera, self.limits).is_some(),
        }
    }

    /// The source was stopped, dropped or has panicked. An attempt that was under way may have sent
    /// its credential, so it counts.
    pub(super) fn abandon(&self) {
        let now = Instant::now();
        let mut record = lock(&self.guard.record);
        let mut attempt = lock(&self.attempt);
        if attempt.given {
            record.no_answer(&self.camera, attempt.logins_asked().max(1), now);
        }
        let offered = attempt.offered;
        let cut_off = Outcome::Unconfirmed(0);
        self.end(&mut record, &mut attempt, (offered, cut_off), now);
    }

    /// Gives the turn up. `offered` is the credential the attempt had, if it was given one, and
    /// `outcome` what came of it then.
    fn end(
        &self,
        record: &mut Record,
        attempt: &mut Attempt,
        (offered, outcome): (Option<Fingerprint>, Outcome),
        now: Instant,
    ) {
        let given = std::mem::take(&mut attempt.given);
        if let Some(offered) = offered.filter(|_| given) {
            record.put_off(&offered, now.checked_add(self.limits.wait));
        }
        if std::mem::take(&mut attempt.has_turn) {
            record.release(&self.camera, given.then_some(outcome));
            self.guard.changed.notify_waiters();
        }
    }
}

/// Calls [`Seat::abandon`] when it is dropped: a no-op once the attempt was settled.
pub(super) struct AbandonOnDrop(pub(super) Arc<Seat>);

impl Drop for AbandonOnDrop {
    fn drop(&mut self) {
        self.0.abandon();
    }
}

/// Every step of an update leaves a valid state, so a poisoned one is still valid. Where two are
/// held, the record of the host was locked first.
fn lock<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
