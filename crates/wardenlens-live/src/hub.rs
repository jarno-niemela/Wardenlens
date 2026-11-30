//! The hub: shared state, the producer side and the subscriber side.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_core::video::{Frame, H264Params};

use crate::limits::{FRAME_OVERHEAD_BYTES, LiveLimits, MAX_PARAM_SET_BYTES};

/// Why a subscription was refused. One variant per cause (ERR-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HubError {
    /// The hub already has its maximum number of subscribers.
    #[error("the stream already has its maximum of {max} subscribers")]
    TooManySubscribers {
        /// The cap that was reached.
        max: usize,
    },
    /// The hub was closed (shutdown or the source is gone).
    #[error("the live stream is closed")]
    Closed,
}

/// A frame as the hub published it: the frame, its hub sequence number and the monotonic time it arrived.
#[derive(Debug)]
pub struct LiveFrame {
    seq: u64,
    at: MonoMs,
    frame: Frame,
}

impl LiveFrame {
    /// The hub sequence number: 1 for the first published frame, then 1 more per frame (also for frames a
    /// subscriber skipped, so a gap in `seq` is visible).
    #[must_use]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// The injected monotonic clock's reading when the hub accepted the frame.
    #[must_use]
    pub const fn at(&self) -> MonoMs {
        self.at
    }

    /// The frame.
    #[must_use]
    pub const fn frame(&self) -> &Frame {
        &self.frame
    }
}

/// What a subscriber reads, in order.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum HubItem {
    /// The SPS/PPS in force. Delivered before the first keyframe and again whenever they changed while the
    /// subscriber was not reading (a skip).
    Params(Arc<H264Params>),
    /// `frames` frames were dropped for this subscriber; the next frame is a keyframe.
    Skipped {
        /// How many frames this subscriber lost since its last item.
        frames: u64,
    },
    /// A frame.
    Frame(Arc<LiveFrame>),
    /// The hub was closed and the queue is drained. Every later call returns this again.
    End,
}

enum Entry {
    Params(Arc<H264Params>),
    Skipped(u64),
    Frame(Arc<LiveFrame>, usize),
}

struct SubState {
    entries: VecDeque<Entry>,
    bytes: usize,
    /// Dropping frames until a keyframe (before the first one, or after a skip).
    waiting: bool,
    /// Something was queued for this subscriber at least once. Delta frames dropped before the very first
    /// keyframe are the join wait, not a skip.
    started: bool,
    pending_skip: u64,
    skipped_total: u64,
    sent_params_version: u64,
    notify: Arc<Notify>,
}

/// One frame of the cached GOP. `params_before` is set on the keyframe (the parameters it was encoded with)
/// and on any later frame that changed them, so a joiner gets the same `Params`-before-frame order a live
/// reader got.
struct GopEntry {
    frame: Arc<LiveFrame>,
    size: usize,
    params_before: Option<Arc<H264Params>>,
}

struct State {
    closed: bool,
    seq: u64,
    params: Option<Arc<H264Params>>,
    params_version: u64,
    /// The current GOP (keyframe first) when it is whole and within its cap.
    gop: Vec<GopEntry>,
    gop_bytes: usize,
    gop_valid: bool,
    subs: BTreeMap<u64, SubState>,
    next_id: u64,
    /// The latest stamp handed out (see `publish`).
    last_at: MonoMs,
}

impl State {
    /// Keeps the current GOP for joiners: reset at a keyframe, extended by every frame, and marked unusable
    /// when a frame is missing inside it or it outgrows its cap (a joiner then waits for the next keyframe).
    fn cache_gop(
        &mut self,
        live: &Arc<LiveFrame>,
        size: usize,
        params_before: Option<Arc<H264Params>>,
        breaks_gop: bool,
        limits: &LiveLimits,
    ) {
        if live.frame.is_keyframe {
            self.gop.clear();
            self.gop_bytes = 0;
            self.gop_valid = true;
        } else if breaks_gop {
            self.gop_valid = false;
        }
        if !self.gop_valid {
            self.gop.clear();
            self.gop_bytes = 0;
            return;
        }
        let new_bytes = self.gop_bytes.saturating_add(size);
        if self.gop.len() >= limits.gop_frames() || new_bytes > limits.gop_bytes() {
            self.gop.clear();
            self.gop_bytes = 0;
            self.gop_valid = false;
            return;
        }
        self.gop_bytes = new_bytes;
        self.gop.push(GopEntry {
            frame: Arc::clone(live),
            size,
            params_before,
        });
    }
}

