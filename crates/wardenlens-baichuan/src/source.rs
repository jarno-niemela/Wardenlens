//! The Baichuan motion source of one camera: a core [`SignalSource`] (task #317, ADR 0012 5.1).
//!
//! [`SignalSource::next`] drives everything; nothing runs between calls:
//!
//! 1. **Connect** through the injected [`Connector`] with purpose `camera`. Every attempt is a
//!    new request, so a changed mode is honoured (ADR 0014). The credential is read first, for
//!    this attempt only, and wiped once the digests are made.
//! 2. **Log in and subscribe** (`handshake`), then yield `Connected`.
//! 3. **Read pushes** and yield `Motion` `Active` or `Inactive` when the level changes. The last
//!    level is forgotten with the connection, so the first push after `Connected` re-emits it
//!    (ADR 0007 section 7).
//! 4. **Keep alive**: [`IDLE_BEFORE_KEEP_ALIVE`] after the last whole frame a message 93 goes
//!    out, and without a whole frame in the next [`KEEP_ALIVE_REPLY_TIMEOUT`] the connection is
//!    dead. Only whole frames count, so a peer that drips bytes gains nothing.
//! 5. After a **failure** yield `Lost` once (if `Connected` was yielded), wait for the backoff of
//!    core's connection state and connect again. No `Inactive` is made up: the engine closes an
//!    open event on `Lost` as `source_lost`.
//!
//! # Permanent failures
//!
//! * Any reply to the login other than a 24-byte header with status 200:
//!   [`SourceError::CredentialsRefused`]. A retry could lock the camera account, so the source
//!   never tries again (ADR 0012 5.1, 5.4). A reply that arrives while the login is still being
//!   written counts too.
//! * The connector denies the request: [`SourceError::EgressDenied`].
//! * After [`BaichuanSource::close`], [`SourceError::Closed`].
//!
//! Every later call returns the same error and opens no connection. Restarting is the owner's
//! decision (#783): it builds a new source.
//!
//! # Logins without an answer
//!
//! A login that got neither a 200 nor a refusal does not end the source, but it slows it down:
//! see [`BaichuanSource::login_hold`]. The count and the times live in this one source and start
//! at zero in a new one, so an owner must not rebuild a source freely, and never by itself after
//! [`SourceError::CredentialsRefused`]: each new source may send a few logins at once again.
//!
//! # Cancellation
//!
//! Dropping a `next` future that waits for a retry or for the camera loses nothing. Dropped during
//! a connection attempt it abandons the attempt: the next call records it as failed
//! ([`SessionError::Abandoned`]) and waits like after any other failure, and a login that was
//! being sent counts as one without an answer. A refusal that was in flight, sent by the camera
//! and not yet read, can be lost that way: the login then counts as unconfirmed, and the login
//! limits bound how often it is sent again. Dropped while a keep-alive is written it leaves half
//! a request, which costs the connection: the next call fails it
//! ([`SessionError::KeepAliveAbandoned`]) and yields `Lost`.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroU16;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{sleep, timeout};
use wardenlens_core::camera::{CameraId, CredentialSource, Host};
use wardenlens_core::catalogue::EventSource;
use wardenlens_core::connection::{
    Backoff, ConnectionPolicy, ConnectionState, Event, FailureKind, JitterSource, transition,
};
use wardenlens_core::events::{
    Arrival, EventKind, RawSignal, SignalSource, SignalState, SourceError, SourceItem,
};
use wardenlens_core::mode::{Connector, EgressPurpose, EgressRequest};
use wardenlens_core::time::{Clock, DurationMs, MonoMs, MonotonicClock};

use crate::cipher::Session;
use crate::counters::{BaichuanCounters, add};
use crate::frame::MsgId;
use crate::handshake::{Encryption, Login, Record, Subscribed, accepted, run};
use crate::header::Tag;
use crate::link::{Clocks, Link, Stamp, Taken, WRITE_TIMEOUT, duration, reply_id};
use crate::logins::{Ended, Logins};
use crate::motion::motion_level;
use crate::request::Request;
use crate::session_error::{SessionError, Step};

/// How long a connection attempt may take (ADR 0012 5.1).
pub const CONNECT_TIMEOUT: DurationMs = DurationMs::from_secs(3);
/// How long after the last whole frame a keep-alive is sent (ADR 0012 5.1; note 7.6, Q8).
pub const IDLE_BEFORE_KEEP_ALIVE: DurationMs = DurationMs::from_secs(30);
/// How long after a keep-alive a whole frame must have arrived (ADR 0012 5.1).
pub const KEEP_ALIVE_REPLY_TIMEOUT: DurationMs = DurationMs::from_secs(10);
/// Longest [`BaichuanSource::close`] spends on each of its two farewells (our choice).
pub const CLOSE_TIMEOUT: DurationMs = DurationMs::from_secs(1);

