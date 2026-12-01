//! The ONVIF `PullPoint` subscription loop as a core [`SignalSource`] (task #314, ADR 0007
//! sections 2 and 7, ADR 0002 section 4).
//!
//! One [`PullPointSource`] serves one camera. [`SignalSource::next`] drives everything:
//!
//! 1. **Create** a subscription (`CreatePullPointSubscription`), check the address the camera
//!    names (see "The camera does not choose where requests go") and yield `Connected`.
//! 2. **Pull** with the [`PULL_TIMEOUT`](crate::pullpoint::PULL_TIMEOUT) of 5 s, one request after
//!    another with no sleep in between (R7), mapping each notification with
//!    the topic table (`pullpoint_topics`) and yielding it as a [`RawSignal`] stamped on arrival.
//! 3. **Renew** before the next pull once the renewal interval has passed on the monotonic clock,
//!    counted from the request that created or last renewed the subscription. The interval is half
//!    of the lifetime the camera **granted** (`TerminationTime - CurrentTime` of the creation and
//!    of every renew reply, both on the camera's clock, see `pullpoint_lifetime`), never over
//!    [`RENEW_AFTER`] (30 s) and never under [`MIN_RENEW_AFTER`] (1 s). A missing, unparseable,
//!    non-positive or absurd (over 24 h) grant means [`RENEW_AFTER`], half of the 60 s asked for.
//!    A renew reply without `CurrentTime` (optional) is read against the camera clock learned
//!    from the last reply that had one, and a reply that gives no usable grant keeps the last
//!    grant, so a short grant is never stretched to the 30 s fallback. A pull is asked for only as
//!    many whole seconds (at most 5, at least 1) as end before the renewal is due, with the HTTP
//!    deadline cut to that plus 2 s; when less than [`MIN_PULL`] (1 s) is left the renewal goes
//!    first, so it is never late by a whole long poll. At most one renewal goes out per
//!    [`MIN_RENEW_AFTER`] (1 s; the creation counts as one), and a pull always goes between two
//!    renewals, so a tiny grant cannot make a renew storm.
//!    A renewal sends no `Lost`: the subscription never stopped.
//! 4. After **any failure** (an unreachable camera, a closed connection, an empty or malformed
//!    reply, a renew fault, a refused address) yield `Lost` once, if `Connected` had been yielded,
//!    wait for the delay core's connection state chose (`Backoff`, later `Degraded`) and create a
//!    new subscription. The old one is not unsubscribed; it expires after 60 s.
//!
//! An empty `PullMessagesResponse` (no notification inside it) is the normal answer to a pull
//! that timed out and is not a failure; an empty HTTP body (a Tapo does that for `PT10S`) is.
//! A camera that answers a pull with nothing at once would make the loop a busy loop, so
//! [`EARLY_EMPTY_LIMIT`] (5) replies in a row that produced no signal (empty, or only unknown or
//! invalid notifications) and that each came back in under
//! [`EARLY_EMPTY_MS`] (1 s) of monotonic time are followed by one pause of [`EMPTY_PAUSE`] (1 s),
//! and the count starts again. A camera that long-polls as asked, or sends notifications, never
//! pauses: there is no sleep between its pulls (ADR 0007 section 7, R7). The pause adds at most 1 s
//! to the latency of a notification, only after 5 empty replies, and only for a misbehaving camera.
//!
//! # No change detection
//!
//! The source keeps no per-topic last value: each notification is mapped on its own and yielded
//! as it comes (`Initialized` and `Changed` alike). ADR 0007 section 7 requires a driver that
//! suppresses unchanged levels to reset that state at `Lost` and `Connected`; this one suppresses
//! nothing, so there is nothing to reset, and the engine's own rule (a repeated `Active` is a
//! refresh, an `Inactive` with nothing open is ignored) deals with repeats. After a re-creation
//! the camera sends `Initialized` for every property, which re-establishes the state.
//!
//! # Time
//!
//! The wall clock only stamps (`Arrival::wall`); every deadline is on the injected
//! [`MonotonicClock`]. The wait for a retry (and the pause above) is a `tokio` sleep of the
//! remaining time, so a test with a paused `tokio` clock does not wait. A signal is stamped once
//! per response,
//! right after the body was read. A wall clock outside 2000 to 2099 (ADR 0005) drops the signals
//! of that response and counts them in [`PullPointCounters::unstamped_signals`]; `Connected` and
//! `Lost` are stamped with the nearest bound instead, so a state change is never lost.
//!
//! # The camera does not choose where requests go
//!
//! `PullMessages`, `Renew` carry the credentials. They go to the **configured** host and the
//! port and path of the address the camera named, after [`parse_subscription_address`]
//! accepted it: an address on another host is refused (counted in
//! [`PullPointCounters::refused_addresses`], handled as a failure) and no request of any kind is
//! sent to it. The address is never resolved or connected to.
//!
//! # Permanent failures
//!
//! [`AUTH_REFUSALS_LIMIT`] failures in a row that name the credentials (HTTP 401, SOAP
//! `NotAuthorized`), on a creation, a pull or a renewal, end the source with
//! [`SourceError::CredentialsRefused`], after the pending `Lost`. One stray refusal does not:
//! flaky cameras exist. The count starts again at a **successful pull** (a creation alone proves
//! nothing: a camera may accept it and refuse every pull) and at any failure that is not a
//! refusal. Every other failure is retried for good. A request that cannot be built (a user name XML cannot carry, no random source or clock)
//! is retried too, with the same backoff and no connection opened: it shows as `Degraded`.
//!
//! # Credentials
//!
//! Only in the WS-Security digest of each request, built by the crate's one builder (`wsse`)
//! and wiped after use. `Debug` of the source prints the state only.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::EventSource;
use wardenlens_core::connection::{
    ConnectionPolicy, ConnectionState, Event, FailureKind, JitterSource, transition,
};
use wardenlens_core::events::{
    Arrival, RawSignal, SignalSource, SignalState, SourceError, SourceItem,
};
use wardenlens_core::time::{Clock, DurationMs, MonoMs, MonotonicClock, UnixMs};

