//! [`ClipError`]: one variant per cause (ERR-6).

use crate::mp4box::Mp4BoxError;

/// Why a clip could not be planned or cut. Messages name the observed numbers only (ERR-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ClipError {
    /// No segment was given.
    #[error("no segments to cut a clip from")]
    NoSegments,
    /// `from` is not before `to`.
    #[error("empty range: from {from_ms} ms is not before to {to_ms} ms")]
    EmptyRange {
        /// Start of the range, UTC milliseconds.
        from_ms: i64,
        /// End of the range, UTC milliseconds.
        to_ms: i64,
    },
    /// The range is longer than `clip.max_span_secs`.
    #[error("range of {span_ms} ms is longer than clip.max_span_secs ({max_secs} s)")]
    SpanTooLong {
        /// The requested span, milliseconds.
        span_ms: u64,
        /// The cap, seconds.
        max_secs: u32,
    },
    /// No fragment overlaps the range (it lies in a gap or outside the recordings).
    #[error("no recorded fragment overlaps the range")]
    NoFragments,
    /// No overlapping fragment starts with a sync sample, so no clip can be decoded.
    #[error("no fragment in the range starts with a sync sample")]
    NoSyncStart,
    /// A `tfdt` is before the end of the fragment that precedes it in the same segment.
    #[error("segment {segment}: a fragment starts before the previous one ends")]
    TfdtBackwards {
        /// Index into the segments given.
        segment: usize,
    },
    /// An included segment's `started_at_ms` is not later than that of the included segment
    /// before it: the same segment listed twice, or segments out of time order.
    #[error("segment {segment} does not start after the segment before it in the clip")]
    OutOfOrder {
        /// Index into the segments given.
        segment: usize,
    },
    /// The clip would hold more fragments than `clip.max_fragments`.
    #[error("clip would hold more than clip.max_fragments ({max}) fragments")]
    TooManyFragments {
        /// The cap.
        max: u32,
    },
    /// The clip would be larger than `clip.max_bytes`.
    #[error("clip would be {bytes} bytes, above clip.max_bytes ({max})")]
    TooLarge {
        /// The size needed (at least the size reached when the cap was crossed), bytes.
        bytes: u64,
        /// The cap, bytes.
        max: u64,
    },
    /// The first included segment's timescale is not 90 000.
    #[error("timescale {timescale} is not 90000")]
    BadTimescale {
        /// The timescale found (`mdhd` or `mvhd`).
        timescale: u32,
    },
    /// A time or duration does not fit its field (the 32-bit `mvhd` duration or a UTC millisecond).
    #[error("a clip time or duration does not fit its field")]
    DurationTooLarge,
    /// The init segment cannot be patched.
    #[error("init segment is not patchable: {0}")]
    BadInit(Mp4BoxError),
    /// A plan step names a segment that was not supplied.
    #[error("plan names segment {segment}, which was not supplied")]
    MissingSegment {
        /// Index into the segments given.
        segment: usize,
    },
    /// The bytes no longer match the plan (a short read or a changed box).
    #[error("segment {segment} does not match the plan: {what}")]
    Changed {
        /// Index into the segments given.
        segment: usize,
        /// Which check failed.
        what: &'static str,
    },
}