/// The retry policy: ADR 0012 5.1's 2 s to 30 s backoff, core's defaults otherwise.
fn policy() -> ConnectionPolicy {
    ConnectionPolicy {
        backoff: Backoff::new(DurationMs::from_secs(2), DurationMs::from_secs(30)),
        ..ConnectionPolicy::DEFAULT
    }
}

/// Which camera, where, and which of its channels. `Debug` shows the camera id only.
#[derive(Clone)]
pub struct Target {
    /// The camera the signals are attributed to.
    pub camera: CameraId,
    /// Its host, from the registry.
    pub host: Host,
    /// Its Baichuan port, from the catalogue.
    pub port: NonZeroU16,
    /// The `channelId` to listen to: 0 on a single camera (note 7.3).
    pub channel: u16,
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("camera", &self.camera)
            .finish_non_exhaustive()
    }
}

/// Where the keep-alive exchange of a connection is.
#[derive(Debug, Clone, Copy)]
enum KeepAlive {
    /// None is under way.
    Idle,
    /// The write has started. Still so when `next` is called: the call that wrote was dropped.
    Writing,
    /// Sent under this tag; a whole frame must have arrived by this time.
    Sent(Tag, MonoMs),
}

struct Live<S> {
    link: Link<S>,
    session: Session,
    /// The last level yielded on this connection.
    level: Option<bool>,
    last_frame: MonoMs,
    keep_alive: KeepAlive,
}

/// The Baichuan source of one camera. See the module documentation.
pub struct BaichuanSource<C: Connector, K, W, M, J> {
    target: Target,
    connector: C,
    credentials: K,
    clocks: Clocks<W, M>,
    jitter: J,
    policy: ConnectionPolicy,
    state: ConnectionState,
    live: Option<Live<C::Stream>>,
    /// At most `Connected` plus two early signals: filled only when empty.
    pending: VecDeque<SourceItem>,
    fatal: Option<SourceError>,
    last_error: Option<SessionError>,
    encryption: Option<Encryption>,
    counters: BaichuanCounters,
    logins: Logins,
}

impl<C: Connector, K, W, M, J> fmt::Debug for BaichuanSource<C, K, W, M, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BaichuanSource")
            .field("camera", &self.target.camera)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<C: Connector, K, W, M, J> BaichuanSource<C, K, W, M, J> {
    /// A source for `target`. It connects on the first [`SignalSource::next`]. `wall` stamps,
    /// `mono` times every deadline and `jitter` spreads the retries.
    #[must_use]
    pub fn new(target: Target, connector: C, credentials: K, wall: W, mono: M, jitter: J) -> Self {
        Self {
            target,
            connector,
            credentials,
            clocks: Clocks { wall, mono },
            jitter,
            policy: policy(),
            state: ConnectionState::INITIAL,
            live: None,
            pending: VecDeque::new(),
            fatal: None,
            last_error: None,
            encryption: None,
            counters: BaichuanCounters::default(),
            logins: Logins::default(),
        }
    }

    /// Where the connection is. After a permanent failure it is `Degraded` with the failure's
    /// kind and a retry that is never due. The retry time is the backoff's: [`Self::login_hold`]
    /// may be later. Not meaningful after [`Self::close`].
    #[must_use]
    pub fn state(&self) -> ConnectionState {
        self.state
    }

    /// The latest failure, if any; a recovery does not clear it.
    #[must_use]
    pub fn last_error(&self) -> Option<&SessionError> {
        self.last_error.as_ref()
    }

    /// Logins in a row that were sent and not answered with 200, one in flight included. Only a
    /// 200 resets it.
    #[must_use]
    pub fn unconfirmed_logins(&self) -> u32 {
        self.logins.unconfirmed()
    }

    /// The time before which no attempt begins, whatever the backoff says; `None` when only the
    /// backoff counts. It is the later of:
    ///
    /// * [`UNCONFIRMED_LOGIN_WAIT`](crate::UNCONFIRMED_LOGIN_WAIT) after the latest login, when
    ///   [`MAX_QUICK_UNCONFIRMED_LOGINS`](crate::MAX_QUICK_UNCONFIRMED_LOGINS) or more in a row
    ///   were unconfirmed;
    /// * [`LOGIN_WINDOW`](crate::LOGIN_WINDOW) after the oldest of the latest
    ///   [`MAX_LOGINS_PER_WINDOW`](crate::MAX_LOGINS_PER_WINDOW) logins (it may be in the past).
    #[must_use]
    pub fn login_hold(&self) -> Option<MonoMs> {
        self.logins.hold()
    }

    /// The encryption level of the latest nonce reply.
    #[must_use]
    pub fn encryption(&self) -> Option<Encryption> {
        self.encryption
    }

    /// What was ignored, dropped or weakened so far.
    #[must_use]
    pub fn counters(&self) -> BaichuanCounters {
        self.counters
    }
}

