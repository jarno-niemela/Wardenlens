//! The source of a vendor protocol as `serve` runs it (#783 Baichuan, #784 Dahua): the driver of the
//! protocol's crate, plus what every such driver leaves to its owner.
//!
//! * **A refused login** (ADR 0012 5.4). The driver ends for good; this builds a new one behind the
//!   [`Gate`], which gives it no credential, and so no connection, until the camera's credential is
//!   one that was not refused. The refusals are forgotten when the camera accepts a login. An
//!   admin retry (`POST /api/v1/cameras/{id}/driver-retry`) does not exist yet (#324); it would
//!   clear the gate.
//! * **The host.** The sources of one host and port take turns, do not send what the host refused to
//!   another one, and count their logins without a clear answer together ([`hosts`]).
//! * **The lookup of the login** ([`OneAtATime`]) runs off this task, so a stop can abandon it.
//! * **The log.** Logins the camera did not answer may lock its account, so each one is a warning;
//!   a login below AES is a debug line (owner ruling of 2026-12-22: the home network is trusted).
//!   Events that arrive for other channels only are one warning per source ([`ChannelWatch`]).
//!   Lines name the camera by its id only.
//! * **A denied connection.** The driver ends for good here too, but one wrong answer of a resolver is
//!   enough for a denial, so a new driver tries again after [`DENIED_WAIT`], for as long as it is
//!   denied. The unconfirmed logins of the old one still count ([`hosts`]).
//! * **The end of the session** on a clean stop ([`EventDriver::close`]).
//!
//! What differs per protocol is in [`drivers`].

mod drivers;
mod gate;
mod hosts;
mod logins;
mod lookup;
mod meter;

use std::future::{Future, pending, poll_fn};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::connection::JitterSource;
use wardenlens_core::events::{SignalSource, SourceError, SourceItem};
use wardenlens_core::time::DurationMs;
use wardenlens_ingest::SplitMixJitter;

pub(crate) use self::drivers::{BaichuanEvents, DahuaEvents};
use self::gate::Gate;
pub(crate) use self::gate::{FingerprintKey, FingerprintKeyUnavailable};
use self::hosts::{AbandonOnDrop, Limits, Outcome, Seat};
pub(crate) use self::hosts::{Guard, Hosts};
use self::logins::LoginLog;
pub(crate) use self::lookup::{BlockingLookup, OneAtATime};
use super::after;
use super::driver::EventDriver;

/// How long a connection may bring nothing of its own channel before the driver's count of other
/// channels' events is looked at.
const LOOK_EVERY: Duration = Duration::from_mins(1);

/// How long after a denied connection the next one is tried. Not shorter than the drivers' wait
/// after unconfirmed logins ([`VendorDriver::LOGIN_WAIT`]), which it stands in for.
const DENIED_WAIT: Duration = Duration::from_mins(15);

/// The jitter of the retries, which also tells that an attempt or a connection has just failed:
/// the driver draws once per failure, right before it waits for the retry. Its counters can only
/// be read while `next` is not running, and it may go through many failures in one `next`; this
/// is the moment at which dropping that `next` loses nothing (see the drivers' module
/// documentation, Cancellation).
pub(crate) struct FailureJitter {
    inner: SplitMixJitter,
    failed: Arc<AtomicBool>,
}

impl JitterSource for FailureJitter {
    fn next_u64(&mut self) -> u64 {
        self.failed.store(true, Ordering::Relaxed);
        self.inner.next_u64()
    }
}

/// What a [`VendorEvents`] is made of. `T` is the target type of the protocol's crate.
pub(crate) struct Parts<T, C, K, W, M> {
    pub(crate) camera: CameraId,
    pub(crate) target: T,
    pub(crate) connector: C,
    pub(crate) credentials: K,
    /// Shared with the other sources of the same host and port ([`Hosts::guard`]).
    pub(crate) guard: Arc<Guard>,
    pub(crate) wall: W,
    pub(crate) mono: M,
    /// Seeds the retry jitter.
    pub(crate) seed: u64,
}

/// What each new driver of a source is built from. [`drivers`] says how, per `T`.
pub(crate) struct Recipe<T, C, K, W, M> {
    target: T,
    connector: C,
    seat: Arc<Seat>,
    gate: Gate<K>,
    wall: W,
    mono: M,
}

type DriverOf<T, C, K, W, M> = <Recipe<T, C, K, W, M> as Build>::Driver;

