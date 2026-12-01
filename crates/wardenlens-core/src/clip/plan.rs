//! [`plan_clip`]: choose the fragments of a clip and size the output, from table headers alone.

use super::CLIP_TIMESCALE;
use super::error::ClipError;
use crate::live::ClipLimits;
use crate::mp4box::{FragmentEntry, FragmentTable};

/// Most segments that contribute to one clip (ADR 0008 section 10).
pub const MAX_CLIP_SEGMENTS: usize = 32;

/// How far (ms) a segment's `started_at_ms` may lie before the end of the previous segment's
/// media and still count as contiguous with it. A start is the wall-clock arrival of a first
/// frame and an end is camera-clock ticks, so jitter, clock drift and small clock steps make a
/// contiguous next segment start slightly early. A larger step ends the clip
/// ([`Truncation::ClockStep`]) instead of splicing media from before the range.
pub const MAX_SEGMENT_OVERLAP_MS: i64 = 5_000;

/// One segment: its fragment table and the wall-clock time of its first sample.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentFragments {
    /// UTC milliseconds at which the segment's first fragment starts (`UnixMs`).
    pub started_at_ms: i64,
    /// The segment's fragments, from [`fragment_table`](crate::mp4box::fragment_table).
    pub table: FragmentTable,
}

/// The requested range, half-open: `from_ms <= t < to_ms`, UTC milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipRange {
    /// Start of the range.
    pub from_ms: i64,
    /// End of the range (exclusive).
    pub to_ms: i64,
}

/// Why a clip is shorter than asked (ADR 0008 section 10, `Wardenlens-Clip-Truncated`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Truncation {
    /// A later segment's `avcC` or timescale differs; the clip ends before it.
    CodecChange,
    /// The clip ends at the [`MAX_CLIP_SEGMENTS`]th segment.
    MaxSegments,
    /// A later segment starts more than [`MAX_SEGMENT_OVERLAP_MS`] before the end of the previous
    /// segment's media (the host clock stepped back); the clip ends before it.
    ClockStep,
}

/// The init segment to emit: bytes `0..init_len` of segment `segment`, with its durations patched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderStep {
    /// Index into the segments given.
    pub segment: usize,
    /// Length of the init segment.
    pub init_len: u64,
    /// The clip's total duration in 90 kHz ticks, for [`patch_init_duration`](super::patch_init_duration).
    pub total_ticks: u64,
}

/// One fragment to copy, with its renumbering and the table entry the executor re-verifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyStep {
    /// Index into the segments given.
    pub segment: usize,
    /// The fragment as the table recorded it (offset, lengths, `tfdt`, patch offsets): `expect`.
    pub entry: FragmentEntry,
    /// The new `mfhd` sequence number, counting 1, 2, ... over the clip.
    pub new_mfhd_seq: u32,
    /// The new `tfdt`: the end of the previous fragment of the clip (0 for the first).
    pub new_tfdt: u64,
}

/// One `Wardenlens-Clip-Segment-Map` entry: where an included segment's first fragment sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentMapEntry {
    /// Rebased clip time of the segment's first included fragment, milliseconds, rounded down.
    pub media_offset_ms: u64,
    /// Wall time of that fragment's start, UTC milliseconds, rounded down.
    pub wall_ms: i64,
}

/// What to emit: an init segment, then fragments. Sized before any byte is produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipPlan {
    pub(super) header: HeaderStep,
    pub(super) copies: Vec<CopyStep>,
    pub(super) output_len: u64,
    pub(super) start_ms: i64,
    pub(super) end_ms: i64,
    pub(super) segment_map: Vec<SegmentMapEntry>,
    pub(super) truncated: Option<Truncation>,
}

impl ClipPlan {
    /// The init segment step.
    #[must_use]
    pub const fn header(&self) -> &HeaderStep {
        &self.header
    }

    /// The fragments, in output order (at least one).
    #[must_use]
    pub fn copies(&self) -> &[CopyStep] {
        &self.copies
    }

    /// Exact size of the output: the init segment plus every fragment. At most `clip.max_bytes`.
    #[must_use]
    pub const fn output_len(&self) -> u64 {
        self.output_len
    }

    /// Wall time of the first included fragment's start (`Wardenlens-Clip-Start-Ms`). Never after
    /// [`end_ms`](Self::end_ms).
    #[must_use]
    pub const fn start_ms(&self) -> i64 {
        self.start_ms
    }