impl SubState {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            bytes: 0,
            waiting: true,
            started: false,
            pending_skip: 0,
            skipped_total: 0,
            sent_params_version: 0,
            notify: Arc::new(Notify::new()),
        }
    }

    fn note_skipped(&mut self, n: u64) {
        self.pending_skip = self.pending_skip.saturating_add(n);
        self.skipped_total = self.skipped_total.saturating_add(n);
    }

    fn can_hold(&self, size: usize, limits: &LiveLimits) -> bool {
        self.entries.len() < limits.queue_frames()
            && self.bytes.saturating_add(size) <= limits.queue_bytes()
    }

    /// Drops the whole queue; the frames (and earlier skip markers) it held become pending skips.
    fn reset(&mut self) {
        let mut lost: u64 = 0;
        for e in self.entries.drain(..) {
            match e {
                Entry::Frame(..) => lost = lost.saturating_add(1),
                Entry::Skipped(n) => self.pending_skip = self.pending_skip.saturating_add(n),
                Entry::Params(_) => {}
            }
        }
        self.bytes = 0;
        // The dropped markers were already counted in `skipped_total` when they were made.
        self.skipped_total = self.skipped_total.saturating_add(lost);
        self.pending_skip = self.pending_skip.saturating_add(lost);
        // A dropped params entry must be sent again at the resume point.
        self.sent_params_version = 0;
    }

    fn offer(
        &mut self,
        live: &Arc<LiveFrame>,
        size: usize,
        limits: &LiveLimits,
        params: Option<&Arc<H264Params>>,
        version: u64,
    ) {
        let key = live.frame.is_keyframe;
        if !key {
            if self.waiting {
                if self.started {
                    self.note_skipped(1);
                }
                return;
            }
            if live.frame.discontinuity {
                // Frames are missing before this one: what follows cannot be decoded.
                self.waiting = true;
                self.note_skipped(1);
                return;
            }
        }
        if size > limits.queue_bytes() {
            // It can never fit, so dropping what is queued would help nobody: skip just this frame, and
            // wait for the next keyframe (what follows it cannot be decoded). This counts as having started.
            self.started = true;
            self.waiting = true;
            self.note_skipped(1);
            return;
        }
        if !self.can_hold(size, limits) {
            // An empty queue always holds one frame (`size` is within the cap and `queue_frames` >= 4).
            self.reset();
            self.waiting = true;
            if !key {
                self.note_skipped(1);
                return;
            }
        }
        if self.waiting {
            // Resume (or first start): tell the reader what it missed.
            self.waiting = false;
            self.started = true;
            if self.pending_skip > 0 {
                self.entries.push_back(Entry::Skipped(self.pending_skip));
                self.pending_skip = 0;
            }
        }
        // `Params` precedes the first frame that uses them: after a resume, and also for a reader that is
        // keeping up when a frame changed them.
        if let Some(p) = params
            && self.sent_params_version != version
        {
            self.entries.push_back(Entry::Params(Arc::clone(p)));
            self.sent_params_version = version;
        }
        self.bytes = self.bytes.saturating_add(size);
        self.entries.push_back(Entry::Frame(Arc::clone(live), size));
    }
}

struct Inner {
    camera: CameraId,
    role: StreamRole,
    limits: LiveLimits,
    state: Mutex<State>,
}