/// Builds the driver of one protocol.
pub(crate) trait Build {
    type Driver: VendorDriver + Send;

    fn build(&self, jitter: FailureJitter) -> Self::Driver;
}

/// What the supervision needs of a driver besides its items.
pub(crate) trait VendorDriver: SignalSource {
    /// Unconfirmed logins in a row from which on the driver spaces them by [`Self::LOGIN_WAIT`].
    const QUICK_LOGINS: u32;
    const LOGIN_WAIT: DurationMs;
    /// Its connector is a [`meter::Metered`], because it may send a second login in one attempt.
    const METERED: bool;

    fn seen(&self) -> Seen;
    /// Ends the session, within a bound the driver sets.
    fn hang_up(&mut self) -> impl Future<Output = ()> + Send;
}

/// The counts of one driver that `serve` logs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seen {
    /// Logins below AES.
    downgraded: u64,
    /// Logins in a row without an answer.
    unconfirmed: u32,
    /// Events of other channels; `None` when the driver's channel is not a guess.
    other_channels: Option<u64>,
}

/// The event source of one camera. See the module documentation.
pub(crate) struct VendorEvents<B: Build> {
    camera: CameraId,
    recipe: B,
    seat: Arc<Seat>,
    jitter: SplitMixJitter,
    failed: Arc<AtomicBool>,
    driver: B::Driver,
    logins: LoginLog,
    channel: ChannelWatch,
    /// The latest attempt was denied; the log says so.
    denied: bool,
    /// The driver is not run before this time.
    not_before: Option<tokio::time::Instant>,
}

/// What one call of the driver came to.
enum Step {
    Yielded(Result<SourceItem, SourceError>),
    /// It failed and waits for its retry.
    Retrying,
    /// It is connected and has brought nothing for [`LOOK_EVERY`].
    Quiet,
}

impl<T, C, K, W, M> VendorEvents<Recipe<T, C, K, W, M>>
where
    Recipe<T, C, K, W, M>: Build,
{
    pub(crate) fn new(parts: Parts<T, C, K, W, M>) -> Self {
        let limits = Limits {
            quick: DriverOf::<T, C, K, W, M>::QUICK_LOGINS,
            wait: Duration::from_millis(DriverOf::<T, C, K, W, M>::LOGIN_WAIT.as_millis()),
            metered: DriverOf::<T, C, K, W, M>::METERED,
        };
        let seat = Arc::new(Seat::new(parts.camera.clone(), parts.guard, limits));
        let recipe = Recipe {
            target: parts.target,
            connector: parts.connector,
            seat: Arc::clone(&seat),
            gate: Gate::new(parts.credentials, Arc::clone(&seat)),
            wall: parts.wall,
            mono: parts.mono,
        };
        let (jitter, failed) = (SplitMixJitter::new(parts.seed), Arc::default());
        let driver = recipe.build(FailureJitter {
            inner: jitter,
            failed: Arc::clone(&failed),
        });
        Self {
            camera: parts.camera,
            recipe,
            seat,
            jitter,
            failed,
            driver,
            logins: LoginLog::default(),
            channel: ChannelWatch::default(),
            denied: false,
            not_before: None,
        }
    }

    /// Where the source connects to.
    #[cfg(test)]
    pub(crate) fn target(&self) -> &T {
        &self.recipe.target
    }
}

impl<B: Build> VendorEvents<B> {
    /// The camera refused the login: a new driver, which the gate holds back.
    fn restart_behind_gate(&mut self) {
        tracing::error!(camera = %self.camera, "the camera refused the login of its event source; no other login is sent until the stored credential of the camera changes");
        self.rebuild();
        self.logins = LoginLog::default();
    }

    /// The connector denied the connection: a new driver, which is run after [`DENIED_WAIT`].
    fn restart_after_denial(&mut self) {
        if !std::mem::replace(&mut self.denied, true) {
            tracing::warn!(camera = %self.camera, "the connection of the event source is denied (the egress lines of the log say why); it is tried again every 15 minutes");
        }
        self.rebuild();
        self.logins.driver_replaced();
        self.not_before = Some(after(DENIED_WAIT));
    }

