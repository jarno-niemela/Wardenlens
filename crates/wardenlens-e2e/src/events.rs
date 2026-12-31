//! The events the fake world serves (task #325): an in-memory store that lists newest first with a numeric cursor, and a
//! broadcast feed with a consistent snapshot, the way the engine's service offers one (ADR 0007 section 2). The real
//! `wardenlens-api` events route and event socket run over it; there is no engine. A test seeds history, then opens and
//! closes events while the page is on screen ([`World::open_event`](crate::World::open_event)), and reads back what the
//! page asked the list for ([`EventQuery`]).
//!
//! Synthetic data only: ids, cameras and kinds are what the test writes.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use wardenlens_api::{ShutdownSignal, ShutdownTrigger, shutdown_channel};
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventCursor, EventEnd, EventFeed, EventFilter, EventId, EventLimit,
    EventListError, EventLister, EventPage, EventParts, EventReview, EventSource, EventSources,
    EventSubscribe, FeedError, ReviewError, Subscription, Transition, Verdict, parse_event_kind,
};
use wardenlens_core::time::UnixMs;
use wardenlens_core::user::PrincipalKey;

use crate::error::Error;
use crate::recordings::percent_decode;

/// How many transitions the feed holds for a slow subscriber before it is told to resync.
const FEED_CAPACITY: usize = 256;

/// An event a test writes: when it started, and when it ended (`None`: still open), in UTC Unix milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventSeed<'a> {
    /// The event id (1 or more).
    pub id: u64,
    /// The camera id.
    pub camera: &'a str,
    /// The kind, as the API spells it (`person`, `motion`, ...).
    pub kind: &'a str,
    /// Start, UTC Unix milliseconds.
    pub started_at_ms: i64,
    /// End, UTC Unix milliseconds, or `None` while the event is open.
    pub ended_at_ms: Option<i64>,
}

fn invalid(what: &str, why: impl std::fmt::Display) -> Error {
    Error::World(format!("{what}: {why}"))
}

impl EventSeed<'_> {
    fn event(&self, verdict: Verdict) -> Result<Event, Error> {
        let started = UnixMs::new(self.started_at_ms).map_err(|e| invalid("an event start", e))?;
        let end = match self.ended_at_ms {
            None => EventEnd::Open,
            Some(at) => EventEnd::Closed {
                at: UnixMs::new(at).map_err(|e| invalid("an event end", e))?,
                reason: EndReason::Stopped,
            },
        };
        Event::new(EventParts {
            id: EventId::new(self.id).map_err(|e| invalid("an event id", e))?,
            camera: CameraId::new(self.camera).map_err(|e| invalid("an event camera", e))?,
            kind: parse_event_kind(self.kind).map_err(|e| invalid("an event kind", e))?,
            sources: EventSources::of(EventSource::Onvif),
            started_at: started,
            end,
            updated_at: started,
            verdict,
        })
        .map_err(|e| invalid("an event", e))
    }
}

/// A stable digest of a filter: the cursor this fake issues is bound to it, as the store's is (a cursor replayed with
/// another filter is `InvalidCursor`).
fn filter_digest(filter: &EventFilter) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut h = DefaultHasher::new();
    format!("{filter:?}").hash(&mut h);
    h.finish()
}

struct State {
    /// Every event by id: the store.
    rows: BTreeMap<u64, Event>,
    seq: u64,
    tx: broadcast::Sender<Transition>,
}

struct Inner {
    state: Mutex<State>,
    /// Whether the router serves the events routes at all (a world without `with_events` answers `503`, as before).
    enabled: AtomicBool,
    /// The service stop the event sockets watch: firing it closes every socket with `1001` (and any opened after it, as the
    /// real signal is sticky).
    stop: ShutdownTrigger,
    stop_signal: ShutdownSignal,
    /// Whether a correction waits before it is stored.
    corrections_wait: watch::Sender<bool>,
    /// Whether the sockets do not hear of a correction.
    corrections_silent: AtomicBool,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The world's events; clones share one state.
#[derive(Clone)]
pub(crate) struct FakeEvents(Arc<Inner>);

impl FakeEvents {
    pub(crate) fn new() -> Self {
        let (stop, stop_signal) = shutdown_channel();
        Self(Arc::new(Inner {
            stop,
            stop_signal,
            state: Mutex::new(State {
                rows: BTreeMap::new(),
                seq: 0,
                tx: broadcast::channel(FEED_CAPACITY).0,
            }),
            enabled: AtomicBool::new(false),
            corrections_wait: watch::Sender::new(false),
            corrections_silent: AtomicBool::new(false),
        }))
    }

