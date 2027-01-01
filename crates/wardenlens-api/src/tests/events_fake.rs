//! An in-memory events port for the tests of the list route and the event socket: a store that
//! lists newest first with a numeric cursor, and a broadcast feed with a consistent snapshot, the
//! way the engine's service offers one (ADR 0007 section 2). Synthetic data only.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use tokio::sync::broadcast::error::RecvError;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Change, EndReason, Event, EventCursor, EventEnd, EventFeed, EventFilter, EventId, EventKind,
    EventLimit, EventListError, EventLister, EventPage, EventParts, EventSource, EventSources,
    EventSubscribe, FeedError, FilterReason, Subscription, Transition, Verdict,
};
use wardenlens_core::time::UnixMs;

/// A stable digest of a filter: the cursor this fake issues is bound to it, as the store's is
/// (a cursor replayed with another filter is `InvalidCursor`).
fn filter_digest(filter: &EventFilter) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut h = DefaultHasher::new();
    format!("{filter:?}").hash(&mut h);
    h.finish()
}

/// An event of `camera` and `kind`, from `start` to `end` (`None`: open), on the ONVIF channel.
pub(crate) fn event(id: u64, camera: &str, kind: EventKind, start: i64, end: Option<i64>) -> Event {
    Event::new(EventParts {
        id: EventId::new(id).unwrap(),
        camera: CameraId::new(camera).unwrap(),
        kind,
        sources: EventSources::of(EventSource::Onvif),
        started_at: UnixMs::new(start).unwrap(),
        end: match end {
            None => EventEnd::Open,
            Some(at) => EventEnd::Closed {
                at: UnixMs::new(at).unwrap(),
                reason: EndReason::Stopped,
            },
        },
        updated_at: UnixMs::new(start).unwrap(),
        verdict: Verdict::None,
    })
    .unwrap()
}

/// `e` with `verdict` (which must fit its kind).
pub(crate) fn judged(e: Event, verdict: Verdict) -> Event {
    let mut parts = e.into_parts();
    parts.verdict = verdict;
    Event::new(parts).unwrap()
}

/// Every verdict, with the two fields of its JSON.
pub(crate) const VERDICTS: [(Verdict, &str, Option<&str>); 7] = [
    (Verdict::None, "none", None),
    (Verdict::Pending, "pending", None),
    (Verdict::Real, "real", None),
    (
        Verdict::Filtered(FilterReason::UsualMotion),
        "filtered",
        Some("usual_motion"),
    ),
    (
        Verdict::Filtered(FilterReason::Streak),
        "filtered",
        Some("streak"),
    ),
    (
        Verdict::Filtered(FilterReason::LightChange),
        "filtered",
        Some("light_change"),
    ),
    (
        Verdict::Filtered(FilterReason::NotWatched),
        "filtered",
        Some("not_watched"),
    ),
];

struct State {
    /// Every event by id: the store.
    rows: BTreeMap<u64, Event>,
    seq: u64,
    tx: broadcast::Sender<Transition>,
}

struct Inner {
    state: Mutex<State>,
    /// The filter of every listing.
    calls: Mutex<Vec<EventFilter>>,
    fail: AtomicBool,
}

/// The fake port; clones share one state.
#[derive(Clone)]
pub(crate) struct FakeEvents(Arc<Inner>);

impl FakeEvents {
    /// A port whose feed holds `capacity` transitions.
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                rows: BTreeMap::new(),
                seq: 0,
                tx: broadcast::channel(capacity).0,
            }),
            calls: Mutex::default(),
            fail: AtomicBool::new(false),
        }))
    }

    pub(crate) fn new() -> Self {
        Self::with_capacity(64)
    }

    /// Puts an event in the store without a transition (history).
    pub(crate) fn store(&self, e: Event) {
        let mut s = self.0.state.lock().unwrap();
        s.rows.insert(e.id().get(), e);
    }

    /// One transition: the store takes the event, the feed announces it. Returns its `seq`.
    pub(crate) fn publish(&self, change: Change, e: Event) -> u64 {
        let mut s = self.0.state.lock().unwrap();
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

    /// Every listing's filter so far.
    pub(crate) fn calls(&self) -> Vec<EventFilter> {
        self.0.calls.lock().unwrap().clone()
    }

    pub(crate) fn fail_listing(&self, fail: bool) {
        self.0.fail.store(fail, Ordering::SeqCst);
    }

    /// Ends the feed: every subscriber sees it closed (the service stopped).
    pub(crate) fn close_feed(&self) {
        let mut s = self.0.state.lock().unwrap();
        s.tx = broadcast::channel(1).0;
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
        let s = self.0.state.lock().unwrap();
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
        self.0.calls.lock().unwrap().push(filter.clone());
        let out = (|| {
            if self.0.fail.load(Ordering::SeqCst) {
                return Err(EventListError::Failed);
            }
            let skip = match cursor {
                None => 0,
                Some(c) => c
                    .as_token()
                    .strip_prefix("c")
                    .and_then(|rest| rest.split_once(':'))
                    .filter(|(_, digest)| *digest == format!("{:x}", filter_digest(filter)))
                    .and_then(|(n, _)| n.parse::<usize>().ok())
                    .ok_or(EventListError::InvalidCursor)?,
            };
            let mut rows: Vec<Event> = self
                .0
                .state
                .lock()
                .unwrap()
                .rows
                .values()
                .filter(|e| filter.matches(e))
                .cloned()
                .collect();
            rows.sort_by_key(|e| std::cmp::Reverse((e.started_at(), e.id().get())));
            let page: Vec<Event> = rows.iter().skip(skip).take(limit.get()).cloned().collect();
            let after = skip.saturating_add(page.len());
            let next = (after < rows.len()).then(|| {
                EventCursor::from_token(format!("c{after}:{:x}", filter_digest(filter))).unwrap()
            });
            Ok(EventPage::new(page, next))
        })();
        std::future::ready(out)
    }

    fn get(
        &self,
        id: EventId,
    ) -> impl Future<Output = Result<Option<Event>, EventListError>> + Send {
        let found = self.0.state.lock().unwrap().rows.get(&id.get()).cloned();
        std::future::ready(Ok(found))
    }
}
