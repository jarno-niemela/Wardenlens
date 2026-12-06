//! The pixel comparison of a screenshot with its baseline (ADR 0011 section 6): same size, then every
//! channel of every pixel within [`CHANNEL_TOLERANCE`], at most [`MAX_BAD_PIXELS`] pixels outside it. The
//! tolerance is per channel and the bad-pixel budget is a count, deliberately **not** a percentage: a
//! percentage would let a small real regression (a missing icon) pass.

use crate::png::Image;

/// The largest difference of one channel (R, G, B or A, of 255) that still matches. It absorbs a Chrome
/// patch release's rounding; the spread measured on the reference host is 0 (ADR 0011 M2).
pub const CHANNEL_TOLERANCE: u8 = 2;

/// How many pixels may fail the tolerance before the comparison fails: none.
pub const MAX_BAD_PIXELS: u64 = 0;

/// The pixels that did not match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Mismatch {
    /// How many pixels are outside the tolerance.
    pub count: u64,
    /// The bounding box of those pixels, inclusive: `(left, top, right, bottom)`.
    pub bounds: (u32, u32, u32, u32),
}

/// The outcome of [`compare`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Verdict {
    /// Same size and within the tolerance.
    Match,
    /// The dimensions differ; no pixel was compared.
    SizeDiffers {
        /// The baseline's `(width, height)`.
        baseline: (u32, u32),
        /// The screenshot's `(width, height)`.
        actual: (u32, u32),
    },
    /// More than [`MAX_BAD_PIXELS`] pixels differ by more than [`CHANNEL_TOLERANCE`].
    Mismatch(Mismatch),
}

/// Whether two pixels match: every channel differs by at most [`CHANNEL_TOLERANCE`].
fn matches(a: &[u8], b: &[u8]) -> bool {
    a.iter()
        .zip(b)
        .all(|(x, y)| x.abs_diff(*y) <= CHANNEL_TOLERANCE)
}

/// The pixels where `baseline` and `actual` do not match, as `(x, y)`. The two must have the same size (the
/// callers check); of a pair that differs in size only the rows both have are walked.
fn bad_pixels<'a>(baseline: &'a Image, actual: &'a Image) -> impl Iterator<Item = (u32, u32)> + 'a {
    // An `Image` is never zero wide; the floor keeps `chunks_exact` from ever seeing a zero.
    let row_len = usize::try_from(baseline.width())
        .unwrap_or(usize::MAX)
        .saturating_mul(4)
        .max(4);
    baseline
        .rgba()
        .chunks_exact(row_len)
        .zip(actual.rgba().chunks_exact(row_len))
        .enumerate()
        .flat_map(|(y, (row_a, row_b))| {
            let y = u32::try_from(y).unwrap_or(u32::MAX);
            row_a
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row_b.as_chunks::<4>().0)
                .enumerate()
                .filter(|(_, (a, b))| !matches(*a, *b))
                .map(move |(x, _)| (u32::try_from(x).unwrap_or(u32::MAX), y))
        })
}

/// Compares `actual` with `baseline`.
#[must_use]
pub fn compare(baseline: &Image, actual: &Image) -> Verdict {
    let (bs, acts) = (
        (baseline.width(), baseline.height()),
        (actual.width(), actual.height()),
    );
    if bs != acts {
        return Verdict::SizeDiffers {
            baseline: bs,
            actual: acts,
        };
    }
    let mut count: u64 = 0;
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for (x, y) in bad_pixels(baseline, actual) {
        count = count.saturating_add(1);
        bounds = Some(match bounds {
            None => (x, y, x, y),
            Some((l, t, r, b)) => (l.min(x), t.min(y), r.max(x), b.max(y)),
        });
    }
    match bounds {
        Some(bounds) if count > MAX_BAD_PIXELS => Verdict::Mismatch(Mismatch { count, bounds }),
        _ => Verdict::Match,
    }
}

/// The picture written next to a failure: `actual` dimmed to a quarter, with every mismatched pixel solid
/// red. `None` when the sizes differ (there is nothing to overlay).
#[must_use]
pub fn diff_image(baseline: &Image, actual: &Image) -> Option<Image> {
    if (baseline.width(), baseline.height()) != (actual.width(), actual.height()) {
        return None;
    }
    let mut rgba: Vec<u8> = actual
        .rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let mut out = [0_u8; 4];
            for (o, c) in out.iter_mut().zip(p).take(3) {
                *o = c / 4;
            }
            out[3] = 0xFF;
            out
        })
        .collect();
    let width = usize::try_from(actual.width()).ok()?;
    for (x, y) in bad_pixels(baseline, actual) {
        let index = usize::try_from(y)
            .ok()?
            .checked_mul(width)?
            .checked_add(usize::try_from(x).ok()?)?
            .checked_mul(4)?;
        rgba.get_mut(index..index.checked_add(4)?)?
            .copy_from_slice(&[0xFF, 0, 0, 0xFF]);
    }
    Image::new(actual.width(), actual.height(), rgba).ok()
}

#[cfg(test)]
#[path = "compare_tests.rs"]
mod tests;