impl Inner {
    fn close(&self) {
        let mut st = self.lock();
        st.closed = true;
        for sub in st.subs.values() {
            sub.notify.notify_one();
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A poisoned lock only means another thread panicked in a short, allocation-only section; the state
        // is plain data and still consistent enough to serve (ERR-1: never propagate a panic).
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The bytes a frame is charged against a queue: its data, the parameter sets it carries and the fixed
/// per-frame overhead.
pub(crate) fn charge(frame: &Frame) -> usize {
    let params = frame
        .params
        .as_ref()
        .map_or(0, |p| p.sps.len().saturating_add(p.pps.len()));
    frame
        .data
        .len()
        .saturating_add(params)
        .saturating_add(FRAME_OVERHEAD_BYTES)
}

/// The fan-out hub of one camera stream. Cloning gives another handle to the same hub.
///
/// Dropping the last handle closes the hub (the source is gone), so no subscriber waits forever.
pub struct LiveHub<C> {
    inner: Arc<Inner>,
    clock: Arc<C>,
    /// Shared by every handle; closes the hub when the last one drops. Subscriptions do not hold it.
    producers: Arc<CloseOnDrop>,
}

struct CloseOnDrop(Arc<Inner>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl<C> Clone for LiveHub<C> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            clock: Arc::clone(&self.clock),
            producers: Arc::clone(&self.producers),
        }
    }
}

impl<C: MonotonicClock> LiveHub<C> {
    /// A hub with no subscribers and no frames.
    #[must_use]
    pub fn new(camera: CameraId, role: StreamRole, limits: LiveLimits, clock: C) -> Self {
        let inner = Arc::new(Inner {
            camera,
            role,
            limits,
            state: Mutex::new(State {
                closed: false,
                seq: 0,
                params: None,
                params_version: 0,
                gop: Vec::new(),
                gop_bytes: 0,
                gop_valid: false,
                subs: BTreeMap::new(),
                next_id: 0,
                last_at: MonoMs::from_millis(0),
            }),
        });
        Self {
            producers: Arc::new(CloseOnDrop(Arc::clone(&inner))),
            inner,
            clock: Arc::new(clock),
        }
    }

    /// The camera this hub serves.
    #[must_use]
    pub fn camera(&self) -> &CameraId {
        &self.inner.camera
    }

    /// The stream role this hub serves.
    #[must_use]
    pub fn role(&self) -> StreamRole {
        self.inner.role
    }

    /// The caps in force.
    #[must_use]
    pub fn limits(&self) -> LiveLimits {
        self.inner.limits
    }

    /// How many frames were published so far.
    #[must_use]
    pub fn published(&self) -> u64 {
        self.inner.lock().seq
    }

    /// How many subscriptions are open.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().subs.len()
    }

    /// Offers one frame to every subscriber. Never waits for a subscriber and never fails: a subscriber with
    /// no room skips to its next keyframe. A published frame after [`LiveHub::close`] is ignored.
    pub fn publish(&self, mut frame: Frame) {
        let limits = self.inner.limits;
        // Read outside the lock: the clock is caller-supplied code and must not run under the hub mutex.
        let read = self.clock.now();
        let mut st = self.inner.lock();
        if st.closed {
            return;
        }
        // With several handles a later `seq` can have read an earlier time: clamp, so the stamp never goes
        // backwards along `seq`.
        let at = read.max(st.last_at);
        st.last_at = at;
        st.seq = st.seq.saturating_add(1);
        let key = frame.is_keyframe;
        let discontinuity = frame.discontinuity;
        let mut params_changed = false;
        let mut params_rejected = false;
        if let Some(p) = &frame.params {
            if p.sps.len() <= MAX_PARAM_SET_BYTES && p.pps.len() <= MAX_PARAM_SET_BYTES {
                if st.params.as_deref() != Some(p) {
                    st.params = Some(Arc::new(p.clone()));
                    st.params_version = st.params_version.saturating_add(1);
                    params_changed = true;
                }
            } else {
                // Hostile or broken: strip them (so they are neither stored nor queued) and forget the old
                // ones, which no longer describe the stream.
                frame.params = None;
                st.params = None;
                params_rejected = true;
            }
        }
        let size = charge(&frame);
        let live = Arc::new(LiveFrame {
            seq: st.seq,
            at,
            frame,
        });
        let params_before = if key || params_changed {
            st.params.clone()
        } else {
            None
        };
        st.cache_gop(
            &live,
            size,
            params_before,
            discontinuity || params_rejected,
            &limits,
        );
        let params = st.params.clone();
        let version = st.params_version;
        for sub in st.subs.values_mut() {
            sub.offer(&live, size, &limits, params.as_ref(), version);
            sub.notify.notify_one();
        }
    }

