//! The documented caps of one hub (SEC-2). Every field is range-checked at construction.

/// Bytes charged per queued frame on top of its data: the queue slot, the `Frame` struct and the `Arc`
/// header (ADR 0008 section 1 uses the same conservative 256).
pub const FRAME_OVERHEAD_BYTES: usize = 256;

/// Longest SPS or PPS the hub will cache, the same bound the ingest crate enforces. A frame whose parameter
/// set is longer is still forwarded, but the hub keeps the previous parameters.
pub const MAX_PARAM_SET_BYTES: usize = 4096;

const MIB: usize = 1024 * 1024;

/// Caps for one hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveLimits {
    max_subscribers: usize,
    queue_frames: usize,
    queue_bytes: usize,
}

/// Why a [`LiveLimits`] was refused. One variant per cause (ERR-6); each names the offending value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LimitsError {
    /// `max_subscribers` is outside 1..=64 (ADR 0008 section 7: `live.max_streams` is 1-64).
    #[error("max_subscribers {0} is outside 1..=64")]
    Subscribers(usize),
    /// `queue_frames` is outside 4..=4096.
    #[error("queue_frames {0} is outside 4..=4096")]
    QueueFrames(usize),
    /// `queue_bytes` is outside 18 MiB..=128 MiB (ADR 0008 section 1: `live.window_bytes` is 18-128 MiB).
    #[error("queue_bytes {0} is outside 18 MiB..=128 MiB")]
    QueueBytes(usize),
}

impl LiveLimits {
    /// Most subscribers one hub accepts (ADR 0008 section 7: `live.max_streams` is 1-64).
    pub const MAX_SUBSCRIBERS: usize = 64;
    /// Largest `queue_frames`.
    pub const MAX_QUEUE_FRAMES: usize = 4096;
    /// Smallest `queue_frames` (the GOP cache is half of it, and must hold a frame).
    pub const MIN_QUEUE_FRAMES: usize = 4;
    /// Smallest `queue_bytes`.
    ///
    /// ADR 0008 section 1 gives `live.window_bytes` the range 18-128 MiB: at least two maximum samples plus
    /// 1 MiB, rounded up to 18 MiB, so one maximum keyframe always fits. The same floor applies here, so
    /// a normal keyframe is never undeliverable.
    pub const MIN_QUEUE_BYTES: usize = 18 * MIB;
    /// Largest `queue_bytes` (ADR 0008 section 1).
    pub const MAX_QUEUE_BYTES: usize = 128 * MIB;

    /// Validated limits.
    ///
    /// `max_subscribers` caps concurrent subscriptions; `queue_frames` and `queue_bytes` cap one subscriber's
    /// queue (a frame is charged its length plus [`FRAME_OVERHEAD_BYTES`]). The cached GOP is capped at half
    /// of each, so a joiner is never seeded past its own queue. Frames are shared `Arc`s, so the memory of a
    /// hub is bounded by the largest queue plus one frame per subscriber, not by their sum.
    ///
    /// # Errors
    /// [`LimitsError`] naming the field and its value.
    pub fn new(
        max_subscribers: usize,
        queue_frames: usize,
        queue_bytes: usize,
    ) -> Result<Self, LimitsError> {
        if !(1..=Self::MAX_SUBSCRIBERS).contains(&max_subscribers) {
            return Err(LimitsError::Subscribers(max_subscribers));
        }
        if !(Self::MIN_QUEUE_FRAMES..=Self::MAX_QUEUE_FRAMES).contains(&queue_frames) {
            return Err(LimitsError::QueueFrames(queue_frames));
        }
        if !(Self::MIN_QUEUE_BYTES..=Self::MAX_QUEUE_BYTES).contains(&queue_bytes) {
            return Err(LimitsError::QueueBytes(queue_bytes));
        }
        Ok(Self {
            max_subscribers,
            queue_frames,
            queue_bytes,
        })
    }

    /// Most concurrent subscriptions.
    #[must_use]
    pub const fn max_subscribers(&self) -> usize {
        self.max_subscribers
    }

    /// Most queued entries per subscriber.
    #[must_use]
    pub const fn queue_frames(&self) -> usize {
        self.queue_frames
    }

    /// Most queued bytes per subscriber.
    #[must_use]
    pub const fn queue_bytes(&self) -> usize {
        self.queue_bytes
    }

    pub(crate) const fn gop_frames(&self) -> usize {
        self.queue_frames / 2
    }

    pub(crate) const fn gop_bytes(&self) -> usize {
        self.queue_bytes / 2
    }
}

impl Default for LiveLimits {
    /// 16 subscribers, 256 frames and 24 MiB each (ADR 0008's default window).
    fn default() -> Self {
        Self {
            max_subscribers: 16,
            queue_frames: 256,
            queue_bytes: 24 * MIB,
        }
    }
}
