//! [`apply_plan`] and [`patch_init_duration`]: produce the clip bytes from a plan, in memory.

use super::CLIP_TIMESCALE;
use super::error::ClipError;
use super::plan::{ClipPlan, CopyStep};
use crate::live::ClipLimits;
use crate::mp4box::{init_fields, parse_header};

/// Overwrite `mvhd.duration` and `mehd.fragment_duration` of an init segment with `ticks`.
///
/// The `mvhd` timescale must be 90 000 (the `mdhd` timescale of a clip) and `ticks` must fit the
/// 32-bit `mvhd` duration. A missing `mehd` is not an error (there is nothing to patch).
///
/// # Errors
/// [`ClipError::BadInit`] if the bytes are not a walkable init segment,
/// [`ClipError::BadTimescale`] for another timescale, [`ClipError::DurationTooLarge`] when `ticks`
/// is above `u32::MAX`. Nothing is written on an error.
pub fn patch_init_duration(init: &mut [u8], ticks: u64) -> Result<(), ClipError> {
    let fields = init_fields(init).map_err(ClipError::BadInit)?;
    if fields.mvhd_timescale != CLIP_TIMESCALE {
        return Err(ClipError::BadTimescale {
            timescale: fields.mvhd_timescale,
        });
    }
    // A clip's duration is a 32-bit `mvhd` field (ADR 0008 section 10).
    u32::try_from(ticks).map_err(|_| ClipError::DurationTooLarge)?;
    // `init_fields` has checked that both fields lie inside `init`, so neither write can fail
    // half-way (and a failure would still be typed).
    put_be(
        init,
        fields.mvhd_duration_offset,
        fields.mvhd_duration_wide,
        ticks,
    )?;
    if let Some((at, wide)) = fields.mehd_duration {
        put_be(init, at, wide, ticks)?;
    }
    Ok(())
}

/// Write `value` big-endian at `at`, 8 bytes when `wide`, else 4 (the value must fit).
fn put_be(bytes: &mut [u8], at: usize, wide: bool, value: u64) -> Result<(), ClipError> {
    let truncated = crate::mp4box::Mp4BoxError::TruncatedBox("init");
    if wide {
        let end = at.checked_add(8).ok_or(ClipError::DurationTooLarge)?;
        bytes
            .get_mut(at..end)
            .ok_or(ClipError::BadInit(truncated))?
            .copy_from_slice(&value.to_be_bytes());
    } else {
        let short = u32::try_from(value).map_err(|_| ClipError::DurationTooLarge)?;
        let end = at.checked_add(4).ok_or(ClipError::DurationTooLarge)?;
        bytes
            .get_mut(at..end)
            .ok_or(ClipError::BadInit(truncated))?
            .copy_from_slice(&short.to_be_bytes());
    }
    Ok(())
}

/// Cut the clip: the patched init segment, then each planned fragment with its `mfhd` sequence
/// number and `tfdt` rewritten. `segments[i]` is the full byte content of segment `i` as the plan
/// was made from (or at least every byte range the plan names).
///
/// The size is checked against `limits` from the plan **before** the output is allocated. Each
/// fragment is re-verified in the bytes given: the `moof` and `mdat` headers (fourcc and size)
/// and the `tfdt` must equal the plan's; a mismatch or a short slice is [`ClipError::Changed`],
/// never padded.
///
/// # Errors
/// [`ClipError::TooLarge`], [`ClipError::TooManyFragments`], [`ClipError::MissingSegment`],
/// [`ClipError::Changed`], plus the errors of [`patch_init_duration`].
pub fn apply_plan(
    plan: &ClipPlan,
    limits: &ClipLimits,
    segments: &[&[u8]],
) -> Result<Vec<u8>, ClipError> {
    if plan.output_len > limits.max_bytes() {
        return Err(ClipError::TooLarge {
            bytes: plan.output_len,
            max: limits.max_bytes(),
        });
    }
    let max_fragments = limits.max_fragments();
    if u64::try_from(plan.copies.len()).map_or(true, |n| n > u64::from(max_fragments)) {
        return Err(ClipError::TooManyFragments { max: max_fragments });
    }
    // The size passed the cap above, so it fits any usize the cap allows; if not, it is too large.
    let capacity = usize::try_from(plan.output_len).map_err(|_| ClipError::TooLarge {
        bytes: plan.output_len,
        max: limits.max_bytes(),
    })?;
    let mut out: Vec<u8> = Vec::with_capacity(capacity);
    let h = &plan.header;
    let init = take(segments, h.segment, 0, h.init_len, "init segment")?;
    out.extend_from_slice(init);
    patch_init_duration(&mut out, h.total_ticks)?;
    for step in &plan.copies {
        // A length that overflows is certainly above the cap.
        let total = step.entry.total_len().map_err(|_| ClipError::TooLarge {
            bytes: u64::MAX,
            max: limits.max_bytes(),
        })?;
        let frag = take(segments, step.segment, step.entry.offset, total, "fragment")?;
        let start = out.len();
        out.extend_from_slice(frag);
        let copy = out.get_mut(start..).ok_or(ClipError::Changed {
            segment: step.segment,
            what: "output",
        })?;
        rewrite_fragment(step, copy)?;
    }
    if u64::try_from(out.len()).ok() != Some(plan.output_len) {
        return Err(ClipError::Changed {
            segment: h.segment,
            what: "output length",
        });
    }
    Ok(out)
}

