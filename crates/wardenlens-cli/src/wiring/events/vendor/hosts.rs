//! The logins of all sources on one host (#784).
//!
//! A camera or recorder locks out a source address, whatever the camera channel, while each driver
//! counts only its own logins. The sources of one host and port therefore share a [`Guard`], and
//! each holds a [`Seat`] at it:
//!
//! * **One attempt at a time.** An attempt has the turn from before its credential is read until it
//!   has ended, so no credential is sent while another is unanswered. The turns are handed out in
//!   the order they were asked for.
//! * **A refused credential** is given to no source of the host any more: to each one not until the
//!   host has accepted another login of that very source, or the refused one after all.
//! * **Unconfirmed logins** are counted for the host, with the limit and the wait of the driver. The
//!   wait is spent in the turn: nobody else may send either. An accepted login ends the count, a
//!   refusal that of its own camera.
//!
//! A source alone on its host gets every turn at once, and its count here is its driver's, except
//! that this one outlives the driver: a new one after a denial does not start at zero.

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::OwnedMutexGuard;
use tokio::time::Instant;
use wardenlens_core::camera::{CameraId, Credential, Host};

use super::gate::{Fingerprint, FingerprintKey};

/// How many refused credentials are remembered per camera; the oldest goes first.
const MAX_REFUSED: usize = 8;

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
                turn: Arc::default(),
                record: Mutex::default(),
            })
        });
        Arc::clone(guard)
    }
}

/// What the sources of one host share. See the module documentation.
pub(crate) struct Guard {
    key: FingerprintKey,
    turn: Arc<tokio::sync::Mutex<()>>,
    record: Mutex<Record>,
}

#[derive(Default)]
struct Record {
    /// Credentials sent without a clear answer since the host last accepted one, by the camera
    /// they were sent for.
    unconfirmed: HashMap<CameraId, u32>,
    /// When the latest of them was known to have no answer.
    last: Option<Instant>,
    /// Newest first; at most [`MAX_REFUSED`] per camera.
    refused: Vec<Refusal>,
    /// How many refusals there were.
    refusals: u64,
    /// What `refusals` was when the camera last had a login accepted: the ones up to there are over
    /// for it.
    over: HashMap<CameraId, u64>,
}

struct Refusal {
    /// The camera the credential was sent for.
    camera: CameraId,
    credential: Fingerprint,
    number: u64,
}

impl Record {
    fn unconfirmed(&self) -> u32 {
        self.unconfirmed
            .values()
            .fold(0, |sum, n| sum.saturating_add(*n))
    }

    /// The refusals that hold `camera` back.
    fn refused_for<'a>(&'a self, camera: &CameraId) -> impl Iterator<Item = &'a Refusal> {
        let over = self.over.get(camera).copied().unwrap_or(0);
        self.refused.iter().filter(move |r| r.number > over)
    }

    fn refuse(&mut self, camera: &CameraId, credential: Fingerprint) {
        self.refusals = self.refusals.saturating_add(1);
        let refusal = Refusal {
            camera: camera.clone(),
            credential,
            number: self.refusals,
        };
        self.refused.insert(0, refusal);
        let mut kept = 0_usize;
        self.refused.retain(|r| {
            kept = kept.saturating_add(usize::from(r.camera == *camera));
            r.camera != *camera || kept <= MAX_REFUSED
        });
    }

    fn accept(&mut self, camera: &CameraId, credential: Option<Fingerprint>) {
        self.unconfirmed.clear();
        self.over.insert(camera.clone(), self.refusals);
        self.refused
            .retain(|r| !credential.is_some_and(|c| c.same(&r.credential)));
    }

    fn add_unconfirmed(&mut self, camera: &CameraId, sent: u32) {
        if sent > 0 {
            let count = self.unconfirmed.entry(camera.clone()).or_default();
            *count = count.saturating_add(sent);
            self.last = Some(Instant::now());
        }
    }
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
    /// Held from before the credential is read until the attempt has ended.
    turn: Option<OwnedMutexGuard<()>>,
    /// The credential was given to the driver in this turn.
    given: bool,
    /// How many credentials the attempt may send.
    allowed: u32,
    /// The requests a metered driver has begun; the first carries no credential.
    asked: u32,
    /// The latest credential that was given, until it is refused.
    offered: Option<Fingerprint>,
    /// The log says that another camera of the host was refused with the stored credential.
    held_back: bool,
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

/// The stored credential was refused, for this camera or for another one of the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Refused;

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
        let turn = Arc::clone(&self.guard.turn).lock_owned().await;
        let until = {
            let record = lock(&self.guard.record);
            let slowed = record.unconfirmed() >= self.limits.quick;
            record.last.filter(|_| slowed)
        }
        .and_then(|last| last.checked_add(self.limits.wait));
        if let Some(until) = until {
            tokio::time::sleep_until(until).await;
        }
        let mut attempt = lock(&self.attempt);
        attempt.turn = Some(turn);
        attempt.given = false;
        attempt.asked = 0;
    }

    /// Whether `credential` may be given to the driver, and then how often it may be sent.
    pub(super) fn offer(&self, credential: &Credential) -> Result<(), Refused> {
        let fingerprint = self.guard.key.fingerprint(credential);
        let record = lock(&self.guard.record);
        let mut attempt = lock(&self.attempt);
        let mut refused = record.refused_for(&self.camera);
        if let Some(refusal) = refused.find(|r| r.credential.same(&fingerprint)) {
            if refusal.camera != self.camera && !std::mem::replace(&mut attempt.held_back, true) {
                tracing::warn!(camera = %self.camera, refused_for = %refusal.camera, "the host of the camera refused the same login for another camera; the event source does not send it until the stored credential of the camera changes");
            }
            return Err(Refused);
        }
        let again = attempt.offered.is_some_and(|o| o.same(&fingerprint));
        let mut refused = record.refused_for(&self.camera);
        let was_refused = attempt.held_back || refused.any(|r| r.camera == self.camera);
        if was_refused && !again {
            tracing::info!(camera = %self.camera, "the stored credential of the camera changed; its event source tries it");
        }
        attempt.held_back = false;
        attempt.offered = Some(fingerprint);
        attempt.given = true;
        attempt.allowed = self
            .limits
            .quick
            .saturating_sub(record.unconfirmed())
            .max(1);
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
    /// Returns the unconfirmed logins of the host.
    pub(super) fn settle(&self, outcome: Outcome) -> u32 {
        let mut record = lock(&self.guard.record);
        let mut attempt = lock(&self.attempt);
        match outcome {
            // A metered camera that asked for no login says nothing about the earlier ones.
            Outcome::Connected if self.limits.metered && attempt.logins_asked() == 0 => {}
            Outcome::Connected => record.accept(&self.camera, attempt.offered),
            Outcome::LoggedIn => record.unconfirmed.clear(),
            Outcome::Refused => {
                record.unconfirmed.remove(&self.camera);
                if let Some(refused) = attempt.offered.take() {
                    record.refuse(&self.camera, refused);
                }
            }
            // The driver counts a request that the meter then stopped.
            Outcome::Unconfirmed(sent) => {
                record.add_unconfirmed(&self.camera, sent.min(attempt.allowed));
            }
        }
        attempt.turn = None;
        record.unconfirmed()
    }

    /// The source was stopped, dropped or has panicked. An attempt that was under way may have sent
    /// its credential, so it counts.
    pub(super) fn abandon(&self) {
        let mut record = lock(&self.guard.record);
        let mut attempt = lock(&self.attempt);
        if attempt.turn.take().is_some() && attempt.given {
            record.add_unconfirmed(&self.camera, attempt.logins_asked().max(1));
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