    /// The signal the router's event sockets watch.
    pub(crate) fn stop_signal(&self) -> ShutdownSignal {
        self.0.stop_signal.clone()
    }

    /// Closes every event socket with `1001`, as a service shutdown does.
    pub(crate) fn stop_sockets(&self) {
        self.0.stop.fire();
    }

    pub(crate) fn enable(&self) {
        self.0.enabled.store(true, Ordering::SeqCst);
    }

    pub(crate) fn enabled(&self) -> bool {
        self.0.enabled.load(Ordering::SeqCst)
    }

    /// Puts an event in the store without a transition (history).
    pub(crate) fn store(&self, seed: &EventSeed<'_>, verdict: Verdict) -> Result<(), Error> {
        let e = seed.event(verdict)?;
        let mut s = lock(&self.0.state);
        if s.rows.contains_key(&seed.id) {
            return Err(Error::World(format!(
                "the event {} is seeded twice",
                seed.id
            )));
        }
        s.rows.insert(seed.id, e);
        Ok(())
    }

    /// One transition: the store takes the event, the feed announces it. Returns its `seq`.
    fn publish(&self, change: Change, e: Event) -> u64 {
        let mut s = lock(&self.0.state);
        s.seq = s.seq.saturating_add(1);
        s.rows.insert(e.id().get(), e.clone());
        let t = Transition {
            seq: s.seq,
            change,
            event: e,
        };
        let seq = t.seq;
        // No subscriber is not an error.
        let _ = s.tx.send(t);
        seq
    }

    /// An event opens now: stored and announced. Returns its `seq`.
    pub(crate) fn open(&self, seed: &EventSeed<'_>, verdict: Verdict) -> Result<u64, Error> {
        if seed.ended_at_ms.is_some() {
            return Err(invalid("opening an event", "it has an end"));
        }
        let e = seed.event(verdict)?;
        if lock(&self.0.state).rows.contains_key(&seed.id) {
            return Err(Error::World(format!(
                "the event {} exists already",
                seed.id
            )));
        }
        Ok(self.publish(Change::Opened, e))
    }

    /// The verdict on a stored event, open or closed, changes: stored and announced as `updated`. Returns its `seq`.
    pub(crate) fn judge(&self, id: u64, verdict: Verdict) -> Result<u64, Error> {
        let held = lock(&self.0.state).rows.get(&id).cloned();
        let Some(held) = held else {
            return Err(Error::World(format!("the event {id} is not stored")));
        };
        let mut parts = held.into_parts();
        if !parts.verdict.may_become(verdict) {
            return Err(Error::World(format!(
                "the event {id} cannot become {}",
                verdict.as_str()
            )));
        }
        parts.verdict = verdict;
        let judged = Event::new(parts).map_err(|e| invalid("a judged event", e))?;
        Ok(self.publish(Change::Updated, judged))
    }

    /// From now on no socket hears of a correction.
    pub(crate) fn silence_corrections(&self) {
        self.0.corrections_silent.store(true, Ordering::SeqCst);
    }

    /// Lets the corrections of the users wait, or go on.
    pub(crate) fn hold_corrections(&self, hold: bool) {
        self.0.corrections_wait.send_replace(hold);
    }

    /// Takes an event out of the store without a message, as the retention of the filtered events does.
    pub(crate) fn delete(&self, id: u64) {
        lock(&self.0.state).rows.remove(&id);
    }

    /// An open event closes at `at_ms`: stored and announced. Returns its `seq`.
    pub(crate) fn close(&self, id: u64, at_ms: i64) -> Result<u64, Error> {
        let held = lock(&self.0.state).rows.get(&id).cloned();
        let Some(held) = held else {
            return Err(Error::World(format!("the event {id} is not stored")));
        };
        if !held.is_open() {
            return Err(Error::World(format!("the event {id} is closed already")));
        }
        let mut parts = held.into_parts();
        parts.end = EventEnd::Closed {
            at: UnixMs::new(at_ms).map_err(|e| invalid("an event end", e))?,
            reason: EndReason::Stopped,
        };
        let closed = Event::new(parts).map_err(|e| invalid("a closed event", e))?;
        Ok(self.publish(Change::Closed, closed))
    }
}

pub(crate) struct FakeFeed(broadcast::Receiver<Transition>);

impl EventFeed for FakeFeed {
    async fn recv(&mut self) -> Result<Transition, FeedError> {
        match self.0.recv().await {
            Ok(t) => Ok(t),
            Err(RecvError::Lagged(n)) => Err(FeedError::Lagged(n)),
            Err(RecvError::Closed) => Err(FeedError::Closed),
        }
    }
}

impl EventSubscribe for FakeEvents {
    type Feed = FakeFeed;

