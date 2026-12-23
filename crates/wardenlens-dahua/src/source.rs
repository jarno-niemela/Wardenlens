//! The Dahua motion source of one camera channel: a core [`SignalSource`] (task #318, ADR 0012
//! 5.2).
//!
//! [`SignalSource::next`] drives everything; nothing runs between calls:
//!
//! 1. **Attach** (`attach`): wait for the credential, which is read for this attempt only, connect
//!    through the injected [`Connector`] with purpose `camera` (a new request every time, ADR
//!    0014), send the event request, answer the challenge, and yield `Connected` on a 200.
//! 2. **Read events** and yield `Motion` `Active` or `Inactive` for `VideoMotion` `Start` and
//!    `Stop` of the channel when the level changes. The last level is forgotten with the
//!    connection (ADR 0007 section 7).
//! 3. **Give up on silence**: [`IDLE_TIMEOUT`] after the last byte the connection is dead.
//! 4. After a **failure** yield `Lost` once (if `Connected` was yielded), wait for the backoff of
//!    core's connection state and attach again. No `Inactive` is made up: the engine closes an
//!    open event on `Lost` as `source_lost`. The backoff starts over only after a stream that
//!    stayed up for [`MIN_STABLE`].
//!
//! # Permanent failures
//!
//! * A 401 or 403 to a request that carried the credential:
//!   [`SourceError::CredentialsRefused`]. A retry could lock the camera, so the source never
//!   tries again (ADR 0012 5.4).
//! * The connector denies the request: [`SourceError::EgressDenied`].
//! * After [`DahuaSource::close`], [`SourceError::Closed`].
//!
//! Every later call returns the same error and opens no connection. Restarting is the owner's
//! decision (#784): it builds a new source.
//!
//! # Logins without an answer
//!
//! A login that got neither a 200 nor a refusal does not end the source, but it slows it down:
//! see [`DahuaSource::login_hold`].
//!
//! # Cancellation
//!
//! Dropping a `next` future that waits for a retry, for the credential or for an event loses
//! nothing: the attempt begins once the credential is there, so the next call looks it up again at
//! once. Dropped during an attempt it abandons the attempt: the next call records it as failed
//! ([`SessionError::Abandoned`]) and waits like after any other failure, and a login that was
//! being sent counts as one without an answer.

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
use wardenlens_core::mode::Connector;
use wardenlens_core::time::{Clock, DurationMs, MonoMs, MonotonicClock};

use crate::attach::{Attach, EventStream, Memory};
use crate::counters::{DahuaCounters, add_one};
use crate::event::{Action, Code, Event as CameraEvent};
use crate::session_error::{SessionError, Step};
use crate::stamp::{Clocks, Stamp, duration};

/// How long after the last byte of the event stream the connection counts as dead (ADR 0012 5.2,
/// amended by #318). A quiet scene sends nothing for more than 5 minutes (note 3.2), so a shorter
/// time would drop good streams.
pub const IDLE_TIMEOUT: DurationMs = DurationMs::from_secs(10 * 60);
/// How long a stream must stay up before a failure starts the backoff over (our choice, core's
/// default). A 200 alone does not count: a camera that accepts and then closes is retried ever
/// more slowly.
pub const MIN_STABLE: DurationMs = DurationMs::from_secs(30);
/// Most parts in one second; more end the connection, because a part that is not processed may be
/// a stop (ADR 0012 5.2).
pub const MAX_PARTS_PER_SECOND: u64 = 256;
const RATE_WINDOW: DurationMs = DurationMs::from_secs(1);

/// The retry policy: 2 s to 30 s as for Baichuan, core's defaults otherwise.
fn policy() -> ConnectionPolicy {
    ConnectionPolicy {
        backoff: Backoff::new(DurationMs::from_secs(2), DurationMs::from_secs(30)),
        min_stable: MIN_STABLE,
        ..ConnectionPolicy::DEFAULT
    }
}

/// Which camera, where, and which of its channels. `Debug` shows the camera id only.
#[derive(Clone)]
pub struct Target {
    pub(crate) camera: CameraId,
    pub(crate) host: Host,
    pub(crate) port: NonZeroU16,
    pub(crate) channel: u32,
    pub(crate) allow_basic_auth: bool,
}

impl Target {
    /// Channel `channel` (the `index` of its events: 0 on a single camera, note 5.1) of `camera`,
    /// at its host from the registry and its HTTP port from the catalogue. Basic authentication
    /// is refused.
    #[must_use]
    pub fn new(camera: CameraId, host: Host, port: NonZeroU16, channel: u32) -> Self {
        Self {
            camera,
            host,
            port,
            channel,
            allow_basic_auth: false,
        }
    }