    /// Wall time of the last included fragment's end, rounded up (`Wardenlens-Clip-End-Ms`), with
    /// every segment placed at its effective start (see the module documentation), so it is never
    /// before [`start_ms`](Self::start_ms).
    #[must_use]
    pub const fn end_ms(&self) -> i64 {
        self.end_ms
    }

    /// One entry per included segment (`Wardenlens-Clip-Segment-Map`). `wall_ms` is the effective
    /// wall start of the segment's first included fragment: an abutting segment is listed at the
    /// end of the previous one, not at its own `started_at_ms`. Both fields are non-decreasing.
    #[must_use]
    pub fn segment_map(&self) -> &[SegmentMapEntry] {
        &self.segment_map
    }

    /// Why the clip ends before the range does, if it does.
    #[must_use]
    pub const fn truncated(&self) -> Option<Truncation> {
        self.truncated
    }
}

/// Wall time of a point `ticks` into a segment: `started_at_ms + ticks * 1000 / timescale`,
/// rounded down, or up when `round_up`. A pure helper over a raw `i64` (ADR 0008 section 11).
///
/// # Errors
/// [`ClipError::BadTimescale`] for a zero timescale; [`ClipError::DurationTooLarge`] when the
/// result is outside `0..=i64::MAX`. Never wraps or panics.
pub fn fragment_wall_ms(
    started_at_ms: i64,
    ticks: u64,
    timescale: u32,
    round_up: bool,
) -> Result<i64, ClipError> {
    if timescale == 0 {
        return Err(ClipError::BadTimescale { timescale });
    }
    // ticks < 2^64, so ticks * 1000 < 2^74 fits.
    let scaled = u128::from(ticks)
        .checked_mul(1000)
        .ok_or(ClipError::DurationTooLarge)?;
    let scale = u128::from(timescale);
    let ms = if round_up {
        scaled.div_ceil(scale)
    } else {
        scaled
            .checked_div(scale)
            .ok_or(ClipError::BadTimescale { timescale })?
    };
    let ms = i128::try_from(ms).map_err(|_| ClipError::DurationTooLarge)?;
    let wall = i128::from(started_at_ms)
        .checked_add(ms)
        .ok_or(ClipError::DurationTooLarge)?;
    if wall < 0 {
        return Err(ClipError::DurationTooLarge);
    }
    i64::try_from(wall).map_err(|_| ClipError::DurationTooLarge)
}

/// Choose the fragments of a clip over `segments` for `range`. The caller must pass the segments in
/// `started_at_ms` order (the index listing order).
///
/// Reads no bytes: every decision and every cap comes from the tables. A clip over
/// `clip.max_bytes` or `clip.max_fragments` is refused here, before the caller allocates anything;
/// a span over `clip.max_span_secs` is refused, never truncated. See the module documentation for
/// the selection, truncation and rebase rules.
///
/// # Errors
/// [`ClipError::NoSegments`], [`ClipError::EmptyRange`], [`ClipError::SpanTooLong`],
/// [`ClipError::NoFragments`], [`ClipError::NoSyncStart`], [`ClipError::TfdtBackwards`],
/// [`ClipError::OutOfOrder`] (an included segment does not start after the previous one),
/// [`ClipError::TooManyFragments`], [`ClipError::TooLarge`],
/// [`ClipError::BadTimescale`] and [`ClipError::DurationTooLarge`].
pub fn plan_clip(
    segments: &[SegmentFragments],
    range: ClipRange,
    limits: &ClipLimits,
) -> Result<ClipPlan, ClipError> {
    if segments.is_empty() {
        return Err(ClipError::NoSegments);
    }
    if range.from_ms >= range.to_ms {
        return Err(ClipError::EmptyRange {
            from_ms: range.from_ms,
            to_ms: range.to_ms,
        });
    }
    let span = i128::from(range.to_ms)
        .checked_sub(i128::from(range.from_ms))
        .and_then(|s| u64::try_from(s).ok())
        .ok_or(ClipError::DurationTooLarge)?;
    let max_span_ms = u64::from(limits.max_span_secs()).saturating_mul(1000);
    if span > max_span_ms {
        return Err(ClipError::SpanTooLong {
            span_ms: span,
            max_secs: limits.max_span_secs(),
        });
    }
    let mut b = Builder {
        range,
        limits,
        config: None,
        included: 0,
        saw_overlap: false,
        header: None,
        copies: Vec::new(),
        bytes: 0,
        next_tfdt: 0,
        start_ms: 0,
        end_ms: 0,
        last_segment_start_ms: None,
        segment_map: Vec::new(),
        truncated: None,
    };
    for (index, seg) in segments.iter().enumerate() {
        if b.segment(index, seg)?.is_break() {
            break;
        }
    }
    b.finish()
}

