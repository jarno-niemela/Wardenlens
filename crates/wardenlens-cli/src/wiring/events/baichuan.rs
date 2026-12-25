//! The Baichuan source of one camera as `serve` runs it (#783): the driver of
//! `wardenlens-baichuan`, plus what that driver leaves to its owner.
//!
//! * **A refused login** (ADR 0012 5.4). The driver ends for good; this builds a new one behind the
//!   [`Gate`], which gives it no credential, and so no connection, until the camera's credential is
//!   one that was not refused. The refusals are forgotten when the camera accepts a login. An
//!   admin retry (`POST /api/v1/cameras/{id}/driver-retry`) does not exist yet (#324); it would
//!   clear the gate.
//! * **The lookup of the login** ([`OneAtATime`]) runs off this task, so a stop can abandon it.
//! * **The log.** Logins the camera did not answer may lock its account, so each one is a warning;
//!   a login below AES is a debug line (owner ruling of 2026-12-22: the home network is trusted).
//!   Lines name the camera by its id only.
//! * **The logout** on a clean stop ([`EventDriver::close`]).
//!
//! A denial of the connector ends the source as [`SourceError::EgressDenied`]: only a changed mode
//! could help, and restarting on that belongs to #357.

mod gate;
mod lookup;

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;

use tokio::io::{AsyncRead, AsyncWrite};
use wardenlens_baichuan::{BaichuanSource, Target};
use wardenlens_core::camera::{CameraId, CredentialSource};
use wardenlens_core::connection::JitterSource;
use wardenlens_core::events::{SignalSource, SourceError, SourceItem};
use wardenlens_core::mode::Connector;
use wardenlens_core::time::{Clock, MonotonicClock};
use wardenlens_ingest::SplitMixJitter;

use self::gate::Gate;
pub(crate) use self::gate::{FingerprintKey, FingerprintKeyUnavailable};
pub(crate) use self::lookup::{BlockingLookup, OneAtATime};
use super::driver::EventDriver;

/// The jitter of the retries, which also tells that an attempt or a connection has just failed:
/// the driver draws once per failure, right before it waits for the retry. Its counters can only
/// be read while `next` is not running, and it may go through many failures in one `next`; this
/// is the moment at which dropping that `next` loses nothing (see `BaichuanSource`, Cancellation).
struct FailureJitter {
    inner: SplitMixJitter,
    failed: Arc<AtomicBool>,
}

impl JitterSource for FailureJitter {
    fn next_u64(&mut self) -> u64 {
        self.failed.store(true, Ordering::Relaxed);
        self.inner.next_u64()
    }
}

/// What a [`BaichuanEvents`] is made of.
pub(crate) struct Parts<C, K, W, M> {
    pub(crate) target: Target,
    pub(crate) connector: C,
    pub(crate) credentials: K,
    pub(crate) key: FingerprintKey,
    pub(crate) wall: W,
    pub(crate) mono: M,
    /// Seeds the retry jitter.
    pub(crate) seed: u64,
}

type Driver<C, K, W, M> = BaichuanSource<C, Gate<K>, W, M, FailureJitter>;

/// The Baichuan source of one camera. See the module documentation.
pub(crate) struct BaichuanEvents<C: Connector, K, W, M> {
    target: Target,
    connector: C,
    gate: Gate<K>,
    wall: W,
    mono: M,
    jitter: SplitMixJitter,
    failed: Arc<AtomicBool>,
    driver: Driver<C, K, W, M>,
    log: LoginLog,
}

/// What one call of the driver came to.
enum Step {
    Yielded(Result<SourceItem, SourceError>),
    /// It failed and waits for its retry.
    Retrying,
}

