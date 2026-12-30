//! The hub: the producer handle, the subscriber handle and the subscription.

use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::Notify;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::{
    LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveLimits, LiveSource,
    LiveSubscription, Mode, Stream,
};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_core::video::Frame;
use wardenlens_mp4::LiveFragment as Mp4Fragment;

use crate::limits::Caps;
use crate::window::{JoinError, Joiner, State};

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
    /// The stream has B frames (sticky until the process restarts); retrying does not help.
    #[error("the stream contains b frames, which live video does not support")]
    BFrames,
    /// No epoch is running yet: there is no init segment to hand out (no keyframe with parameter sets was
    /// seen, or the last epoch ended and the next keyframe has not come).
    #[error("the stream has no init segment yet")]
    NotStarted,
}

/// A live fragment as the window holds it (ADR 0008 section 1 hub entry): one complete `moof` + `mdat`, shared
/// by every subscriber and never copied per subscriber.
#[derive(Debug)]
pub struct HubFragment {
    seq: u64,
    tfdt: u64,
    duration: u32,
    is_sync: bool,
    bytes: Bytes,
    au_offset: usize,
    at: MonoMs,
}

impl HubFragment {
    pub(crate) fn new(f: Mp4Fragment, at: MonoMs) -> Self {
        Self {
            seq: u64::from(f.sequence),
            tfdt: f.tfdt,
            duration: f.duration,
            is_sync: f.is_sync,
            au_offset: f.au_offset,
            // No copy: the writer's buffer becomes the shared `Bytes`.
            bytes: Bytes::from(f.bytes),
            at,
        }
    }

    /// The sequence number (`mfhd`) in the fragment's own space: the all-frames one, or the key view's.
    #[must_use]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// The media time in 90 kHz ticks of the epoch: 0 at the epoch's first keyframe, strictly increasing and
    /// counting through a loss (the clock is never reset within an epoch).
    #[must_use]
    pub const fn tfdt(&self) -> u64 {
        self.tfdt
    }

    /// The duration in 90 kHz ticks.
    #[must_use]
    pub const fn duration(&self) -> u32 {
        self.duration
    }

    /// Whether the fragment is a keyframe.
    #[must_use]
    pub const fn is_sync(&self) -> bool {
        self.is_sync
    }

    /// The complete fragment.
    #[must_use]
    pub const fn bytes(&self) -> &Bytes {
        &self.bytes
    }

    /// The bare AVCC access unit, zero-copy.
    #[must_use]
    pub fn au(&self) -> Bytes {
        self.bytes.slice(self.au_offset..)
    }

    /// The injected monotonic clock's reading when the hub accepted the frame this fragment was emitted for.
    #[must_use]
    pub const fn at(&self) -> MonoMs {
        self.at
    }

    fn to_core(&self) -> LiveFragment {
        LiveFragment::new(
            self.seq,
            self.tfdt,
            self.duration,
            self.is_sync,
            self.bytes.clone(),
        )
    }
}

/// What a subscriber reads, in order.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum HubItem {
    /// A fragment. A loss shows as no hole: the fragment before it spans the gap (ADR 0008 section 1).
    Fragment(Arc<HubFragment>),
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
            in_process: false,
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

    /// Bytes charged against the window cap (fragments, key views, the held frame and the parameter sets).
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.inner.lock().used_bytes()
    }

    /// Fragments retained in the all-frames window.
    #[must_use]
    pub fn retained_entries(&self) -> usize {
        self.inner.lock().retained_entries()
    }

    /// Key views retained.
    #[must_use]
    pub fn retained_views(&self) -> usize {
        self.inner.lock().retained_views()
    }

    /// How many epochs have ended.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.inner.lock().epoch()
    }

    /// A new all-frames subscriber; see [`HubHandle::subscribe`].
    ///
    /// # Errors
    /// As [`HubHandle::subscribe`].
    pub fn subscribe(&self) -> Result<Subscription, HubError> {
        self.handle().subscribe()
    }

    /// A new subscriber in `mode`; see [`HubHandle::subscribe_mode`].
    ///
    /// # Errors
    /// As [`HubHandle::subscribe`].
    pub fn subscribe_mode(&self, mode: Mode) -> Result<Subscription, HubError> {
        self.handle().subscribe_mode(mode)
    }
}

/// The subscriber-side handle of a hub. Cloning is cheap. It never keeps the hub open.
pub struct HubHandle<C> {
    inner: Arc<Inner>,
    clock: Arc<C>,
    in_process: bool,
}

impl<C> Clone for HubHandle<C> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            clock: Arc::clone(&self.clock),
            in_process: self.in_process,
        }
    }
}

impl<C: MonotonicClock> HubHandle<C> {
    /// A handle for a subscriber that is part of the service, not a viewer (ADR 0017 section 1). Its subscriptions
    /// neither count for `live.max_streams` nor are refused by it, so its user must bound them.
    #[must_use]
    pub fn in_process(&self) -> Self {
        Self {
            in_process: true,
            ..self.clone()
        }
    }

    /// A new all-frames subscriber: see [`HubHandle::subscribe_mode`].
    ///
    /// # Errors
    /// As [`HubHandle::subscribe_mode`].
    pub fn subscribe(&self) -> Result<Subscription, HubError> {
        self.subscribe_mode(Mode::All)
    }