use crate::OnvifClient;
use crate::OnvifError;
use crate::pullpoint::{
    ACTION_PULL, ACTION_RENEW, MAX_NOTIFICATIONS, MAX_PULL_TIMEOUT_SECS, PullMessages,
    parse_pull_messages_response, parse_renew_response, pull_messages_request_timeout,
    renew_request,
};
use crate::pullpoint_exchange::{Live, classify, create, exchange};
pub use crate::pullpoint_exchange::{MIN_PULL, MIN_RENEW_AFTER, RENEW_AFTER};
use crate::pullpoint_lifetime::camera_times;
use crate::pullpoint_topics::{Mapped, map};

/// The `PullMessages` timeout in seconds when no renewal is near (`PT5S`, ADR 0002).
const FULL_PULL_SECS: u64 = MAX_PULL_TIMEOUT_SECS;
/// An empty reply that came back in under this many milliseconds of monotonic time is "early".
pub const EARLY_EMPTY_MS: u64 = 1_000;
/// Early empty replies in a row after which the loop pauses once.
pub const EARLY_EMPTY_LIMIT: u32 = 5;
/// The pause after [`EARLY_EMPTY_LIMIT`] early empty replies.
pub const EMPTY_PAUSE: DurationMs = DurationMs::from_secs(1);
/// Consecutive failures naming the credentials after which the source ends.
pub const AUTH_REFUSALS_LIMIT: u32 = 3;

/// What the source dropped or refused, since it was built. All counters saturate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct PullPointCounters {
    /// Notifications whose topic is not in the mapping table (ADR 0007 section 7).
    pub unknown_topics: u64,
    /// Notifications the parser skipped, plus known topics whose item is missing or not a boolean.
    pub invalid_notifications: u64,
    /// Notifications beyond the per-response limit, not read.
    pub truncated_notifications: u64,
    /// Known topics that carry no activity (`PropertyOperation` `Deleted`).
    pub ignored_notifications: u64,
    /// Signals dropped because the wall clock was outside 2000 to 2099.
    pub unstamped_signals: u64,
    /// Subscription addresses refused by
    /// [`parse_subscription_address`](crate::pullpoint::parse_subscription_address).
    pub refused_addresses: u64,
}

/// The ONVIF `PullPoint` source of one camera. See the module documentation.
pub struct PullPointSource<W, M, J> {
    client: OnvifClient,
    camera: CameraId,
    wall: W,
    mono: M,
    jitter: J,
    policy: ConnectionPolicy,
    state: ConnectionState,
    live: Option<Live>,
    /// `Connected` was yielded and no `Lost` since.
    announced: bool,
    auth_refusals: u32,
    /// Empty pull replies in a row that came back early.
    early_empties: u32,
    pending: VecDeque<SourceItem>,
    fatal: Option<SourceError>,
    counters: PullPointCounters,
}

