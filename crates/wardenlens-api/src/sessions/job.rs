//! The task that owns a login's outcome (ADR 0009 section 5.2, "cancellation").
//!
//! After the throttle reservation the request future hands everything to one spawned task: it
//! takes the hash units, verifies on the blocking pool, rehashes best effort, inserts the session
//! conditionally and records the result in the throttle, whatever the client does. The request
//! future only waits for it.
//!
//! **Bounds.** The wait for hash units is the task's own (at most [`HASH_WAIT`], then a `503`,
//! uncharged). The request future's [`JOB_DEADLINE`] backstop starts **after** the units are
//! granted, so it bounds only the job proper: `L + h + 5 s` (about 6.1 s with the measured
//! h = 0.16 s and L = 0.95 s), 3.9 s under the backstop. Each store step is bounded by the
//! adapter (timed lock and 0.5 s busy timeout, #446) and, as a backstop, by an async
//! [`STORE_STEP`] timeout of 3 s (7.1 s for the job if both steps stall to it, still under the
//! 10 s). The job also owns the slot, the per-peer entry and the reservation
//! (`admission`): the admission is disarmed at the spawn, so only the job's own outcome records
//! a failure.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use secrecy::SecretString;
use tokio::sync::{OwnedSemaphorePermit, oneshot};
use wardenlens_core::auth_store::{ChangeOutcome, SessionStore};
use wardenlens_core::session::{
    InsertOutcome, LoginInsert, SessionDigest, SessionId, SessionRecord,
};
use wardenlens_core::user::{PasswordHash, UserRecord};

use super::admission::{Held, LoginAdmission};
use super::{HASH_WAIT, JOB_DEADLINE, MAX_HASH_WAITERS, STORE_STEP, SessionService, SessionUsers};
use crate::password::Verdict;
use crate::session_codec::{digest, new_session_id};

/// Why a login ended. Each is the same wire answer where the ADR says so.
pub(super) enum Outcome {
    Granted(Box<Granted>),
    /// A wrong or unknown credential, a disabled user, or a user changed since the verify.
    Unauthorized,
    /// A server-side failure or a full queue: never a counted failure.
    Unavailable,
}

pub(super) struct Granted {
    pub(super) id: SessionId,
    pub(super) user: UserRecord,
    pub(super) record: SessionRecord,
}

/// What the spawned task owns.
pub(super) struct Job<U, S> {
    /// Released by its own drop if the job never resolves it (a runtime shutdown).
    pub(super) reservation: Held<U, S>,
    /// Disarmed at the spawn; kept until the job ends (the slot and the per-key entry).
    pub(super) admission: LoginAdmission<U, S>,
    pub(super) user: Option<UserRecord>,
    pub(super) password: SecretString,
    pub(super) revoke: Option<SessionDigest>,
    pub(super) name_digest: String,
    pub(super) peer: IpAddr,
}

#[derive(Clone, Copy)]
pub(super) enum Resolution {
    Failure,
    Success,
    Release,
}

impl<U, S> SessionService<U, S>
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    /// Takes `units` hash units: at once, or waiting at most 2 s with at most 4 others waiting.
    async fn acquire_units(&self, units: u32) -> Option<OwnedSemaphorePermit> {
        if let Ok(p) = Arc::clone(&self.units).try_acquire_many_owned(units) {
            return Some(p);
        }
        if self.waiting.fetch_add(1, Ordering::SeqCst) >= MAX_HASH_WAITERS {
            self.waiting.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        let waited =
            tokio::time::timeout(HASH_WAIT, Arc::clone(&self.units).acquire_many_owned(units))
                .await;
        self.waiting.fetch_sub(1, Ordering::SeqCst);
        waited.ok()?.ok()
    }
}

/// Spawns the job and waits for it: first for the units (the task's own bound), then at most
/// [`JOB_DEADLINE`] for the rest. When the deadline passes the answer is `503` and the job keeps
/// running and keeps its reservation; a client that went away leaves it running too.
pub(super) async fn run<U, S>(svc: &Arc<SessionService<U, S>>, mut job: Job<U, S>) -> Outcome
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    // The job owns the outcome from here, so the admission no longer charges (section 5.1 (a)).
    job.admission.disarm();
    let (tx, rx) = oneshot::channel();
    let (granted_tx, granted_rx) = oneshot::channel();
    let task_svc = Arc::clone(svc);
    tokio::spawn(async move {
        let outcome = run_login(task_svc, job, granted_tx).await;
        // The client may have gone; the outcome is already recorded.
        let _ = tx.send(outcome);
    });
    // Either the units were granted (`Ok`) or the task ended without them (the sender dropped):
    // the result is then already on its way, and the deadline below costs nothing.
    let _ = granted_rx.await;
    match tokio::time::timeout(JOB_DEADLINE, rx).await {
        Ok(Ok(outcome)) => outcome,
        _ => Outcome::Unavailable,
    }
}

