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
//! 3. **Renew** when [`RENEW_AFTER`] of monotonic time has passed since the subscription was
//!    created or last renewed (the subscription lives 60 s), before the next pull. A renewal sends no
//!    `Lost`: the camera's `Initialized` messages re-establish state only after a re-creation.
//! 4. After **any failure** (an unreachable camera, a closed connection, an empty or malformed
//!    reply, a renew fault, a refused address) yield `Lost` once, if `Connected` had been yielded,
//!    wait for the delay core's connection state chose (`Backoff`, later `Degraded`) and create a
//!    new subscription. The old one is not unsubscribed; it expires after 60 s.
//!
//! An empty `PullMessagesResponse` (no notification inside it) is the normal answer to a pull
//! that timed out and is not a failure; an empty HTTP body (a Tapo does that for `PT10S`) is.
//!
//! # Time
//!
//! The wall clock only stamps (`Arrival::wall`); every deadline is on the injected
//! [`MonotonicClock`]. The wait for a retry is a `tokio` sleep of the remaining monotonic time, so
//! a test with a paused `tokio` clock does not wait. A signal is stamped once per response,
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
//! `NotAuthorized`) end the source with [`SourceError::CredentialsRefused`], after the pending
//! `Lost`. One stray refusal does not: flaky cameras exist. Every other failure is retried for
//! good. A request that cannot be built (a user name XML cannot carry, no random source or clock)
//! is retried too, with the same backoff and no connection opened: it shows as `Degraded`.
//!
//! # Credentials
//!
//! Only in the WS-Security digest of each request, built by the crate's one builder (see
//! [`crate::wsse`]) and wiped after use. `Debug` of the source prints the state only.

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
    MAX_NOTIFICATIONS, PullMessages, PullPointAddress, PullPointRequest, create_pull_point_request,
    parse_create_pull_point_response, parse_pull_messages_response, parse_renew_response,
    pull_messages_request, renew_request,
};
use crate::pullpoint_topics::{Mapped, map};
use crate::transport::{Request1, post_with_attempts};

/// Monotonic time after which a subscription is renewed: half of its 60 s life, so a renewal that
/// is slow or has to be repeated still lands in time.
pub const RENEW_AFTER: DurationMs = DurationMs::from_secs(30);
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
    /// Subscription addresses refused by [`parse_subscription_address`](crate::pullpoint::parse_subscription_address).
    pub refused_addresses: u64,
}

/// A live subscription.
struct Live {
    port: u16,
    target: String,
    renew_due: MonoMs,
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
            Err(_) => UnixMs::new(946_684_800_000).unwrap_or(UnixMs::MAX),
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
                self.auth_refusals = 0;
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
        let (port, target, renew_due) = (live.port, live.target.clone(), live.renew_due);
        if self.mono.now() >= renew_due {
            let renewed = match renew_request(self.client.credential()) {
                Ok(r) => exchange(&self.client, port, &target, &r, parse_renew_response).await,
                Err(e) => Err(e),
            };
            match renewed {
                Ok(()) => {
                    if let Some(l) = self.live.as_mut() {
                        l.renew_due = self.mono.now().saturating_add(RENEW_AFTER);
                    }
                }
                Err(e) => self.fail(&e),
            }
            return;
        }
        let limit = u16::try_from(MAX_NOTIFICATIONS).unwrap_or(u16::MAX);
        let pulled = match pull_messages_request(self.client.credential(), limit) {
            Ok(r) => {
                exchange(
                    &self.client,
                    port,
                    &target,
                    &r,
                    parse_pull_messages_response,
                )
                .await
            }
            Err(e) => Err(e),
        };
        match pulled {
            Ok(messages) => self.accept(&messages),
            Err(e) => self.fail(&e),
        }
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

/// One request to the configured host. A single attempt: the source's loop owns the retry.
async fn exchange<T>(
    client: &OnvifClient,
    port: u16,
    path: &str,
    request: &PullPointRequest,
    parse: impl FnOnce(&[u8]) -> Result<T, OnvifError>,
) -> Result<T, OnvifError> {
    let envelope = request.envelope.clone();
    let build = || Ok(envelope.clone());
    let req = Request1 {
        host: client.host(),
        port,
        path,
        action: request.action,
        body: &build,
    };
    let (status, reply) = post_with_attempts(&req, client.config(), 1).await?;
    match parse(&reply) {
        Ok(v) if (200..300).contains(&status) => Ok(v),
        Err(e @ (OnvifError::SoapFault | OnvifError::NotAuthorized)) => Err(e),
        Err(e) if (200..300).contains(&status) => Err(e),
        _ => Err(OnvifError::HttpStatus { status }),
    }
}

/// `CreatePullPointSubscription` and the checked address of the new subscription.
async fn create(client: &OnvifClient, now: MonoMs) -> Result<Live, OnvifError> {
    let request = create_pull_point_request(client.credential(), None)?;
    let address: PullPointAddress = exchange(
        client,
        client.port().get(),
        client.events_path(),
        &request,
        |r| parse_create_pull_point_response(r, client.host()),
    )
    .await?;
    Ok(Live {
        port: address.port().get(),
        target: address.request_target(),
        renew_due: now.saturating_add(RENEW_AFTER),
    })
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn bump(counter: &mut u64) {
    *counter = counter.saturating_add(1);
}

/// What kind of failure `e` is, for core's connection state.
fn classify(e: &OnvifError) -> FailureKind {
    match e {
        OnvifError::Unauthorized | OnvifError::NotAuthorized => FailureKind::Auth,
        OnvifError::Timeout => FailureKind::Timeout,
        OnvifError::Unreachable { .. } | OnvifError::Transport => FailureKind::Refused,
        OnvifError::UserNotXmlSafe
        | OnvifError::Random
        | OnvifError::Clock
        | OnvifError::InvalidServicePath
        | OnvifError::InvalidToken => FailureKind::Other,
        _ => FailureKind::Protocol,
    }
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