struct Builder<'a> {
    range: ClipRange,
    limits: &'a ClipLimits,
    /// `avcC` and timescale of the first included segment.
    config: Option<(&'a [u8], u32)>,
    included: usize,
    saw_overlap: bool,
    header: Option<HeaderStep>,
    copies: Vec<CopyStep>,
    bytes: u64,
    next_tfdt: u64,
    start_ms: i64,
    end_ms: i64,
    /// `started_at_ms` of the last included segment. Segment starts are wall-clock arrivals; media
    /// ends are camera-clock ticks, so the two are never compared (jitter and clock drift make a
    /// contiguous next segment start a few ms before the computed end of the previous one).
    last_segment_start_ms: Option<i64>,
    segment_map: Vec<SegmentMapEntry>,
    truncated: Option<Truncation>,
}

enum Flow {
    Continue,
    Stop,
}

impl Flow {
    const fn is_break(&self) -> bool {
        matches!(self, Self::Stop)
    }
}

impl<'a> Builder<'a> {
    fn segment(&mut self, index: usize, seg: &'a SegmentFragments) -> Result<Flow, ClipError> {
        let table = &seg.table;
        let Some(first) = table.fragments.first() else {
            return Ok(Flow::Continue);
        };
        if let Some((avcc, timescale)) = self.config
            && (avcc != table.avcc.as_slice() || timescale != table.timescale)
        {
            // The clip ends here; it is truncated only if this segment would have contributed.
            if seg.started_at_ms < self.range.to_ms {
                self.truncated = Some(Truncation::CodecChange);
            }
            return Ok(Flow::Stop);
        }
        let Some(wall_start) = self.effective_start(index, seg)? else {
            return Ok(Flow::Stop);
        };
        let mut prev_end: Option<u64> = None;
        let mut segment_included = false;
        for f in &table.fragments {
            if let Some(end) = prev_end
                && f.tfdt < end
            {
                return Err(ClipError::TfdtBackwards { segment: index });
            }
            prev_end = Some(
                f.tfdt
                    .checked_add(f.duration_ticks)
                    .ok_or(ClipError::DurationTooLarge)?,
            );
            let delta = f
                .tfdt
                .checked_sub(first.tfdt)
                .ok_or(ClipError::TfdtBackwards { segment: index })?;
            let end_delta = delta
                .checked_add(f.duration_ticks)
                .ok_or(ClipError::DurationTooLarge)?;
            let start_ms = fragment_wall_ms(wall_start, delta, table.timescale, false)?;
            if start_ms >= self.range.to_ms {
                return Ok(Flow::Stop);
            }
            let end_ms = fragment_wall_ms(wall_start, end_delta, table.timescale, true)?;
            if self.header.is_none() {
                if end_ms <= self.range.from_ms {
                    continue;
                }
                self.saw_overlap = true;
                if !f.first_sample_sync {
                    continue;
                }
                if table.timescale != CLIP_TIMESCALE {
                    return Err(ClipError::BadTimescale {
                        timescale: table.timescale,
                    });
                }
                self.config = Some((table.avcc.as_slice(), table.timescale));
                self.bytes = table.init_len;
                self.start_ms = start_ms;
                self.header = Some(HeaderStep {
                    segment: index,
                    init_len: table.init_len,
                    total_ticks: 0,
                });
            }
            if !segment_included {
                if !self.include_segment(seg, start_ms)? {
                    return Ok(Flow::Stop);
                }
                segment_included = true;
            }
            self.select(index, f, end_ms)?;
        }
        Ok(Flow::Continue)
    }