impl<W, M, J> fmt::Debug for PullPointSource<W, M, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PullPointSource")
            .field("camera", &self.camera)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<W: Clock, M: MonotonicClock, J: JitterSource> PullPointSource<W, M, J> {
    /// A source for `camera`, talking to the camera `client` is configured for (its events path,
    /// credentials and timeouts). `wall` stamps, `mono` times every deadline and `jitter` spreads
    /// the retries.
    #[must_use]
    pub fn new(client: OnvifClient, camera: CameraId, wall: W, mono: M, jitter: J) -> Self {
        Self {
            client,
            camera,
            wall,
            mono,
            jitter,
            policy: ConnectionPolicy::DEFAULT,
            state: ConnectionState::INITIAL,
            live: None,
            announced: false,
            auth_refusals: 0,
            early_empties: 0,
            pending: VecDeque::new(),
            fatal: None,
            counters: PullPointCounters::default(),
        }
    }

    /// Replaces the retry policy (default [`ConnectionPolicy::DEFAULT`]).
    #[must_use]
    pub fn with_policy(mut self, policy: ConnectionPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Where the connection is: `Streaming` while subscribed, `Backoff` or `Degraded` between
    /// attempts, `Connecting` during one.
    #[must_use]
    pub fn state(&self) -> ConnectionState {
        self.state
    }

    /// What was dropped or refused so far.
    #[must_use]
    pub fn counters(&self) -> PullPointCounters {
        self.counters
    }

    /// The wall time clamped into 2000 to 2099, for `Connected` and `Lost`.
    fn clamped_arrival(&self) -> Arrival {
        let wall = match UnixMs::try_from(self.wall.now()) {
            Ok(w) => w,
            Err(wardenlens_core::time::WallClockError::TooLate(_)) => UnixMs::MAX,
            Err(_) => UnixMs::MIN,
        };
        Arrival {
            wall,
            mono: self.mono.now(),
        }
    }

    fn strict_arrival(&self) -> Option<Arrival> {
        Some(Arrival {
            wall: UnixMs::try_from(self.wall.now()).ok()?,
            mono: self.mono.now(),
        })
    }

    fn apply(&mut self, event: Event, now: MonoMs) {
        self.state = transition(self.state, event, now, &self.policy, &mut self.jitter);
    }

    /// Waits out the `Backoff` or `Degraded` delay core chose, then moves to `Connecting`.
    async fn wait_for_retry(&mut self) {
        let deadline = match self.state {
            ConnectionState::Backoff { until, .. } => until,
            ConnectionState::Degraded { next_retry, .. } => next_retry,
            _ => return,
        };
        let wait = deadline.saturating_duration_since(self.mono.now());
        tokio::time::sleep(Duration::from_millis(wait.as_millis())).await;
        // The sleep is over, so the deadline has passed even if the injected clock lags.
        self.apply(Event::Tick, self.mono.now().max(deadline));
    }

    /// The failure `e` of the live subscription or of a creation: queue `Lost` once, schedule the
    /// retry, or end the source after too many credential refusals.
    fn fail(&mut self, e: &OnvifError) {
        let kind = classify(e);
        if kind == FailureKind::Auth {
            self.auth_refusals = self.auth_refusals.saturating_add(1);
            if self.auth_refusals >= AUTH_REFUSALS_LIMIT {
                self.fatal = Some(SourceError::CredentialsRefused);
            }
        } else {
            self.auth_refusals = 0;
        }
        if matches!(e, OnvifError::SubscriptionAddress(_)) {
            self.counters.refused_addresses = self.counters.refused_addresses.saturating_add(1);
        }
        self.live = None;
        self.early_empties = 0;
        let at = self.clamped_arrival();
        if self.announced {
            self.announced = false;
            self.pending.push_back(SourceItem::Lost {
                camera: self.camera.clone(),
                source: EventSource::Onvif,
                at,
            });
        }
        self.apply(Event::Failed(kind), at.mono);
    }

    async fn step_down(&mut self) {
        self.wait_for_retry().await;
        match create(&self.client, self.mono.now()).await {
            Ok(live) => {
                self.live = Some(live);
                self.announced = true;
                let at = self.clamped_arrival();
                self.apply(Event::Connected, at.mono);
                self.pending.push_back(SourceItem::Connected {
                    camera: self.camera.clone(),
                    source: EventSource::Onvif,
                    at,
                });
            }
            Err(e) => self.fail(&e),
        }
    }

    async fn step_live(&mut self) {
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let (port, target) = (live.port, live.target.clone());
        let started = self.mono.now();
        let credential = self.client.credential();
        if live.renew_first(started) {
            let renewed = exchange(
                &self.client,
                port,
                &target,
                ACTION_RENEW,
                None,
                || renew_request(credential),
                |r| parse_renew_response(r).map(|()| camera_times(r, "RenewResponse")),
            )
            .await;
            match renewed {
                Ok(times) => {
                    if let Some(l) = self.live.as_mut() {
                        l.renew_sent(started);
                        l.take_reply(started, times);
                    }
                }
                Err(e) => self.fail(&e),
            }
            return;
        }
        let limit = u16::try_from(MAX_NOTIFICATIONS).unwrap_or(u16::MAX);
        // The camera holds a pull for its timeout. Asking for less than the full 5 s when the
        // renewal is near keeps the renewal from being late by a whole poll (never under 1 s).
        let secs = live.pull_secs(started, FULL_PULL_SECS);
        let deadline = (secs < FULL_PULL_SECS).then(|| Duration::from_secs(secs.saturating_add(2)));
        let pulled = exchange(
            &self.client,
            port,
            &target,
            ACTION_PULL,
            deadline,
            || pull_messages_request_timeout(credential, limit, secs),
            parse_pull_messages_response,
        )
        .await;
        match pulled {
            Ok(messages) => {
                if let Some(l) = self.live.as_mut() {
                    l.pull_sent();
                }
                self.auth_refusals = 0;
                let queued = self.pending.len();
                self.accept(&messages);
                let produced = self.pending.len() > queued;
                if self.note_empty(produced, started) {
                    tokio::time::sleep(Duration::from_millis(EMPTY_PAUSE.as_millis())).await;
                }
            }
            Err(e) => self.fail(&e),
        }
    }

    /// Counts a reply that came back early and produced no signal (empty, or only unknown,
    /// invalid or surplus notifications); true when the pause is due (the count restarts).
    fn note_empty(&mut self, produced: bool, started: MonoMs) -> bool {
        let early = self
            .mono
            .now()
            .saturating_duration_since(started)
            .as_millis()
            < EARLY_EMPTY_MS;
        if produced || !early {
            self.early_empties = 0;
            return false;
        }
        self.early_empties = self.early_empties.saturating_add(1);
        if self.early_empties >= EARLY_EMPTY_LIMIT {
            self.early_empties = 0;
            return true;
        }
        false
    }

    /// Queues the signals of one response, all with the arrival of its last byte.
    fn accept(&mut self, messages: &PullMessages) {
        let c = &mut self.counters;
        c.invalid_notifications = c
            .invalid_notifications
            .saturating_add(count(messages.invalid));
        c.truncated_notifications = c
            .truncated_notifications
            .saturating_add(count(messages.truncated));
        let arrival = self.strict_arrival();
        for n in &messages.notifications {
            match map(n) {
                Mapped::Signal(kind, state) => self.queue_signal(kind, state, arrival),
                Mapped::Unknown => bump(&mut self.counters.unknown_topics),
                Mapped::Ignored => bump(&mut self.counters.ignored_notifications),
                Mapped::Invalid => bump(&mut self.counters.invalid_notifications),
            }
        }
    }

    fn queue_signal(
        &mut self,
        kind: wardenlens_core::events::EventKind,
        state: SignalState,
        arrival: Option<Arrival>,
    ) {
        match arrival {
            Some(at) => self.pending.push_back(SourceItem::Signal(RawSignal::new(
                self.camera.clone(),
                kind,
                EventSource::Onvif,
                state,
                at,
            ))),
            None => bump(&mut self.counters.unstamped_signals),
        }
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn bump(counter: &mut u64) {
    *counter = counter.saturating_add(1);
}

impl<W, M, J> SignalSource for PullPointSource<W, M, J>
where
    W: Clock + Send,
    M: MonotonicClock + Send,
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
            if self.live.is_some() {
                self.step_live().await;
            } else {
                self.step_down().await;
            }
        }
    }
}
