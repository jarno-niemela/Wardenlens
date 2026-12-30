//! The open set, the sequence number, the broadcast and the write queue of ADR 0007 section 6,
//! under **one** `std` mutex that is never held across an `.await`.
//!
//! The engine task calls [`Hub::publish`] once per step with all of the step's transitions: inside
//! one acquisition each transition updates the open set (marking the snapshot dirty), is sent on the
//! broadcast and is submitted to the write queue. A subscriber therefore sees the state before a
//! step or after it, never between two of its transitions, and [`Hub::subscribe`] returns the feed,
//! the snapshot and its `seq` from one acquisition (W13). The orphan sweep reads the open ids and
//! the queue's ids in one acquisition too ([`Hub::keep_ids`]), so a row whose `Closed` is still on
//! its way to the store is never swept (W7).
//!
//! The snapshot is rebuilt lazily: a transition updates one map entry and a flag, and `subscribe`
//! rebuilds the `Arc<[Arc<Event>]>` only when the flag is set.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::broadcast;
use wardenlens_core::camera::CameraId;
use wardenlens_core::events::{
    Event, EventFeed, EventId, EventSubscribe, FeedError, Subscription, Transition,
};

use super::queue::{QueueCounters, WriteQueue};
use super::tally::{Tally, VerdictCounts};

/// The broadcast's capacity, in transitions (ADR 0007 section 6).
pub(crate) const BROADCAST_CAPACITY: usize = 4_096;

struct Inner {
    /// The `seq` of the last transition reflected in `open`.
    seq: u64,
    open: BTreeMap<EventId, Arc<Event>>,
    dirty: bool,
    snapshot: Arc<[Arc<Event>]>,
    queue: WriteQueue,
    tally: Tally,
    /// `None` once [`Hub::close`] ran: every feed then reports `Closed`.
    tx: Option<broadcast::Sender<Transition>>,
}

/// See the module documentation.
pub(crate) struct Hub {
    inner: Mutex<Inner>,
    /// Wakes the writer when a step queued something (a stored permit, so no wake is missed).
    wake: tokio::sync::Notify,
    /// Wakes whoever waits in [`Hub::written`].
    finished: tokio::sync::Notify,
}

impl Hub {
    pub(crate) fn new() -> Self {
        Self::with_capacity(BROADCAST_CAPACITY)
    }