    fn subscribe(&self) -> Subscription<FakeFeed> {
        let s = lock(&self.0.state);
        let open: Vec<Arc<Event>> = s
            .rows
            .values()
            .filter(|e| e.is_open())
            .cloned()
            .map(Arc::new)
            .collect();
        Subscription {
            feed: FakeFeed(s.tx.subscribe()),
            seq: s.seq,
            open: Arc::from(open),
        }
    }
}

impl EventLister for FakeEvents {
    fn list(
        &self,
        filter: &EventFilter,
        limit: EventLimit,
        cursor: Option<&EventCursor>,
    ) -> impl Future<Output = Result<EventPage, EventListError>> + Send {
        let out = (|| {
            let digest = format!("{:x}", filter_digest(filter));
            let skip = match cursor {
                None => 0,
                Some(c) => c
                    .as_token()
                    .strip_prefix('c')
                    .and_then(|rest| rest.split_once(':'))
                    .filter(|(_, d)| *d == digest)
                    .and_then(|(n, _)| n.parse::<usize>().ok())
                    .ok_or(EventListError::InvalidCursor)?,
            };
            let mut rows: Vec<Event> = lock(&self.0.state)
                .rows
                .values()
                .filter(|e| filter.matches(e))
                .cloned()
                .collect();
            rows.sort_by_key(|e| std::cmp::Reverse((e.started_at(), e.id().get())));
            let page: Vec<Event> = rows.iter().skip(skip).take(limit.get()).cloned().collect();
            let after = skip.saturating_add(page.len());
            let next = (after < rows.len())
                .then(|| EventCursor::from_token(format!("c{after}:{digest}")).ok())
                .flatten();
            Ok(EventPage::new(page, next))
        })();
        std::future::ready(out)
    }

    fn get(
        &self,
        id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send {
        let found = lock(&self.0.state).rows.get(&id.get()).cloned();
        std::future::ready(Ok(found))
    }
}

/// "Not a false alarm" (#841), as the service does it: stored, then told to every socket if that is a change.
impl EventReview for FakeEvents {
    async fn make_real(&self, id: EventId, _by: PrincipalKey) -> Result<Event, ReviewError> {
        let mut waits = self.0.corrections_wait.subscribe();
        waits
            .wait_for(|hold| !hold)
            .await
            .map_err(|_| ReviewError::Unavailable)?;
        let held = lock(&self.0.state).rows.get(&id.get()).cloned();
        let held = held.ok_or(ReviewError::UnknownEvent)?;
        if !Verdict::applies_to(held.kind()) {
            return Err(ReviewError::WrongKind);
        }
        if held.verdict() == Verdict::Real {
            return Ok(held);
        }
        let mut parts = held.into_parts();
        parts.verdict = Verdict::Real;
        let real = Event::new(parts).map_err(|_| ReviewError::Failed)?;
        if self.0.corrections_silent.load(Ordering::SeqCst) {
            lock(&self.0.state).rows.insert(id.get(), real.clone());
        } else {
            self.publish(Change::Updated, real.clone());
        }
        Ok(real)
    }
}

/// What one request to the events list asked for, as the server logged it. Values are percent-decoded; a parameter the page
/// did not send is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventQuery {
    /// `camera`.
    pub camera: Option<String>,
    /// `kind`.
    pub kind: Option<String>,
    /// `from`, as sent (RFC 3339 text).
    pub from: Option<String>,
    /// `to`, as sent (RFC 3339 text).
    pub to: Option<String>,
    /// `limit`.
    pub limit: Option<String>,
    /// `show`.
    pub show: Option<String>,
    /// `cursor`.
    pub cursor: Option<String>,
}

impl EventQuery {
    /// Reads a logged `path?query`; `None` for any other path (the event socket included), an unknown or repeated key, or a
    /// bad escape. A request with no query is the list with every default.
    #[must_use]
    pub fn parse(path_and_query: &str) -> Option<Self> {
        let (path, query) = match path_and_query.split_once('?') {
            Some((p, q)) => (p, q),
            None => (path_and_query, ""),
        };
        if path != "/api/v1/events" {
            return None;
        }
        let mut out = Self::default();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=')?;
            let slot = match key {
                "camera" => &mut out.camera,
                "kind" => &mut out.kind,
                "from" => &mut out.from,
                "to" => &mut out.to,
                "limit" => &mut out.limit,
                "show" => &mut out.show,
                "cursor" => &mut out.cursor,
                _ => return None,
            };
            if slot.replace(percent_decode(value)?).is_some() {
                return None;
            }
        }
        Some(out)
    }
}

#[cfg(test)]
#[path = "events_tests.rs"]
mod tests;