    /// Sets the camera's opt-in for Basic authentication (ADR 0002 item 15). It is used only for
    /// a camera that does not offer Digest, and sends the password in clear text.
    #[must_use]
    pub fn with_allow_basic_auth(mut self, allow: bool) -> Self {
        self.allow_basic_auth = allow;
        self
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("camera", &self.camera)
            .finish_non_exhaustive()
    }
}

/// Counts parts per one-second window.
struct Rate {
    window_start: MonoMs,
    parts: u64,
}

impl Rate {
    /// Charges `parts` read at `now`; `false` when the window is over the limit.
    fn admit(&mut self, now: MonoMs, parts: u64) -> bool {
        if now.saturating_duration_since(self.window_start) >= RATE_WINDOW {
            self.window_start = now;
            self.parts = 0;
        }
        self.parts = self.parts.saturating_add(parts);
        self.parts <= MAX_PARTS_PER_SECOND
    }
}

struct Live<S: AsyncRead + AsyncWrite + Unpin> {
    stream: EventStream<S>,
    /// The last level yielded on this connection.
    level: Option<bool>,
    last_byte: MonoMs,
    rate: Rate,
}

/// The Dahua source of one camera channel. See the module documentation.
pub struct DahuaSource<C: Connector, K, W, M, J>
where
    C::Stream: AsyncRead + AsyncWrite + Unpin,
{
    target: Target,
    connector: C,
    credentials: K,
    clocks: Clocks<W, M>,
    jitter: J,
    policy: ConnectionPolicy,
    state: ConnectionState,
    live: Option<Live<C::Stream>>,
    /// At most the signals of one read and a `Lost`: filled only when empty.
    pending: VecDeque<SourceItem>,
    fatal: Option<SourceError>,
    last_error: Option<SessionError>,
    counters: DahuaCounters,
    memory: Memory,
}

impl<C: Connector, K, W, M, J> fmt::Debug for DahuaSource<C, K, W, M, J>
where
    C::Stream: AsyncRead + AsyncWrite + Unpin,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DahuaSource")
            .field("camera", &self.target.camera)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<C: Connector, K, W, M, J> DahuaSource<C, K, W, M, J>
where
    C::Stream: AsyncRead + AsyncWrite + Unpin,
{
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
            counters: DahuaCounters::default(),
            memory: Memory::default(),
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

    /// Requests in a row that carried the credential and were not answered with 200, one in flight
    /// included; an attempt sends two when the first nonce was stale. Only a 200 to the credential
    /// resets it.
    #[must_use]
    pub fn unconfirmed_logins(&self) -> u32 {
        self.memory.logins.unconfirmed()
    }

    /// The time before which no attempt begins, whatever the backoff says:
    /// [`UNCONFIRMED_LOGIN_WAIT`](crate::UNCONFIRMED_LOGIN_WAIT) after the latest login, when
    /// [`MAX_QUICK_UNCONFIRMED_LOGINS`](crate::MAX_QUICK_UNCONFIRMED_LOGINS) or more in a row were
    /// unconfirmed. `None` when only the backoff counts.
    #[must_use]
    pub fn login_hold(&self) -> Option<MonoMs> {
        self.memory.logins.hold()
    }

    /// What was ignored or found odd so far.
    #[must_use]
    pub fn counters(&self) -> DahuaCounters {
        self.counters
    }

    /// Stops the source: closes the connection (the protocol has no farewell) and makes every
    /// later `next` return [`SourceError::Closed`], or the permanent failure it already had.
    pub fn close(&mut self) {
        self.pending.clear();
        self.live = None;
        self.fatal.get_or_insert(SourceError::Closed);
    }
}