impl<C, K, W, M> BaichuanEvents<C, K, W, M>
where
    C: Connector + Clone,
    W: Clone,
    M: Clone,
{
    pub(crate) fn new(parts: Parts<C, K, W, M>) -> Self {
        let gate = Gate::new(parts.credentials, parts.key);
        let (jitter, failed) = (SplitMixJitter::new(parts.seed), Arc::default());
        let driver = BaichuanSource::new(
            parts.target.clone(),
            parts.connector.clone(),
            gate.clone(),
            parts.wall.clone(),
            parts.mono.clone(),
            FailureJitter {
                inner: jitter,
                failed: Arc::clone(&failed),
            },
        );
        Self {
            target: parts.target,
            connector: parts.connector,
            gate,
            wall: parts.wall,
            mono: parts.mono,
            jitter,
            failed,
            driver,
            log: LoginLog::default(),
        }
    }

    /// The camera refused the login: a new driver, which the gate holds back.
    fn restart_behind_gate(&mut self) {
        self.gate.refuse();
        tracing::error!(camera = %self.target.camera, "the camera refused the login of its event source; no other login is sent until the stored credential of the camera changes");
        self.driver = BaichuanSource::new(
            self.target.clone(),
            self.connector.clone(),
            self.gate.clone(),
            self.wall.clone(),
            self.mono.clone(),
            FailureJitter {
                inner: self.jitter,
                failed: Arc::clone(&self.failed),
            },
        );
        self.log = LoginLog::default();
    }
}

impl<C: Connector, K, W, M> BaichuanEvents<C, K, W, M> {
    /// Where the source connects to.
    #[cfg(test)]
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }
}

impl<C, K, W, M> BaichuanEvents<C, K, W, M>
where
    C: Connector + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Send + Sync,
    M: MonotonicClock + Send + Sync,
{
    /// Runs the driver until it yields, or until it has failed and waits.
    async fn step(&mut self) -> Step {
        self.failed.store(false, Ordering::Relaxed);
        let mut next = pin!(self.driver.next());
        let failed = &self.failed;
        poll_fn(|cx| match next.as_mut().poll(cx) {
            Poll::Ready(yielded) => Poll::Ready(Step::Yielded(yielded)),
            Poll::Pending if failed.load(Ordering::Relaxed) => Poll::Ready(Step::Retrying),
            Poll::Pending => Poll::Pending,
        })
        .await
    }
}

impl<C, K, W, M> SignalSource for BaichuanEvents<C, K, W, M>
where
    C: Connector + Clone + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Clone + Send + Sync,
    M: MonotonicClock + Clone + Send + Sync,
{
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        loop {
            let step = self.step().await;
            let counters = self.driver.counters();
            self.log
                .downgraded(&self.target.camera, counters.downgraded_logins);
            // A refused login was answered, so it is not one of the unconfirmed ones.
            if matches!(step, Step::Yielded(Err(SourceError::CredentialsRefused))) {
                self.restart_behind_gate();
                continue;
            }
            self.log.unconfirmed(
                &self.target.camera,
                self.driver.unconfirmed_logins(),
                counters.slowed_logins,
            );
            // Yielded once the camera has accepted the login and the subscription.
            if matches!(step, Step::Yielded(Ok(SourceItem::Connected { .. }))) {
                self.gate.accept();
            }
            if let Step::Yielded(yielded) = step {
                return yielded;
            }
        }
    }
}

impl<C, K, W, M> EventDriver for BaichuanEvents<C, K, W, M>
where
    C: Connector + Clone + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Clone + Send + Sync,
    M: MonotonicClock + Clone + Send + Sync,
{
    async fn close(&mut self) {
        self.driver.close().await;
    }
}

/// What was logged of one driver's counts, so that each change is logged once.
#[derive(Debug, Default)]
struct LoginLog {
    downgraded: u64,
    unconfirmed: u32,
    slowed: u64,
}

impl LoginLog {
    fn downgraded(&mut self, camera: &CameraId, count: u64) {
        if count > self.downgraded {
            tracing::debug!(camera = %camera, downgraded_logins = count, "the camera chose a login encryption below AES");
        }
        self.downgraded = count;
    }

    /// `slowed` only grows with a login that was not confirmed, so one line tells both.
    fn unconfirmed(&mut self, camera: &CameraId, count: u32, slowed: u64) {
        if slowed > self.slowed {
            tracing::warn!(camera = %camera, unconfirmed_logins = count, slowed_logins = slowed, "the camera did not answer the login of its event source again; the next login waits 15 minutes, so that the account is not locked");
        } else if count > self.unconfirmed {
            tracing::warn!(camera = %camera, unconfirmed_logins = count, "the camera did not answer the login of its event source");
        }
        self.unconfirmed = count;
        self.slowed = slowed;
    }
}

#[cfg(test)]
mod tests;