    /// A hub whose broadcast holds `capacity` transitions (tests shrink it to force lag).
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(1));
        Self {
            inner: Mutex::new(Inner {
                seq: 0,
                open: BTreeMap::new(),
                dirty: false,
                snapshot: Arc::from(Vec::new()),
                queue: WriteQueue::default(),
                tally: Tally::default(),
                tx: Some(tx),
            }),
            wake: tokio::sync::Notify::new(),
            finished: tokio::sync::Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Every mutation is a complete update of plain values: a panic elsewhere cannot leave half
        // of one behind, so a poisoned lock is still usable.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Publishes one engine step: for each transition in order, the open set, the broadcast and the
    /// write queue change together, with no `.await` and no other lock held.
    pub(crate) fn publish(&self, step: Vec<Transition>) {
        if step.is_empty() {
            return;
        }
        let mut g = self.lock();
        for t in step {
            g.seq = t.seq;
            let id = t.event.id();
            // By the event, not by the change: a late verdict is an `Updated` of a closed event.
            if t.event.is_open() {
                g.open.insert(id, Arc::new(t.event.clone()));
            } else {
                g.open.remove(&id);
            }
            g.dirty = true;
            g.tally.count(&t.event);
            if let Some(tx) = &g.tx {
                // No subscriber is not an error.
                let _ = tx.send(t.clone());
            }
            g.queue.submit(t);
        }
        drop(g);
        self.wake.notify_one();
    }

    /// Completes when a step queued something since the last wait (or one is already pending).
    pub(crate) async fn queued_wake(&self) {
        self.wake.notified().await;
    }

    /// Ends every feed: they see `Closed` after the transitions already sent.
    pub(crate) fn close(&self) {
        self.lock().tx = None;
        self.finished.notify_waiters();
    }

    /// Whether event `id` is open.
    pub(crate) fn is_open(&self, id: EventId) -> bool {
        self.lock().open.contains_key(&id)
    }

    /// Tells the subscribers of `t`, a change of a closed event that is stored already. The open set does not change and
    /// nothing is queued.
    pub(crate) fn announce(&self, t: Transition) {
        let mut g = self.lock();
        g.seq = t.seq;
        g.tally.correct(&t.event);
        if let Some(tx) = &g.tx {
            let _ = tx.send(t);
        }
    }

    /// Waits until no write of event `id` is queued or under way. `false` if the hub closes before.
    pub(crate) async fn written(&self, id: EventId) -> bool {
        loop {
            let finished = self.finished.notified();
            tokio::pin!(finished);
            // From here on no wake is missed.
            finished.as_mut().enable();
            {
                let g = self.lock();
                if !g.queue.holds(id) {
                    return true;
                }
                if g.tx.is_none() {
                    return false;
                }
            }
            finished.await;
        }
    }

    /// Takes up to `n` queued transitions for the writer.
    pub(crate) fn take_batch(&self, n: usize) -> Vec<Transition> {
        self.lock().queue.take_batch(n)
    }

    /// The writer reports a batch committed or dropped.
    pub(crate) fn finish(&self, ids: impl IntoIterator<Item = EventId>) {
        self.lock().queue.finish(ids);
        self.finished.notify_waiters();
    }

    /// Entries waiting in the write queue.
    pub(crate) fn queued(&self) -> usize {
        self.lock().queue.len()
    }

    /// Nothing queued and nothing in flight.
    pub(crate) fn queue_idle(&self) -> bool {
        self.lock().queue.is_idle()
    }

    pub(crate) fn queue_counters(&self) -> QueueCounters {
        self.lock().queue.counters()
    }

    /// How many `motion` events of each camera closed with which verdict since the start. Late verdicts are
    /// counted in; a pending event is not counted yet.
    pub(crate) fn verdict_counts(&self) -> Vec<(CameraId, VerdictCounts)> {
        self.lock().tally.counts()
    }

    /// The ids the open set holds, for the heartbeat.
    pub(crate) fn open_ids(&self) -> Vec<EventId> {
        self.lock().open.keys().copied().collect()
    }

    /// The orphan sweep's `keep`: the open set's ids plus every id queued or in flight, read in
    /// **one** acquisition.
    pub(crate) fn keep_ids(&self) -> Vec<EventId> {
        let g = self.lock();
        let mut keep: Vec<EventId> = g.open.keys().copied().collect();
        keep.extend(g.queue.ids());
        keep
    }
}

/// One subscriber's view of the broadcast.
pub(crate) struct BroadcastFeed(Option<broadcast::Receiver<Transition>>);

impl EventFeed for BroadcastFeed {
    async fn recv(&mut self) -> Result<Transition, FeedError> {
        let Some(rx) = self.0.as_mut() else {
            return Err(FeedError::Closed);
        };
        match rx.recv().await {
            Ok(t) => Ok(t),
            Err(broadcast::error::RecvError::Lagged(n)) => Err(FeedError::Lagged(n)),
            Err(broadcast::error::RecvError::Closed) => Err(FeedError::Closed),
        }
    }
}

impl EventSubscribe for Hub {
    type Feed = BroadcastFeed;

    fn subscribe(&self) -> Subscription<BroadcastFeed> {
        let mut g = self.lock();
        if g.dirty {
            let rebuilt: Vec<Arc<Event>> = g.open.values().cloned().collect();
            g.snapshot = Arc::from(rebuilt);
            g.dirty = false;
        }
        Subscription {
            feed: BroadcastFeed(g.tx.as_ref().map(broadcast::Sender::subscribe)),
            seq: g.seq,
            open: Arc::clone(&g.snapshot),
        }
    }
}