impl<C, K, W, M, J> DahuaSource<C, K, W, M, J>
where
    C: Connector,
    C::Stream: AsyncRead + AsyncWrite + Unpin,
    K: CredentialSource,
    W: Clock,
    M: MonotonicClock,
    J: JitterSource,
{
    fn apply(&mut self, event: Event, now: MonoMs) {
        self.state = transition(self.state, event, now, &self.policy, &mut self.jitter);
    }

    /// Waits out the delay core chose and the login limit, then moves to `Connecting`. Every
    /// attempt passes here.
    async fn wait_for_retry(&mut self) {
        let backoff = match self.state {
            ConnectionState::Backoff { until, .. } => until,
            ConnectionState::Degraded { next_retry, .. } => next_retry,
            // No failure yet, or this wait is over and `next` was dropped during the lookup: a
            // tick would take the time since then for an attempt that timed out.
            _ => return,
        };
        let deadline = self.login_hold().map_or(backoff, |hold| hold.max(backoff));
        let wait = deadline.saturating_duration_since(self.clocks.now());
        sleep(duration(wait)).await;
        // The sleep is over, so the deadline has passed even if the injected clock lags.
        self.apply(Event::Tick, self.clocks.now().max(deadline));
    }

    /// Ends the connection with `e`: `Lost` once, then a retry or the end of the source.
    fn fail(&mut self, e: SessionError) {
        let kind = e.failure_kind();
        let unconfirmed = self.memory.logins.end();
        let at = self.clocks.clamped();
        if self.live.take().is_some() {
            self.pending.push_back(SourceItem::Lost {
                camera: self.target.camera.clone(),
                source: EventSource::Cgi,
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
            if unconfirmed && self.memory.logins.slowed() {
                add_one(&mut self.counters.slowed_logins);
            }
            self.apply(Event::Failed(kind), at.mono);
        }
        self.last_error = Some(e);
    }

    async fn step_down(&mut self) {
        if self.memory.logins.in_attempt() {
            return self.fail(SessionError::Abandoned);
        }
        self.wait_for_retry().await;
        let credential = match self.credentials.credential(&self.target.camera).await {
            Ok(Some(credential)) => credential,
            Ok(None) => return self.fail(SessionError::NoCredential),
            Err(_) => return self.fail(SessionError::CredentialUnavailable),
        };
        // Not before the lookup: a lookup that is dropped is no attempt.
        self.memory.logins.begin();
        let attach = Attach {
            target: &self.target,
            connector: &self.connector,
            clocks: &self.clocks,
            memory: &mut self.memory,
        };
        let stream = match attach.run(credential).await {
            Ok(stream) => stream,
            Err(e) => return self.fail(e),
        };
        let at = self.clocks.clamped();
        self.live = Some(Live {
            stream,
            level: None,
            last_byte: at.mono,
            rate: Rate {
                window_start: at.mono,
                parts: 0,
            },
        });
        self.apply(Event::Connected, at.mono);
        self.pending.push_back(SourceItem::Connected {
            camera: self.target.camera.clone(),
            source: EventSource::Cgi,
            at,
        });
    }

    /// One read of a live connection and the signals in it. Signals before a failure are queued
    /// before its `Lost`.
    async fn step_live(&mut self) -> Result<(), SessionError> {
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        let due = live.last_byte.saturating_add(IDLE_TIMEOUT);
        // A due time in the past (a slow caller) still reads what has already arrived.
        let left = due.saturating_duration_since(self.clocks.now());
        let EventStream { http, body, parser } = &mut live.stream;
        let bytes = timeout(duration(left), http.read(body))
            .await
            .map_err(|_| SessionError::Timeout(Step::StreamIdle))??;
        let at = self.clocks.stamp();
        live.last_byte = at.mono;
        let before = parser.stats();
        let mut events = Vec::new();
        let parsed = parser.push(&bytes, &mut events);
        let (after, ended) = (parser.stats(), parser.is_closed());
        self.counters.add_parts(before, after);
        let admitted = live
            .rate
            .admit(at.mono, after.parts.saturating_sub(before.parts));
        for event in events {
            self.event(event, at);
        }
        parsed?;
        if !admitted {
            return Err(SessionError::TooManyParts);
        }
        if ended {
            return Err(SessionError::StreamEnded);
        }
        Ok(())
    }

    fn event(&mut self, event: CameraEvent, at: Stamp) {
        let level = match (event.code, event.action) {
            (Code::VideoMotion, Action::Start) => true,
            (Code::VideoMotion, Action::Stop) => false,
            _ => return add_one(&mut self.counters.ignored_events),
        };
        // Without an index there is nothing that says another channel.
        if event.index.is_some_and(|i| i != self.target.channel) {
            return add_one(&mut self.counters.other_channel_events);
        }
        self.report(level, at);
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
        // the level: forget it, and the next event is reported whatever it says.
        let Some(wall) = at.wall else {
            live.level = None;
            return add_one(&mut self.counters.unstamped_signals);
        };
        live.level = Some(level);
        self.pending.push_back(SourceItem::Signal(RawSignal::new(
            self.target.camera.clone(),
            EventKind::Motion,
            EventSource::Cgi,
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
}

impl<C, K, W, M, J> SignalSource for DahuaSource<C, K, W, M, J>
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
