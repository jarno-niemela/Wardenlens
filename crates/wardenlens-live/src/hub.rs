//! The hub: the producer handle, the subscriber handle and the subscription.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::{LiveEndReason, LiveLimits};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_core::video::{Frame, H264Params};

use crate::limits::Caps;
use crate::window::{JoinError, State};

/// Why a subscription was refused. One variant per cause (ERR-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum HubError {
    /// The hub already has its maximum number of subscribers (`live.max_streams`).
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
///
/// The frame's `params` are always `None`: the hub stores the parameter sets once and hands them out as
/// [`HubItem::Params`].
#[derive(Debug)]
pub struct LiveFrame {
    seq: u64,
    at: MonoMs,
    dts: u64,
    frame: Frame,
}

impl LiveFrame {
    pub(crate) fn new(seq: u64, at: MonoMs, dts: u64, frame: Frame) -> Self {
        Self {
            seq,
            at,
            dts,
            frame,
        }
    }

    /// The media time in 90 kHz ticks of the epoch's `MediaClock`: 0 at the epoch's first frame, strictly
    /// increasing, and it keeps counting through a loss (the clock is never reset within an epoch).
    #[must_use]
    pub const fn dts(&self) -> u64 {
        self.dts
    }

    /// The hub sequence number: 1 for the first published frame, then 1 more per frame (also for frames the
    /// hub dropped, so a gap in `seq` is visible).
    #[must_use]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// The injected monotonic clock's reading when the hub accepted the frame.
    #[must_use]
    pub const fn at(&self) -> MonoMs {
        self.at
    }

    /// The frame (without its parameter sets).
    #[must_use]
    pub const fn frame(&self) -> &Frame {
        &self.frame
    }
}

/// What a subscriber reads, in order.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum HubItem {
    /// The SPS/PPS of the epoch, delivered once before its first frame.
    Params(Arc<H264Params>),
    /// `frames` frames the hub dropped (a loss) lie between the previous frame and the next one; the next
    /// frame is a keyframe. Also reported at close for frames dropped after the last delivered one.
    Skipped {
        /// How many frames were dropped.
        frames: u64,
    },
    /// A frame.
    Frame(Arc<LiveFrame>),
    /// The subscription ended. Every later call returns this again.
    End(LiveEndReason),
}

struct Inner {
    camera: CameraId,
    role: StreamRole,
    limits: LiveLimits,
    caps: Caps,
    state: Mutex<State>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A poisoned lock only means another thread panicked in a short, allocation-only section; the state
        // is plain data and still consistent enough to serve (ERR-1: never propagate a panic).
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Shared by every producer handle; closes the hub when the last one drops (the source is gone). Subscriber
/// handles and subscriptions do not hold it.
struct CloseOnDrop(Arc<Inner>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.lock().close(LiveEndReason::SourceLost);
    }
}

