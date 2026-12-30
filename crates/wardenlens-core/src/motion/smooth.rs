//! The picture a method works on: the brightness after a 3x3 mean.

use core::{fmt, mem};

use super::constants::{FRAME_WIDTH, PIXELS};

/// The brightness of a frame after a 3x3 mean, and that of the frame before.
///
/// Each has 320x240 values from 0 to 255, row by row, never NaN.
#[cfg_attr(test, derive(Clone))]
pub struct Smooth {
    levels: Box<[f32]>,
    before: Box<[f32]>,
}

/// Shows no levels: they are the picture of somebody's home.
impl fmt::Debug for Smooth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Smooth").finish_non_exhaustive()
    }
}

impl Smooth {
    /// Two black pictures.
    pub(super) fn new() -> Self {
        let plane = || vec![0.0; PIXELS].into_boxed_slice();
        Self {
            levels: plane(),
            before: plane(),
        }
    }

    /// Goes on to the next frame.
    pub(super) fn advance(&mut self, luma: &[u8]) {
        mem::swap(&mut self.levels, &mut self.before);
        smooth(luma, &mut self.levels);
    }

    /// The current frame.
    pub fn levels(&self) -> &[f32] {
        &self.levels
    }

    /// The frame before it. With [`Order::Start`](super::Order::Start) it has
    /// nothing to do with the current one, and must not be used.
    pub fn before(&self) -> &[f32] {
        &self.before
    }

    /// Whether the current frame is the one before it, pixel by pixel.
    ///
    /// Both are here anyway, so no other picture is kept. In live video the
    /// first few pixels already differ; only a repeat costs a whole pass (well
    /// under 0.1 ms). The mean hides no real change: it gives equal results only
    /// if, in every line that changed, each third column is the same and the two
    /// between went up and down by one amount, across the whole width.
    pub(super) fn is_repeat(&self) -> bool {
        self.levels == self.before
    }
}

/// The mean of each pixel and its neighbours inside the picture.
fn smooth(luma: &[u8], out: &mut [f32]) {
    let (luma, _) = luma.as_chunks::<FRAME_WIDTH>();
    let (out, _) = out.as_chunks_mut::<FRAME_WIDTH>();
    for (y, out) in out.iter_mut().enumerate() {
        // Sums of up to 3 pixels above each other, with a 0 on both sides.
        let mut columns = [0_u16; FRAME_WIDTH + 2];
        let mut lines = 0_u16;
        let near = [y.checked_sub(1), Some(y), y.checked_add(1)];
        for line in near.into_iter().filter_map(|y| luma.get(y?)) {
            lines = lines.saturating_add(1);
            for (column, &value) in columns.iter_mut().skip(1).zip(line) {
                *column = column.saturating_add(u16::from(value));
            }
        }
        for (x, (out, sums)) in out.iter_mut().zip(columns.windows(3)).enumerate() {
            let across = if x == 0 || x == FRAME_WIDTH - 1 { 2 } else { 3 };
            let sum: u16 = sums.iter().sum();
            *out = f32::from(sum) / f32::from(lines.saturating_mul(across));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::scene::Picture;

    #[test]
    fn the_mean_uses_only_neighbours_inside_the_picture() {
        let mut picture = Picture::flat(0);
        for (x, y, value) in [(0, 0, 90), (1, 0, 30), (319, 239, 60), (100, 100, 45)] {
            picture.fill(x, y, 1, 1, value);
        }
        let mut out = vec![0.0; PIXELS];
        smooth(picture.frame().luma(), &mut out);
        for (x, y, mean) in [
            (0, 0, 30.0),   // 120 / 4
            (1, 0, 20.0),   // 120 / 6
            (0, 1, 20.0),   // 120 / 6
            (1, 1, 13.333), // 120 / 9
            (2, 0, 5.0),    // 30 / 6
            (319, 239, 15.0),
            (318, 239, 10.0),
            (101, 99, 5.0),
            (102, 100, 0.0),
        ] {
            let got: f32 = out[y * 320 + x];
            assert!((got - mean).abs() < 0.001, "{x},{y}: {got}");
        }
    }

    #[test]
    fn the_frame_before_is_kept_and_no_older_one() {
        let mut picture = Smooth::new();
        for level in [10, 20, 30] {
            picture.advance(Picture::flat(level).frame().luma());
        }
        assert!(
            picture
                .levels()
                .iter()
                .all(|level| (level - 30.0).abs() < 0.001)
        );
        assert!(
            picture
                .before()
                .iter()
                .all(|level| (level - 20.0).abs() < 0.001)
        );
    }

    #[test]
    fn debug_shows_no_picture() {
        assert_eq!(format!("{:?}", Smooth::new()), "Smooth { .. }");
    }
}