    /// Tells the host how the attempt ended, if there was one, so that the next source may go on.
    fn settle(&mut self, step: &Step, seen: Seen) {
        let attempt = self.logins.outcome(seen);
        let outcome = match step {
            Step::Yielded(Ok(SourceItem::Connected { .. })) => Outcome::Connected,
            // It was answered, so it is not one of the unconfirmed ones.
            Step::Yielded(Err(SourceError::CredentialsRefused)) => Outcome::Refused,
            _ => attempt,
        };
        let count = self.seat.settle(outcome);
        if matches!(outcome, Outcome::Unconfirmed(1..)) {
            let waits = count >= B::Driver::QUICK_LOGINS;
            self.logins.unconfirmed(&self.camera, count, waits);
        }
    }

    fn rebuild(&mut self) {
        self.driver = self.recipe.build(FailureJitter {
            inner: self.jitter,
            failed: Arc::clone(&self.failed),
        });
    }

    /// Waits until the driver may run, at once when that time has passed. Dropped, it waits for the
    /// same time when called again.
    async fn rest(&mut self) {
        if let Some(until) = self.not_before {
            tokio::time::sleep_until(until).await;
        }
    }

    /// Runs the driver until it yields, or until it has failed and waits, or until its count of
    /// other channels' events is due. The last happens only on a live connection, where dropping
    /// `next` loses nothing; dropped during an attempt it would fail the attempt.
    async fn step(&mut self) -> Step {
        self.failed.store(false, Ordering::Relaxed);
        let looks = self.driver.seen().other_channels.is_some() && self.channel.undecided();
        let mut quiet = pin!(async {
            if looks {
                tokio::time::sleep(LOOK_EVERY).await;
            } else {
                pending::<()>().await;
            }
        });
        let mut next = pin!(self.driver.next());
        let failed = &self.failed;
        poll_fn(|cx| match next.as_mut().poll(cx) {
            Poll::Ready(yielded) => Poll::Ready(Step::Yielded(yielded)),
            Poll::Pending if failed.load(Ordering::Relaxed) => Poll::Ready(Step::Retrying),
            Poll::Pending => quiet.as_mut().poll(cx).map(|()| Step::Quiet),
        })
        .await
    }
}

impl<B: Build + Send + Sync> SignalSource for VendorEvents<B>
where
    B::Driver: Sync,
{
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        loop {
            self.rest().await;
            let _turn = AbandonOnDrop(Arc::clone(&self.seat));
            let step = self.step().await;
            let seen = self.driver.seen();
            self.logins.downgraded(&self.camera, seen.downgraded);
            self.settle(&step, seen);
            let denied = matches!(step, Step::Yielded(Err(SourceError::EgressDenied)));
            self.denied &= denied;
            if matches!(step, Step::Yielded(Err(SourceError::CredentialsRefused))) {
                self.restart_behind_gate();
                continue;
            }
            if denied {
                self.restart_after_denial();
                continue;
            }
            if let Step::Yielded(Ok(item)) = &step {
                self.channel.item(item);
            }
            self.channel.report(&self.camera, seen.other_channels);
            if let Step::Yielded(yielded) = step {
                return yielded;
            }
        }
    }
}

impl<B: Build + Send + Sync> EventDriver for VendorEvents<B>
where
    B::Driver: Sync,
{
    async fn close(&mut self) {
        self.driver.hang_up().await;
    }
}

/// Whether the events of a camera arrive for the channel the source listens to. The channel of a
/// Dahua camera is inferred (`docs/drivers/wardenlens-dahua.md`, "In `serve`"), so a wrong one
/// must not look like a scene without motion.
#[derive(Debug, Default)]
struct ChannelWatch {
    live: bool,
    /// An event of the source's own channel has arrived.
    own: bool,
    reported: bool,
}

impl ChannelWatch {
    /// A connection is up, and it is not known yet whether the channel is the right one.
    fn undecided(&self) -> bool {
        self.live && !self.own && !self.reported
    }

    fn item(&mut self, item: &SourceItem) {
        match item {
            SourceItem::Connected { .. } => self.live = true,
            SourceItem::Lost { .. } => self.live = false,
            SourceItem::Signal(_) => self.own = true,
            _ => {}
        }
    }

    /// One warning for the life of the source.
    fn report(&mut self, camera: &CameraId, other_channels: Option<u64>) {
        let count = other_channels.unwrap_or(0);
        if count > 0 && !self.own && !self.reported {
            self.reported = true;
            tracing::warn!(camera = %camera, other_channel_events = count, "the camera sends motion events, but so far only for other channels than the one of this camera (taken from channel= in its main stream path)");
        }
    }
}

#[cfg(test)]
mod tests;
