//! The census of the texture as a method (ADR 0019 section 2).

use core::fmt;

use super::background::learned;
use super::constants::{
    CENSUS_BAND, CENSUS_BAND_GROWTH, CENSUS_NEIGHBOURS, CENSUS_REACH, FRAME_WIDTH, PIXELS,
};
use super::grid::{CellSet, per_cell};
use super::method::{Method, Order};
use super::smooth::Smooth;

/// From a neighbour on one side to the one on the other side.
const SPAN: usize = 2 * CENSUS_REACH + 1;
/// Pixels of a line that have all their neighbours.
const INNER: usize = FRAME_WIDTH - 2 * CENSUS_REACH;

type Line<T> = [T; FRAME_WIDTH];

/// Compares the texture of each frame with that of the running average, and not
/// the brightness.
///
/// For each of 8 neighbours it looks whether that one is brighter, similar or
/// darker than the pixel. If the answer changed for 2 of them, the pixel moves.
/// What counts as similar grows with the brightness.
///
/// So a change of light is no movement if it is even or fades out across the
/// picture, as from a cloud or a lamp. The [`Average`](super::Average) marks the
/// second kind. Whoever stops stays marked for about 1 s to some seconds. That is
/// less than with the average if they stand out clearly, and can be more if not.
///
/// # What it takes for movement
///
/// * **Noise in a dark picture.** The band is narrow there. With 8 levels of noise
///   a still picture of 30 levels starts events; with 10 levels each frame is a
///   light step, so the warm-up never ends and nobody is watched. The average
///   stands about twice as much noise. This is raw noise, a codec takes some of it away.
/// * *The visible edge of a light,* as of a shadow, a window or a beam.
/// * *Light that takes the texture away:* a place that gets so dark that nothing
///   stands out in it any more, or that becomes white. At half the brightness
///   nothing happens yet, but a bright wall is white well before twice.
///
/// # What it misses
///
/// **Whoever hardly stands out from an even wall, at every
/// [`Sensitivity`](super::Sensitivity).** In an even coat on an even wall only the
/// outline has texture. There the brightness must change by more than 6 levels
/// and 4 % of the brightness, within 3 pixels:
///
/// * *A sharp outline:* somebody is missed up to 8 levels from a dark wall (60),
///   12 from a brighter one (160) and 14 from a white one (220). The average sees
///   them from 11 on, whatever the wall.
/// * *A soft outline,* as from a cheap lens, strong compression or something close
///   to the camera, needs more. If it takes 4 pixels, somebody 16 levels from a
///   wall of 160 is missed, and if it takes 8 pixels, somebody 28 levels from it.
/// * *Far away* the same person is seen later than with the average or not at all:
///   only a few cells have an outline.
///
/// # Cost
///
/// About 0.4 MB, all allocated when it is made, and about 0.8 ms per frame. The
/// average takes 0.27 ms on the same CPU. Both times are for a release build,
/// without the part that all methods share.
#[cfg_attr(test, derive(Clone))]
pub struct Census {
    /// The running average of the frames so far.
    pub(super) background: Box<[f32]>,
    /// Which pixels of the current frame move. Those at the border never do.
    pub(super) moves: Box<[bool]>,
}

/// Shows no levels: they are the picture of somebody's home.
impl fmt::Debug for Census {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Census").finish_non_exhaustive()
    }
}

impl Default for Census {
    fn default() -> Self {
        Self {
            background: vec![0.0; PIXELS].into_boxed_slice(),
            moves: vec![false; PIXELS].into_boxed_slice(),
        }
    }
}

impl Method for Census {
    fn step(&mut self, picture: &Smooth, order: Order) -> CellSet {
        if let Some(levels) = order.new_background(picture) {
            self.background.copy_from_slice(levels);
        }
        let now = picture.levels();
        compare(now, &self.background, &mut self.moves);
        for (average, now) in self.background.iter_mut().zip(now) {
            *average = learned(*average, now - *average, order.rate());
        }
        CellSet::active(&per_cell(&self.moves, 0, |count: u8, moves| {
            count.saturating_add(u8::from(moves))
        }))
    }
}

/// Finds the pixels that move, line by line.
fn compare(now: &[f32], before: &[f32], moves: &mut [bool]) {
    let (now, _) = now.as_chunks();
    let (before, _) = before.as_chunks();
    let (moves, _) = moves.as_chunks_mut();
    let around = now
        .array_windows::<SPAN>()
        .zip(before.array_windows::<SPAN>());
    for (moves, (now, before)) in moves.iter_mut().skip(CENSUS_REACH).zip(around) {
        compare_line(now, before, moves);
    }
}

/// The same for the line in the middle of `now`.
fn compare_line(now: &[Line<f32>; SPAN], before: &[Line<f32>; SPAN], moves: &mut Line<bool>) {
    let (Some(centre), Some(old_centre)) = (centre(now), centre(before)) else {
        return;
    };
    let mut changed = [0_u8; INNER];
    // Three lines with three places each. One of the nine is the pixel itself, which
    // is always like itself.
    for (now, before) in now.iter().zip(before).step_by(CENSUS_REACH) {
        let shifted = now
            .array_windows::<INNER>()
            .zip(before.array_windows::<INNER>());
        for (near, old_near) in shifted.step_by(CENSUS_REACH) {
            let (now, before) = (near.iter().zip(centre), old_near.iter().zip(old_centre));
            for (changed, (now, before)) in changed.iter_mut().zip(now.zip(before)) {
                *changed = changed.saturating_add(u8::from(is_changed(now, before)));
            }
        }
    }
    for (moves, changed) in moves.iter_mut().skip(CENSUS_REACH).zip(changed) {
        *moves = changed >= CENSUS_NEIGHBOURS;
    }
}

/// The pixels with all their neighbours, of the line in the middle.
fn centre(lines: &[Line<f32>; SPAN]) -> Option<&[f32; INNER]> {
    lines.get(CENSUS_REACH)?.get(CENSUS_REACH..)?.first_chunk()
}

/// Whether a neighbour was brighter, similar or darker than the pixel and is
/// something else now. The difference between the two must also have changed by
/// more than the band, else noise at the edge of the band would count.
fn is_changed((near, pixel): (&f32, &f32), (old_near, old_pixel): (&f32, &f32)) -> bool {
    let (contrast, band) = (near - pixel, similar(*pixel));
    let (old_contrast, old_band) = (old_near - old_pixel, similar(*old_pixel));
    let is_other_digit = ((contrast > band) != (old_contrast > old_band))
        || ((contrast < -band) != (old_contrast < -old_band));
    is_other_digit && ((contrast - old_contrast).abs() > band)
}

/// Up to which difference a neighbour of a pixel is similar to it.
fn similar(pixel: f32) -> f32 {
    CENSUS_BAND + CENSUS_BAND_GROWTH * pixel
}