/// Verify one planned fragment in `frag` and rewrite its `mfhd` sequence number and `tfdt` in
/// place: the per-fragment step of [`apply_plan`], for a caller that streams the clip and holds one
/// fragment at a time. `frag` must be exactly the `moof` + `mdat` bytes the plan names (read from
/// `step.entry.offset`, `step.entry.total_len()` bytes).
///
/// The `moof` and `mdat` headers (fourcc and size) and the `tfdt` must equal the plan's, and the
/// rewrite offsets must lie inside the `moof`; anything else, or a slice of another length, is
/// [`ClipError::Changed`]. Nothing is written on a verification error.
///
/// # Errors
/// [`ClipError::Changed`], or [`ClipError::DurationTooLarge`] for a `tfdt` that does not fit its
/// field.
pub fn rewrite_fragment(step: &CopyStep, frag: &mut [u8]) -> Result<(), ClipError> {
    let e = &step.entry;
    let changed = |what| ClipError::Changed {
        segment: step.segment,
        what,
    };
    let total = e.total_len().map_err(|_| changed("fragment"))?;
    if u64::try_from(frag.len()).ok() != Some(total) {
        return Err(changed("fragment"));
    }
    verify_box(frag, 0, *b"moof", e.moof_len).ok_or_else(|| changed("moof header"))?;
    let moof_len = usize::try_from(e.moof_len).map_err(|_| changed("moof header"))?;
    verify_box(frag, moof_len, *b"mdat", e.mdat_len).ok_or_else(|| changed("mdat header"))?;
    let tfdt_at = usize::try_from(e.tfdt_offset).map_err(|_| changed("tfdt"))?;
    let seq_at = usize::try_from(e.seq_offset).map_err(|_| changed("mfhd"))?;
    if tfdt_at
        .checked_add(if e.tfdt_wide { 8 } else { 4 })
        .is_none_or(|n| n > moof_len)
        || seq_at.checked_add(4).is_none_or(|n| n > moof_len)
    {
        return Err(changed("patch offsets"));
    }
    if read_be(frag, tfdt_at, e.tfdt_wide) != Some(e.tfdt) {
        return Err(changed("tfdt"));
    }
    put_be(frag, seq_at, false, u64::from(step.new_mfhd_seq))?;
    put_be(frag, tfdt_at, e.tfdt_wide, step.new_tfdt)
}

/// `segments[index][offset..offset + len]`, or the reason it is not there.
fn take<'a>(
    segments: &[&'a [u8]],
    index: usize,
    offset: u64,
    len: u64,
    what: &'static str,
) -> Result<&'a [u8], ClipError> {
    let bytes = segments
        .get(index)
        .ok_or(ClipError::MissingSegment { segment: index })?;
    let short = ClipError::Changed {
        segment: index,
        what,
    };
    let start = usize::try_from(offset).map_err(|_| short)?;
    let end = usize::try_from(offset.checked_add(len).ok_or(short)?).map_err(|_| short)?;
    bytes.get(start..end).ok_or(short)
}

/// Whether a box with fourcc `fourcc` and size `size` starts at `at` of `bytes`.
fn verify_box(bytes: &[u8], at: usize, fourcc: [u8; 4], size: u64) -> Option<()> {
    let head = bytes.get(at..at.checked_add(8)?)?;
    let remaining = u64::try_from(bytes.len().checked_sub(at)?).ok()?;
    let h = parse_header(head, remaining).ok()?;
    (h.size() == size && h.fourcc() == fourcc).then_some(())
}

fn read_be(bytes: &[u8], at: usize, wide: bool) -> Option<u64> {
    if wide {
        let b: [u8; 8] = bytes.get(at..at.checked_add(8)?)?.try_into().ok()?;
        Some(u64::from_be_bytes(b))
    } else {
        let b: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(u64::from(u32::from_be_bytes(b)))
    }
}