    /// The wall time at which `seg`'s first fragment is placed, or `None` if the clip ends before
    /// the segment. Before the clip starts it is the segment's own `started_at_ms`. Afterwards:
    /// - a start not later than the previous included segment's is [`ClipError::OutOfOrder`];
    /// - a start at or after the previous fragment's end keeps its gap;
    /// - a start up to [`MAX_SEGMENT_OVERLAP_MS`] before it abuts it (the previous end);
    /// - an earlier start ends the clip with [`Truncation::ClockStep`], reported when the clip had
    ///   not yet reached the end of the range.
    ///
    /// So the fragments of a clip never go back in wall time.
    fn effective_start(
        &mut self,
        index: usize,
        seg: &SegmentFragments,
    ) -> Result<Option<i64>, ClipError> {
        let start = seg.started_at_ms;
        if self.header.is_none() {
            return Ok(Some(start));
        }
        if self.last_segment_start_ms.is_some_and(|s| start <= s) {
            return Err(ClipError::OutOfOrder { segment: index });
        }
        let prev_end = self.end_ms;
        if start >= prev_end {
            Ok(Some(start))
        } else if start >= prev_end.saturating_sub(MAX_SEGMENT_OVERLAP_MS) {
            Ok(Some(prev_end))
        } else {
            if prev_end < self.range.to_ms {
                self.truncated = Some(Truncation::ClockStep);
            }
            Ok(None)
        }
    }

    /// Take segment `index` into the clip at its first selected fragment (wall start `start_ms`).
    /// Returns `false` when the clip ends instead because it would pass [`MAX_CLIP_SEGMENTS`].
    fn include_segment(
        &mut self,
        seg: &SegmentFragments,
        start_ms: i64,
    ) -> Result<bool, ClipError> {
        if self.included >= MAX_CLIP_SEGMENTS {
            self.truncated = Some(Truncation::MaxSegments);
            return Ok(false);
        }
        self.included = self.included.saturating_add(1);
        self.last_segment_start_ms = Some(seg.started_at_ms);
        self.segment_map.push(SegmentMapEntry {
            media_offset_ms: media_offset_ms(self.next_tfdt)?,
            wall_ms: start_ms,
        });
        Ok(true)
    }

    fn select(&mut self, segment: usize, f: &FragmentEntry, end_ms: i64) -> Result<(), ClipError> {
        let max_fragments = self.limits.max_fragments();
        let count = u64::try_from(self.copies.len()).unwrap_or(u64::MAX);
        if count >= u64::from(max_fragments) {
            return Err(ClipError::TooManyFragments { max: max_fragments });
        }
        let max_bytes = self.limits.max_bytes();
        let too_large = |bytes| ClipError::TooLarge {
            bytes,
            max: max_bytes,
        };
        // A length that overflows is certainly above the cap.
        let len = f.total_len().map_err(|_| too_large(u64::MAX))?;
        self.bytes = match self.bytes.checked_add(len) {
            Some(n) if n <= max_bytes => n,
            Some(n) => return Err(too_large(n)),
            None => return Err(too_large(u64::MAX)),
        };
        // Each fragment is re-based onto the end of the one before it, so the clip has no holes
        // and its duration is the sum of the fragments' durations.
        let new_tfdt = self.next_tfdt;
        let new_end = new_tfdt
            .checked_add(f.duration_ticks)
            .ok_or(ClipError::DurationTooLarge)?;
        if u32::try_from(new_end).is_err() {
            return Err(ClipError::DurationTooLarge);
        }
        // `count < max_fragments <= 100000`, so this cannot fail; the error says what it would mean.
        let seq = u32::try_from(self.copies.len())
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or(ClipError::TooManyFragments { max: max_fragments })?;
        self.copies.push(CopyStep {
            segment,
            entry: *f,
            new_mfhd_seq: seq,
            new_tfdt,
        });
        self.next_tfdt = new_end;
        self.end_ms = end_ms;
        Ok(())
    }

    fn finish(self) -> Result<ClipPlan, ClipError> {
        let Some(mut header) = self.header else {
            return Err(if self.saw_overlap {
                ClipError::NoSyncStart
            } else {
                ClipError::NoFragments
            });
        };
        header.total_ticks = self.next_tfdt;
        Ok(ClipPlan {
            header,
            copies: self.copies,
            output_len: self.bytes,
            start_ms: self.start_ms,
            end_ms: self.end_ms,
            segment_map: self.segment_map,
            truncated: self.truncated,
        })
    }
}

/// Clip time in whole milliseconds, rounded down.
fn media_offset_ms(ticks: u64) -> Result<u64, ClipError> {
    let ms = u128::from(ticks)
        .checked_mul(1000)
        .and_then(|n| n.checked_div(u128::from(CLIP_TIMESCALE)))
        .ok_or(ClipError::DurationTooLarge)?;
    u64::try_from(ms).map_err(|_| ClipError::DurationTooLarge)
}