    /// A new subscriber. It carries the init segment of the running epoch and starts at the current GOP's
    /// keyframe (the join burst, read entry by entry through its cursor), then follows live; with no keyframe
    /// retained it waits for the next one. A `Keyframes` subscriber starts at the latest key view.
    ///
    /// # Errors
    /// [`HubError::TooManySubscribers`] at `live.max_streams`, [`HubError::Closed`] after close,
    /// [`HubError::BFrames`] once a B slice was seen, [`HubError::NotStarted`] while no epoch runs (no init
    /// segment); the [`LiveSource`] implementation waits for that one instead.
    pub fn subscribe_mode(&self, mode: Mode) -> Result<Subscription, HubError> {
        let now = self.clock.now();
        let mut st = self.inner.lock();
        let joiner = Joiner {
            keyframes: matches!(mode, Mode::Keyframes),
            in_process: self.in_process,
        };
        match st.join(now, &self.inner.caps, joiner) {
            Ok(j) => Ok(Subscription {
                inner: Arc::clone(&self.inner),
                id: j.id,
                notify: j.notify,
                init: j.init,
            }),
            Err(JoinError::Full(max)) => Err(HubError::TooManySubscribers { max }),
            Err(JoinError::Closed) => Err(HubError::Closed),
            Err(JoinError::BFrames) => Err(HubError::BFrames),
            Err(JoinError::NotStarted) => Err(HubError::NotStarted),
        }
    }

    /// Runs the timer rules now: a source silent for more than `live.source_stall_secs` ends the epoch
    /// (`SourceLost`), a joiner that has not drained its burst within `live.join_burst_secs` and a reader
    /// whose trail stayed over its threshold for `live.lag_persist_secs` end `Lagged`. The same rules run on
    /// every publish; [`run_ticks`] calls this for a source that went quiet. Cheap.
    pub fn tick(&self) {
        let now = self.clock.now();
        self.inner.lock().tick(now, &self.inner.caps);
    }

    /// The reason the hub was closed with, or `None` while it is open.
    #[must_use]
    pub fn closed_reason(&self) -> Option<LiveEndReason> {
        self.inner.lock().closed
    }

    /// The camera this hub serves.
    #[must_use]
    pub fn camera(&self) -> &CameraId {
        &self.inner.camera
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

/// How often [`run_ticks`] runs the timer rules (ADR 0008 section 1: at most every second).
pub const TICK_INTERVAL: Duration = Duration::from_secs(1);

/// Calls [`HubHandle::tick`] every [`TICK_INTERVAL`] until the hub is closed, so that `SourceLost`, the join
/// burst bound and the lag persistence fire for a source that stopped publishing (a publish runs the same
/// rules, a quiet source does not). Spawn it next to the producer task. The rules read the hub's injected
/// monotonic clock, not this interval: the interval only decides how often they are looked at.
pub async fn run_ticks<C: MonotonicClock>(handle: HubHandle<C>) {
    let mut every = tokio::time::interval(TICK_INTERVAL);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        if handle.closed_reason().is_some() {
            return;
        }
        handle.tick();
    }
}

impl<C: MonotonicClock + Send + Sync + 'static> LiveSource for HubHandle<C> {
    type Subscription = Subscription;

    /// Joins this hub. A camera or stream that is not this hub's is refused; with no init segment yet it
    /// **waits** for the first keyframe (cancel-safe: the api wraps it in `live.sub_start_secs`), and it is
    /// refused at once when the hub is closed or has B frames.
    async fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> Result<Subscription, LiveError> {
        if camera != self.camera() {
            return Err(LiveError::NoSuchCamera);
        }
        if !matches!(
            (stream, self.inner.role),
            (Stream::Main, StreamRole::Main) | (Stream::Sub, StreamRole::Sub)
        ) {
            return Err(LiveError::NoSuchStream);
        }
        loop {
            let mut waiting = pin!(self.inner.lock().init_notify.clone().notified_owned());
            waiting.as_mut().enable();
            match self.subscribe_mode(mode) {
                Ok(s) => return Ok(s),
                Err(HubError::NotStarted) => waiting.await,
                Err(HubError::BFrames) => return Err(LiveError::BFramesUnsupported),
                Err(HubError::Closed) => {
                    return Err(match self.closed_reason() {
                        Some(LiveEndReason::Shutdown) => LiveError::ShuttingDown,
                        _ => LiveError::SourceUnavailable,
                    });
                }
                // The per-hub bound is the api's `429`/`503` business; to a joiner it is "try later".
                Err(HubError::TooManySubscribers { .. }) => {
                    return Err(LiveError::SourceUnavailable);
                }
            }
        }
    }
}

/// One subscriber's cursor into the shared window. Dropping it frees its slot.
pub struct Subscription {
    inner: Arc<Inner>,
    id: u64,
    notify: Arc<Notify>,
    init: Arc<LiveInit>,
}

impl Subscription {
    /// The init segment and codec description of the epoch this subscription follows.
    #[must_use]
    pub fn init(&self) -> &LiveInit {
        &self.init
    }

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
}

impl LiveSubscription for Subscription {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    async fn next(&mut self) -> LiveItem {
        match Subscription::next(self).await {
            HubItem::Fragment(f) => LiveItem::Fragment(f.to_core()),
            HubItem::End(r) => LiveItem::End(r),
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.inner.lock().leave(self.id);
    }
}
