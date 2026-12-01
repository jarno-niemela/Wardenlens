//! The pure clip cutter (ADR 0008 section 10): no I/O, no re-encoding.
//!
//! A clip is a run of whole fragments of one camera's recorded segments, concatenated, with the
//! `mfhd` sequence number renumbered and the `tfdt` re-based. Three steps, all pure:
//!
//! 1. [`core::mp4box::fragment_table`](crate::mp4box::fragment_table) lists each segment's
//!    fragments (the caller reads the file; reading is not here).
//! 2. [`plan_clip`] picks the fragments and returns a [`ClipPlan`], refusing an over-cap clip
//!    from the table headers alone, before any output is allocated.
//! 3. [`apply_plan`] copies the planned fragments out of the in-memory segment bytes, re-verifying
//!    each against the plan, and [`patch_init_duration`] writes the total duration into the init.
//!
//! # Selection
//!
//! The range is half-open, `[from_ms, to_ms)` in UTC milliseconds. A fragment spans
//! `[start, end)`, its start rounded down and its end rounded up (ADR 0008 section 10), and is a
//! candidate when it overlaps the range: `end > from` and `start < to`. So a `from` inside a
//! fragment starts at that fragment, a `from` in a gap starts at the first later fragment, a `to`
//! inside a fragment ends with it, a `to` in a gap ends with the last fragment before the gap, and
//! a `to` exactly on a fragment boundary does not include the next fragment. The first candidate
//! whose first sample is a sync sample starts the clip (earlier ones are skipped, in this
//! segment or the previous ones); if none is, [`ClipError::NoSyncStart`].
//!
//! # Truncation
//!
//! A segment whose `avcC` or timescale differs from the first included segment's ends the clip
//! there ([`Truncation::CodecChange`]); the clip never splices two codec configurations. At most
//! [`MAX_CLIP_SEGMENTS`] segments contribute ([`Truncation::MaxSegments`]). The route-level
//! truncations (`open_segment`, `max_secs`) are not decided here.
//!
//! # Rebase
//!
//! Each fragment is re-based onto the end of the fragment before it: `new_tfdt` is 0 for the first
//! fragment of the clip and `previous new_tfdt + previous duration` for every other, whatever the
//! source `tfdt` was. Fragments therefore abut with no overlap and no hole, and the total is the
//! sum of the fragments' durations. It must fit the 32-bit `mvhd` duration
//! ([`ClipError::DurationTooLarge`]).
//!
//! The rebase drops time that holds no media, and the wall-time headers do not follow it:
//! - A wall-clock gap between segments is not represented in the media timeline; the segment map
//!   carries it.
//! - A `tfdt` hole *inside* one source segment (only a foreign or adopted file has one; the
//!   recorder writes contiguous fragments) is dropped too, which shifts the media-to-wall mapping
//!   of every later fragment of that segment by the size of the hole.
//!
//! # Order
//!
//! Segments must be in time order. Each *included* segment's `started_at_ms` must be strictly
//! later than the previous included segment's, else [`ClipError::OutOfOrder`] (a segment listed
//! twice, or in reverse order). Within a segment the `tfdt` must not go backwards
//! ([`ClipError::TfdtBackwards`]). Wall-clock starts and media ends are **not** compared with each
//! other: a start is the arrival time of a first frame and an end is camera-clock ticks, so
//! jitter and clock drift make a contiguous next segment start a few milliseconds before the
//! computed end of the previous one. That overlap is accepted, and the re-base removes it.

mod apply;
mod error;
mod plan;

#[cfg(test)]
mod tests;

pub use apply::{apply_plan, patch_init_duration};
pub use error::ClipError;
pub use plan::{
    ClipPlan, ClipRange, CopyStep, HeaderStep, MAX_CLIP_SEGMENTS, SegmentFragments,
    SegmentMapEntry, Truncation, fragment_wall_ms, plan_clip,
};

/// The media timescale of a clip: 90 kHz, the RTP video clock (ADR 0005 section 3).
pub const CLIP_TIMESCALE: u32 = 90_000;
