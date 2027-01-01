//! The background: what the picture looks like when nothing moves.

use core::fmt;

use super::constants::{NEGLIGIBLE_LEVEL, PIXEL_CHANGE, PIXELS};
use super::grid::{CellSet, per_cell};
use super::median::median;

/// A level of the running average after it took over the share `rate` of its
/// `difference` to the current frame.
pub(super) fn learned(average: f32, difference: f32, rate: f32) -> f32 {
    let level = average + rate * difference;
    if level < NEGLIGIBLE_LEVEL { 0.0 } else { level }
}

/// The running average of the pictures of one camera.
///
/// The values are averages of bytes, so they stay between 0 and 255 and are
/// never NaN or infinite.
#[cfg_attr(test, derive(Clone))]
pub(super) struct Background {
    /// Whether `average` holds a picture yet.
    is_filled: bool,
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
            average: plane(),
            difference: plane(),
            ordered: plane(),
        }
    }

    /// `levels` become the background; nothing of the old one is left.
    pub(super) fn replace(&mut self, levels: &[f32]) {
        self.average.copy_from_slice(levels);
        self.is_filled = true;
    }

    /// Compares a frame with the background, then moves the background by the
    /// share `rate` towards it. Returns the active cells.
    pub(super) fn update(&mut self, levels: &[f32], rate: f32) -> CellSet {
        if !self.is_filled {
            self.replace(levels);
        }
        let pixels = self.average.iter_mut().zip(levels);
        for (difference, (average, now)) in self.difference.iter_mut().zip(pixels) {
            *difference = now - *average;
            *average = learned(*average, *difference, rate);
        }
        self.ordered.copy_from_slice(&self.difference);
        let median = median(&mut self.ordered);
        let is_changed = |value: f32| (value - median).abs() > PIXEL_CHANGE;
        CellSet::active(&per_cell(&self.difference, 0, |count: u8, value| {
            count.saturating_add(u8::from(is_changed(value)))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::constants::{SETTLING_RATE, STEADY_RATE};
    use crate::motion::scene::{Picture, block};
    use crate::motion::smooth::Smooth;

    /// The picture as the analyser gives it to a method.
    fn levels(picture: &Picture) -> Box<[f32]> {
        let mut smooth = Smooth::new();
        smooth.advance(picture.frame().luma());
        smooth.levels().into()
    }

    fn after(background: &Picture, now: &Picture) -> CellSet {
        let mut model = Background::new();
        assert!(model.update(&levels(background), STEADY_RATE).is_empty());
        model.update(&levels(now), STEADY_RATE)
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
            model.update(&levels(&Picture::flat(100)), rate);
            let seen = (0..15)
                .take_while(|_| !model.update(&levels(&now), rate).is_empty())
                .count();
            assert_eq!(seen, active_frames, "{rate}");
        }
    }

    #[test]
    fn a_background_that_fades_to_black_becomes_exactly_black() {
        let mut model = Background::new();
        let black = Picture::flat(0);
        model.update(&levels(&black), STEADY_RATE);
        for (before, is_black) in [(1.05e-30, false), (1.02e-30, true)] {
            model.average.fill(before);
            model.update(&levels(&black), STEADY_RATE);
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
    fn a_replaced_background_is_the_given_frame() {
        let mut now = Picture::flat(100);
        now.fill(30, 40, 30, 30, 200);
        let mut model = Background::new();
        model.update(&levels(&Picture::flat(100)), STEADY_RATE);
        assert!(!model.update(&levels(&now), STEADY_RATE).is_empty());
        assert!(!model.update(&levels(&now), STEADY_RATE).is_empty());
        model.replace(&levels(&now));
        assert!(model.update(&levels(&now), STEADY_RATE).is_empty());
    }
}
