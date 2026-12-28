//! The background: what the picture looks like when nothing moves.

use core::fmt;

use super::constants::{FRAME_WIDTH, NEGLIGIBLE_LEVEL, PIXEL_CHANGE, PIXELS};
use super::grid::{CellSet, per_cell};

/// The running average of the pictures of one camera.
///
/// The values are averages of bytes, so they stay between 0 and 255 and are
/// never NaN or infinite.
#[cfg_attr(test, derive(Clone))]
pub(super) struct Background {
    /// Whether `average` holds pictures of the running stream.
    is_filled: bool,
    /// The current frame after the 3x3 mean.
    smooth: Box<[f32]>,
    average: Box<[f32]>,
    difference: Box<[f32]>,
    /// A copy of `difference` that finding the median may reorder.
    ordered: Box<[f32]>,
}

/// Shows no levels: they are the picture of somebody's home.
impl fmt::Debug for Background {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Background")
            .field("is_filled", &self.is_filled)
            .finish_non_exhaustive()
    }
}

impl Background {
    /// A background that the first frame will fill.
    pub(super) fn new() -> Self {
        let plane = || vec![0.0; PIXELS].into_boxed_slice();
        Self {
            is_filled: false,
            smooth: plane(),
            average: plane(),
            difference: plane(),
            ordered: plane(),
        }
    }

    /// Forgets everything: the next frame becomes the background.
    pub(super) fn clear(&mut self) {
        self.is_filled = false;
    }

    /// The last frame becomes the background.
    pub(super) fn replace(&mut self) {
        self.average.copy_from_slice(&self.smooth);
        self.is_filled = true;
    }

    /// Compares a frame with the background, then moves the background by the
    /// share `rate` towards it. Returns the active cells.
    pub(super) fn update(&mut self, luma: &[u8], rate: f32) -> CellSet {
        smooth(luma, &mut self.smooth);
        if !self.is_filled {
            self.replace();
        }
        let pixels = self.average.iter_mut().zip(&self.smooth);
        for (difference, (average, now)) in self.difference.iter_mut().zip(pixels) {
            *difference = now - *average;
            let level = *average + rate * *difference;
            *average = if level < NEGLIGIBLE_LEVEL { 0.0 } else { level };
        }
        self.ordered.copy_from_slice(&self.difference);
        let (_, &mut median, _) = self
            .ordered
            .select_nth_unstable_by(PIXELS / 2, f32::total_cmp);
        // An even change of brightness is no movement: it moves the median too.
        let is_changed = |value: f32| (value - median).abs() > PIXEL_CHANGE;
        CellSet::active(&per_cell(&self.difference, 0, |count: u8, value| {
            count.saturating_add(u8::from(is_changed(value)))
        }))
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
    use crate::motion::constants::{SETTLING_RATE, STEADY_RATE};
    use crate::motion::scene::{Picture, block};

    fn after(background: &Picture, now: &Picture) -> CellSet {
        let mut model = Background::new();
        assert!(
            model
                .update(background.frame().luma(), STEADY_RATE)
                .is_empty()
        );
        model.update(now.frame().luma(), STEADY_RATE)
    }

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
    fn a_pixel_has_changed_above_10_levels() {
        for (level, expected) in [
            (110, CellSet::default()),
            (111, block(3, 4, 3, 3)),
            (90, CellSet::default()),
            (89, block(3, 4, 3, 3)),
        ] {
            let mut now = Picture::flat(100);
            now.fill(30, 40, 30, 30, level);
            assert_eq!(after(&Picture::flat(100), &now), expected, "{level}");
        }
    }

    #[test]
    fn a_cell_becomes_active_at_its_20th_changed_pixel() {
        // The 3x3 mean spreads 3x2 bright pixels over 5x4 = 20.
        let mut now = Picture::flat(100);
        now.fill(33, 43, 3, 2, 200);
        assert_eq!(after(&Picture::flat(100), &now), block(3, 4, 1, 1));
        // Without one corner, one pixel less.
        now.fill(33, 43, 1, 1, 100);
        assert!(after(&Picture::flat(100), &now).is_empty());
    }

    #[test]
    fn an_even_change_of_brightness_is_no_movement() {
        let picture = Picture::wall();
        for change in [-60, -11, 11, 60] {
            assert!(after(&picture, &picture.brighter(change)).is_empty());
        }
    }

    #[test]
    fn movement_is_seen_through_an_even_change_of_brightness() {
        let picture = Picture::wall();
        let mut now = picture.brighter(60);
        now.fill(100, 100, 30, 40, 0);
        assert_eq!(after(&picture, &now), block(10, 10, 3, 4));
    }

    #[test]
    fn the_background_takes_over_the_share_of_the_rate() {
        // 13 levels fall to 10 after n frames: 13 * 0.97^9 < 10 < 13 * 0.97^8,
        // and 13 * 0.8^2 < 10 < 13 * 0.8.
        for (rate, active_frames) in [(STEADY_RATE, 9), (SETTLING_RATE, 2)] {
            let mut now = Picture::flat(100);
            now.fill(30, 40, 30, 30, 113);
            let mut model = Background::new();
            model.update(Picture::flat(100).frame().luma(), rate);
            let seen = (0..15)
                .take_while(|_| !model.update(now.frame().luma(), rate).is_empty())
                .count();
            assert_eq!(seen, active_frames, "{rate}");
        }
    }

    #[test]
    fn a_background_that_fades_to_black_becomes_exactly_black() {
        let mut model = Background::new();
        let black = Picture::flat(0);
        model.update(black.frame().luma(), STEADY_RATE);
        for (before, is_black) in [(1.05e-30, false), (1.02e-30, true)] {
            model.average.fill(before);
            model.update(black.frame().luma(), STEADY_RATE);
            assert_eq!(model.average.iter().all(|&v| v == 0.0), is_black);
        }
    }

    #[test]
    fn debug_shows_no_picture() {
        assert_eq!(
            format!("{:?}", Background::new()),
            "Background { is_filled: false, .. }"
        );
    }

    #[test]
    fn replaced_and_cleared_backgrounds_are_the_current_frame() {
        let mut now = Picture::flat(100);
        now.fill(30, 40, 30, 30, 200);
        let mut model = Background::new();
        model.update(Picture::flat(100).frame().luma(), STEADY_RATE);
        assert!(!model.update(now.frame().luma(), STEADY_RATE).is_empty());
        assert!(!model.update(now.frame().luma(), STEADY_RATE).is_empty());
        model.replace();
        assert!(model.update(now.frame().luma(), STEADY_RATE).is_empty());

        let old = Picture::flat(100);
        assert!(!model.update(old.frame().luma(), STEADY_RATE).is_empty());
        model.clear();
        assert!(model.update(old.frame().luma(), STEADY_RATE).is_empty());
    }
}