/// The producer handle of one camera stream. Cloning gives another producer handle. **Dropping the last
/// producer handle closes the hub** (`SourceLost`); [`HubHandle`]s do not keep it open.
pub struct LiveHub<C> {
    inner: Arc<Inner>,
    clock: Arc<C>,
    producers: Arc<CloseOnDrop>,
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
            caps: Caps::new(&limits),
            state: Mutex::new(State::new()),
        });
        Self {
            producers: Arc::new(CloseOnDrop(Arc::clone(&inner))),
            inner,
            clock: Arc::new(clock),
        }
    }

    /// The subscriber-side handle: it can subscribe and read counters but does not keep the hub open, so a
    /// server may hold it while the source task owns the producer.
    #[must_use]
    pub fn handle(&self) -> HubHandle<C> {
        HubHandle {
            inner: Arc::clone(&self.inner),
            clock: Arc::clone(&self.clock),
        }
    }

    /// Offers one frame. Never waits and never fails (see the crate documentation for what the window does
    /// with it). A frame published after [`LiveHub::close`] is ignored.
    pub fn publish(&self, frame: Frame) {
        // Read outside the lock: the clock is caller-supplied code and must not run under the hub mutex.
        let read = self.clock.now();
        let mut st = self.inner.lock();
        // With several handles a later `seq` can have read an earlier time: clamp, so the stamp never goes
        // backwards along `seq`.
        let at = st.clamp_stamp(read);
        st.publish(frame, at, &self.inner.caps);
    }

    /// Runs the timer rules (source stall, join burst, lag persistence) now; see [`HubHandle::tick`].
    pub fn tick(&self) {
        self.handle().tick();
    }

    /// Ends every subscription once it has drained the window (`Shutdown`), and refuses new ones.
    pub fn close(&self) {
        self.inner.lock().close(LiveEndReason::Shutdown);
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

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> LiveLimits {
        self.inner.limits
    }

    /// How many frames were published so far (dropped ones included).
    #[must_use]
    pub fn published(&self) -> u64 {
        self.inner.lock().seq
    }

    /// How many subscriptions are open.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().subscriber_count()
    }

    /// Bytes charged against the window cap (frames and the parameter sets).
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.inner.lock().used_bytes()
    }

    /// Frames retained in the window.
    #[must_use]
    pub fn retained_entries(&self) -> usize {
        self.inner.lock().retained_entries()
    }

    /// How many epochs have ended.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.inner.lock().epoch()
    }

    /// A new subscriber; see [`HubHandle::subscribe`].
    ///
    /// # Errors
    /// [`HubError::TooManySubscribers`] at the cap, [`HubError::Closed`] after close.
    pub fn subscribe(&self) -> Result<Subscription, HubError> {
        self.handle().subscribe()
    }
}

/// The subscriber-side handle of a hub. Cloning is cheap. It never keeps the hub open.
pub struct HubHandle<C> {
    inner: Arc<Inner>,
    clock: Arc<C>,
}

impl<C> Clone for HubHandle<C> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            clock: Arc::clone(&self.clock),
        }
    }
}

impl<C: MonotonicClock> HubHandle<C> {
    /// A new subscriber. It starts at the current GOP's keyframe (the join burst, read entry by entry
    /// through its cursor), then follows live; with no keyframe retained it waits for the next one.
    ///
    /// # Errors
    /// [`HubError::TooManySubscribers`] at `live.max_streams`, [`HubError::Closed`] after close.
    pub fn subscribe(&self) -> Result<Subscription, HubError> {
        let now = self.clock.now();
        let mut st = self.inner.lock();
        match st.join(now, &self.inner.caps) {
            Ok((id, notify)) => Ok(Subscription {
                inner: Arc::clone(&self.inner),
                id,
                notify,
            }),
            Err(JoinError::Full(max)) => Err(HubError::TooManySubscribers { max }),
            Err(JoinError::Closed) => Err(HubError::Closed),
        }
    }

    /// Runs the timer rules now: a source silent for more than `live.source_stall_secs` ends the epoch
    /// (`SourceLost`), a joiner that has not drained its burst within `live.join_burst_secs` and a reader
    /// whose trail stayed over its threshold for `live.lag_persist_secs` end `Lagged`. The same rules run on
    /// every publish; a periodic caller covers a source that went quiet. Cheap.
    pub fn tick(&self) {
        let now = self.clock.now();
        self.inner.lock().tick(now, &self.inner.caps);
    }

    /// The limits in force.
    #[must_use]
    pub fn limits(&self) -> LiveLimits {
        self.inner.limits
    }

    /// How many subscriptions are open.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        self.inner.lock().subscriber_count()
    }
}

/// One subscriber's cursor into the shared window. Dropping it frees its slot.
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
        self.inner.lock().read(self.id)
    }

    /// Frames reported to this subscriber as [`HubItem::Skipped`] so far.
    #[must_use]
    pub fn skipped_total(&self) -> u64 {
        self.inner.lock().skipped_total(self.id)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.inner.lock().leave(self.id);
    }
}