impl<C, K, W, M, J> BaichuanSource<C, K, W, M, J>
where
    C: Connector,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource,
    W: Clock,
    M: MonotonicClock,
    J: JitterSource,
{
    /// Stops the source: sends the logout that carries no credential (note 7.7), closes the
    /// connection and makes every later `next` return [`SourceError::Closed`] (or the permanent
    /// failure it already had, a refusal read by a dropped `next` included). Takes at most twice
    /// [`CLOSE_TIMEOUT`]. Dropping the source instead closes the connection without a logout.
    pub async fn close(&mut self) {
        if self.fatal.is_none() {
            self.settle();
        }
        self.pending.clear();
        self.fatal.get_or_insert(SourceError::Closed);
        if let Some(mut live) = self.live.take() {
            // Best effort (note 7.7: logout is optional): the connection closes either way.
            let _ = live
                .link
                .send(&Request::Logout, &live.session, CLOSE_TIMEOUT)
                .await;
            live.link.shutdown(CLOSE_TIMEOUT).await;
        }
    }

    fn apply(&mut self, event: Event, now: MonoMs) {
        self.state = transition(self.state, event, now, &self.policy, &mut self.jitter);
    }

    /// Waits out the delay core chose and the login limits, then moves to `Connecting`. Every
    /// attempt passes here.
    async fn wait_for_retry(&mut self) {
        let backoff = match self.state {
            ConnectionState::Backoff { until, .. } => Some(until),
            ConnectionState::Degraded { next_retry, .. } => Some(next_retry),
            _ => None,
        };
        let Some(deadline) = backoff.max(self.logins.hold()) else {
            return;
        };
        let wait = deadline.saturating_duration_since(self.clocks.now());
        sleep(duration(wait)).await;
        // The sleep is over, so the deadline has passed even if the injected clock lags.
        self.apply(Event::Tick, self.clocks.now().max(deadline));
    }

    /// Ends the connection with `e`: `Lost` once, then a retry or the end of the source.
    fn fail(&mut self, e: SessionError) {
        let e = match self.logins.end() {
            // The error is how the attempt ended after the camera had refused.
            Ended::Refused(status) if e.failure_kind() != FailureKind::Auth => {
                SessionError::LoginRefused(status)
            }
            Ended::Unconfirmed if e.failure_kind() != FailureKind::Auth && self.logins.slowed() => {
                add(&mut self.counters.slowed_logins, 1);
                e
            }
            _ => e,
        };
        let kind = e.failure_kind();
        let at = self.clocks.clamped();
        if self.live.take().is_some() {
            self.pending.push_back(SourceItem::Lost {
                camera: self.target.camera.clone(),
                source: EventSource::Baichuan,
                at,
            });
        }
        self.fatal = match kind {
            FailureKind::Auth => Some(SourceError::CredentialsRefused),
            FailureKind::Denied => Some(SourceError::EgressDenied),
            _ => None,
        };
        if self.fatal.is_some() {
            // Core's state machine always schedules a retry; there is none here.
            self.state = ConnectionState::Degraded {
                since: at.mono,
                last_error_kind: kind,
                next_retry: MonoMs::from_millis(u64::MAX),
            };
        } else {
            self.apply(Event::Failed(kind), at.mono);
        }
        self.last_error = Some(e);
    }

    fn login(&self) -> Result<Login, SessionError> {
        match self.credentials.credential(&self.target.camera) {
            Ok(Some(credential)) => Ok(Login(credential)),
            Ok(None) => Err(SessionError::NoCredential),
            Err(_) => Err(SessionError::CredentialUnavailable),
        }
    }

    async fn open(&mut self) -> Result<Subscribed<C::Stream>, SessionError> {
        let login = self.login()?;
        let request = EgressRequest {
            purpose: EgressPurpose::Camera,
            host: self.target.host.clone(),
            port: self.target.port.get(),
        };
        let stream = timeout(duration(CONNECT_TIMEOUT), self.connector.connect(request))
            .await
            .map_err(|_| SessionError::Timeout(Step::Connect))?
            .map_err(SessionError::Egress)?;
        run(
            Link::new(stream, &self.clocks),
            login,
            self.target.channel,
            &self.clocks,
            Record {
                counters: &mut self.counters,
                encryption: &mut self.encryption,
                logins: &mut self.logins,
            },
        )
        .await
    }

    /// Records an attempt that a dropped `next` left open as failed; `false` when there is none.
    fn settle(&mut self) -> bool {
        let open = self.live.is_none() && self.logins.in_attempt();
        if open {
            self.fail(SessionError::Abandoned);
        }
        open
    }

    async fn step_down(&mut self) {
        if self.settle() {
            return;
        }
        self.wait_for_retry().await;
        self.logins.begin();
        let Subscribed {
            link,
            session,
            early,
        } = match self.open().await {
            Ok(subscribed) => subscribed,
            Err(e) => return self.fail(e),
        };
        self.live = Some(Live {
            last_frame: link.read_at.mono,
            link,
            session,
            level: None,
            keep_alive: KeepAlive::Idle,
        });
        let at = self.clocks.clamped();
        self.apply(Event::Connected, at.mono);
        self.pending.push_back(SourceItem::Connected {
            camera: self.target.camera.clone(),
            source: EventSource::Baichuan,
            at,
        });
        if let Some(at) = early.first_active {
            self.report(true, at);
        }
        if let Some((level, at)) = early.last {
            self.report(level, at);
        }
    }

    /// Queues a signal when `level` differs from the last one yielded on this connection.
    fn report(&mut self, level: bool, at: Stamp) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        if live.level == Some(level) {
            return;
        }
        // A signal that cannot be stamped is not yielded, so what was yielded before is no longer
        // the level: forget it, and the next push is reported whatever it says.
        let Some(wall) = at.wall else {
            live.level = None;
            add(&mut self.counters.unstamped_signals, 1);
            return;
        };
        live.level = Some(level);
        self.pending.push_back(SourceItem::Signal(RawSignal::new(
            self.target.camera.clone(),
            EventKind::Motion,
            EventSource::Baichuan,
            if level {
                SignalState::Active
            } else {
                SignalState::Inactive
            },
            Arrival {
                wall,
                mono: at.mono,
            },
        )));
    }

    /// One step of a live connection: a buffered frame, else one read, else a keep-alive.
    async fn step_live(&mut self) -> Result<(), SessionError> {
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        let (session, channel) = (&live.session, self.target.channel);
        let waiting = match live.keep_alive {
            KeepAlive::Idle => None,
            KeepAlive::Writing => return Err(SessionError::KeepAliveAbandoned),
            KeepAlive::Sent(tag, deadline) => Some((tag, deadline)),
        };
        let taken = live
            .link
            .take(&mut self.counters, |frame, at, counters| match waiting {
                Some((tag, _)) if frame.header.reply_id() == reply_id(MsgId::KeepAlive, tag) => {
                    accepted(frame).map(|()| None)
                }
                _ if frame.msg_id() == MsgId::Push => {
                    let level = motion_level(frame, session, channel, counters)?;
                    Ok(level.map(|l| (l, at)))
                }
                _ => {
                    counters.skip(frame);
                    Ok(None)
                }
            })?;
        if !matches!(taken, Taken::NeedMore) {
            // Any whole frame shows that the camera is there, one over the rate limit included.
            live.last_frame = live.link.read_at.mono;
            live.keep_alive = KeepAlive::Idle;
            if let Taken::Frame(found) = taken
                && let Some((level, at)) = found?
            {
                self.report(level, at);
            }
            return Ok(());
        }
        let due = match waiting {
            Some((_, deadline)) => deadline,
            None => live.last_frame.saturating_add(IDLE_BEFORE_KEEP_ALIVE),
        };
        // A due time in the past (a slow caller) still reads what has already arrived. A peer
        // cannot use that to stay: a frame is bounded, and only a whole one moves the due time.
        let left = due.saturating_duration_since(self.clocks.now());
        if let Ok(read) = timeout(duration(left), live.link.fill(&self.clocks)).await {
            return read;
        }
        if waiting.is_some() {
            return Err(SessionError::Timeout(Step::KeepAliveReply));
        }
        live.keep_alive = KeepAlive::Writing;
        let tag = live
            .link
            .send(&Request::KeepAlive, &live.session, WRITE_TIMEOUT)
            .await?;
        let deadline = self.clocks.now().saturating_add(KEEP_ALIVE_REPLY_TIMEOUT);
        live.keep_alive = KeepAlive::Sent(tag, deadline);
        Ok(())
    }
}

impl<C, K, W, M, J> SignalSource for BaichuanSource<C, K, W, M, J>
where
    C: Connector + Send + Sync,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource + Send + Sync,
    W: Clock + Send + Sync,
    M: MonotonicClock + Send + Sync,
    J: JitterSource + Send,
{
    async fn next(&mut self) -> Result<SourceItem, SourceError> {
        loop {
            if let Some(item) = self.pending.pop_front() {
                return Ok(item);
            }
            if let Some(e) = self.fatal {
                return Err(e);
            }
            if self.live.is_none() {
                self.step_down().await;
            } else if let Err(e) = self.step_live().await {
                self.fail(e);
            }
        }
    }
}