async fn run_login<U, S>(
    svc: Arc<SessionService<U, S>>,
    job: Job<U, S>,
    granted: oneshot::Sender<()>,
) -> Outcome
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let Job {
        reservation,
        admission: _admission,
        user,
        password,
        revoke,
        name_digest,
        peer,
    } = job;
    // A disabled user is verified against the dummy like an unknown one.
    let usable = user.as_ref().filter(|u| !u.disabled);
    let stored = usable.map(|u| u.password_hash.clone());
    let Some(permit) = svc
        .acquire_units(svc.codec.units_for(stored.as_ref()))
        .await
    else {
        reservation.resolve(Resolution::Release);
        return Outcome::Unavailable;
    };
    let _ = granted.send(());
    let codec = Arc::clone(&svc.codec);
    let old = stored.clone();
    let verdict = tokio::task::spawn_blocking(move || {
        let v = codec.verify(old.as_ref(), &password);
        // The units go back after the last hash, before any store step.
        drop(permit);
        v
    })
    .await;
    let Ok(verdict) = verdict else {
        reservation.resolve(Resolution::Release);
        return Outcome::Unavailable;
    };
    let (Verdict::Match { rehash }, Some(user), Some(old)) = (verdict, usable, stored) else {
        reservation.resolve(Resolution::Failure);
        if svc.sample_failure() {
            tracing::warn!(%peer, %name_digest, "login failed (sampled)");
        }
        return Outcome::Unauthorized;
    };
    if let Some(new) = rehash {
        rehash_best_effort(&svc, user, &old, &new).await;
    }
    insert_session(&svc, reservation, user.clone(), revoke, &name_digest, peer).await
}

/// The rehash never changes the answer: any failure is logged and ignored (section 5.2).
async fn rehash_best_effort<U, S>(
    svc: &SessionService<U, S>,
    user: &UserRecord,
    old: &PasswordHash,
    new: &PasswordHash,
) where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    match tokio::time::timeout(STORE_STEP, svc.users.rehash_password(&user.name, old, new)).await {
        Ok(Ok(ChangeOutcome::Changed)) => tracing::info!("password hash upgraded on login"),
        Ok(Ok(ChangeOutcome::NotFound)) => tracing::info!("rehash skipped: the hash had changed"),
        Ok(Err(e)) => tracing::warn!(cause = %e, "rehash on login failed; ignored"),
        Err(_) => tracing::warn!("rehash on login timed out; ignored"),
    }
}

async fn insert_session<U, S>(
    svc: &SessionService<U, S>,
    reservation: Held<U, S>,
    user: UserRecord,
    revoke: Option<SessionDigest>,
    name_digest: &str,
    peer: IpAddr,
) -> Outcome
where
    U: SessionUsers + Send + Sync + 'static,
    S: SessionStore + Send + Sync + 'static,
{
    let now = svc.now();
    let started = new_session_id()
        .ok()
        .zip(wardenlens_core::time::UnixMs::new(now.as_unix_millis()).ok());
    let Some((id, at)) = started else {
        reservation.resolve(Resolution::Release);
        return Outcome::Unavailable;
    };
    let Ok(record) = SessionRecord::start(digest(&id), user.id, at, &svc.cfg.limits) else {
        reservation.resolve(Resolution::Release);
        return Outcome::Unavailable;
    };
    let login = LoginInsert {
        session: record.clone(),
        expected_password_changed_at: user.password_changed_at,
        revoke,
    };
    let inserted = tokio::time::timeout(
        STORE_STEP,
        svc.sessions.insert_for_login(&login, at, &svc.cfg.limits),
    )
    .await;
    match inserted {
        Ok(Ok(InsertOutcome::Inserted)) => {
            reservation.resolve(Resolution::Success);
            tracing::info!(%peer, %name_digest, "login succeeded");
            Outcome::Granted(Box::new(Granted { id, user, record }))
        }
        Ok(Ok(InsertOutcome::UserChanged)) => {
            reservation.resolve(Resolution::Failure);
            Outcome::Unauthorized
        }
        Ok(Err(e)) => {
            tracing::error!(cause = %e, "login could not store the session");
            reservation.resolve(Resolution::Release);
            Outcome::Unavailable
        }
        Err(_) => {
            tracing::error!("login session insert timed out");
            reservation.resolve(Resolution::Release);
            Outcome::Unavailable
        }
    }
}