    /// Ends every subscription once its queue is drained, and refuses new ones.
    pub fn close(&self) {
        self.inner.close();
    }

    /// A new subscriber. It first receives the cached parameters and the current GOP (starting at its
    /// keyframe); with no whole GOP cached yet it waits for the next keyframe.
    ///
    /// # Errors
    /// [`HubError::TooManySubscribers`] at the cap, [`HubError::Closed`] after [`LiveHub::close`].
    pub fn subscribe(&self) -> Result<Subscription, HubError> {
        let mut st = self.inner.lock();
        if st.closed {
            return Err(HubError::Closed);
        }
        let max = self.inner.limits.max_subscribers();
        if st.subs.len() >= max {
            return Err(HubError::TooManySubscribers { max });
        }
        let mut sub = SubState::new();
        if st.gop_valid && !st.gop.is_empty() {
            sub.waiting = false;
            sub.started = true;
            for g in &st.gop {
                if let Some(p) = &g.params_before {
                    sub.entries.push_back(Entry::Params(Arc::clone(p)));
                }
                sub.bytes = sub.bytes.saturating_add(g.size);
                sub.entries
                    .push_back(Entry::Frame(Arc::clone(&g.frame), g.size));
            }
            sub.sent_params_version = st.params_version;
        }
        let id = st.next_id;
        st.next_id = st.next_id.saturating_add(1);
        let notify = Arc::clone(&sub.notify);
        st.subs.insert(id, sub);
        Ok(Subscription {
            inner: Arc::clone(&self.inner),
            id,
            notify,
        })
    }
}

/// One subscriber's view. Dropping it frees its slot.
pub struct Subscription {
    inner: Arc<Inner>,
    id: u64,
    notify: Arc<Notify>,
}

impl Subscription {
    /// The next item, waiting for one. Cancel-safe: dropping the future loses nothing.
    pub async fn next(&mut self) -> HubItem {
        loop {
            if let Some(item) = self.try_next() {
                return item;
            }
            self.notify.notified().await;
        }
    }

    /// The next item if one is ready.
    pub fn try_next(&mut self) -> Option<HubItem> {
        let mut st = self.inner.lock();
        let closed = st.closed;
        let Some(sub) = st.subs.get_mut(&self.id) else {
            return Some(HubItem::End);
        };
        match sub.entries.pop_front() {
            Some(Entry::Params(p)) => Some(HubItem::Params(p)),
            Some(Entry::Skipped(frames)) => Some(HubItem::Skipped { frames }),
            Some(Entry::Frame(f, size)) => {
                sub.bytes = sub.bytes.saturating_sub(size);
                Some(HubItem::Frame(f))
            }
            None => closed.then_some(HubItem::End),
        }
    }

    /// Entries waiting in this subscriber's queue (always at most `queue_frames` + 2).
    #[must_use]
    pub fn queued(&self) -> usize {
        self.inner
            .lock()
            .subs
            .get(&self.id)
            .map_or(0, |s| s.entries.len())
    }

    /// Frames dropped for this subscriber since it joined (including ones not yet reported).
    #[must_use]
    pub fn skipped_total(&self) -> u64 {
        self.inner
            .lock()
            .subs
            .get(&self.id)
            .map_or(0, |s| s.skipped_total)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.inner.lock().subs.remove(&self.id);
    }
}
