//! What a single picture says about the light: day or infrared, plain or not.

use super::constants::{
    CELL_PIXELS, CELLS, DAY_CHROMA, INFRARED_CHROMA, PLAIN_DEVIATION, PLAIN_MEAN, SPREAD_HIGH_RANK,
    SPREAD_LOW_RANK,
};
use super::frame::Frame;
use super::grid::{PerCell, per_cell};

/// Which light the camera uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Colour picture.
    Day,
    /// Grey picture, lit by the infrared lamps of the camera.
    Infrared,
}

impl Mode {
    /// The mode the colours of `frame` prove, or `None` between the two limits.
    pub(super) fn of(frame: Frame<'_>) -> Option<Self> {
        let (distance, samples) = distance_from_grey(frame);
        // Compared as sums, so that the limits are exact.
        if distance <= samples.saturating_mul(INFRARED_CHROMA) {
            Some(Self::Infrared)
        } else if distance >= samples.saturating_mul(DAY_CHROMA) {
            Some(Self::Day)
        } else {
            None
        }
    }
}

/// The sum of the distances of all colour samples from grey, and their number.
fn distance_from_grey(frame: Frame<'_>) -> (u32, u32) {
    let samples = u32::try_from(frame.chroma().len()).unwrap_or(u32::MAX);
    let distances = frame.chroma().iter();
    let distances = distances.map(|&value| u32::from(value.abs_diff(128)));
    (distances.sum(), samples)
}

impl Frame<'_> {
    /// How far the colours are from grey on average, in hundredths of a level and rounded down. [`Mode`]
    /// decides with the exact value: up to 100 is infrared, and from 200 on is day.
    ///
    /// Only to look at, so that these limits can be checked on real pictures.
    #[must_use]
    pub fn colour(self) -> u32 {
        let (distance, samples) = distance_from_grey(self);
        // At most 128 * 38,400 * 100.
        let hundredths = distance.saturating_mul(100);
        hundredths.checked_div(samples).unwrap_or(0)
    }
}

/// The sum of the brightness of each cell: 100 times its mean, so exact.
pub(super) struct CellSums(PerCell<u64>);

impl CellSums {
    pub(super) fn of(frame: Frame<'_>) -> Self {
        Self(per_cell(frame.luma(), 0, |sum: u64, value| {
            sum.saturating_add(u64::from(value))
        }))
    }

    /// Whether the frame is nearly one grey or nearly black, as from a covered
    /// lens.
    pub(super) fn is_plain(&self) -> bool {
        let sums = self.0.as_flattened();
        let total: u64 = sums.iter().sum();
        let squares: u64 = sums.iter().map(|sum| sum.saturating_mul(*sum)).sum();
        // In whole numbers, so exact. With n cells of p pixels: mean = total / np,
        // and deviation^2 = (n * squares - total^2) / (np)^2.
        let cells = u64::from(CELLS);
        let pixels = cells.saturating_mul(CELL_PIXELS);
        let spread = cells
            .saturating_mul(squares)
            .saturating_sub(total.saturating_mul(total));
        total < pixels.saturating_mul(PLAIN_MEAN)
            || spread < pixels.saturating_mul(PLAIN_DEVIATION).saturating_pow(2)
    }

    /// From the 5th to the 95th percentile of the cell means, in hundredths of
    /// a grey level: see [`Report::spread`](super::Report::spread).
    pub(super) fn spread(&self) -> u16 {
        let mut sums = self.0;
        let sums = sums.as_flattened_mut();
        let (_, &mut low, above) = sums.select_nth_unstable(SPREAD_LOW_RANK);
        let (_, &mut high, _) = above.select_nth_unstable(SPREAD_HIGH_RANK - SPREAD_LOW_RANK - 1);
        // At most 100 * 255.
        u16::try_from(high.saturating_sub(low)).unwrap_or(u16::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::motion::grid::{Cell, CellSet};
    use crate::motion::scene::Picture;

    #[test]
    fn the_mode_follows_the_mean_distance_of_the_colours_from_grey() {
        // 38,400 samples: a mean of 1.0 is a sum of 38,400.
        for (sum, expected) in [
            (0, Some(Mode::Infrared)),
            (38_400, Some(Mode::Infrared)),
            (38_401, None),
            (76_799, None),
            (76_800, Some(Mode::Day)),
            (38_400 * 100, Some(Mode::Day)),
        ] {
            let picture = Picture::flat(100).with_chroma_distance(sum);
            assert_eq!(Mode::of(picture.frame()), expected, "{sum}");
        }
    }

    #[test]
    fn the_colour_is_told_in_hundredths() {
        for (sum, expected) in [
            (0, 0),
            (383, 0),
            (384, 1),
            (38_400, 100),
            (76_799, 199),
            (76_800, 200),
            (38_400 * 127, 12_700),
        ] {
            let picture = Picture::flat(100).with_chroma_distance(sum);
            assert_eq!(picture.frame().colour(), expected, "{sum}");
        }
        let green = Picture::flat(100).with_chroma(0);
        assert_eq!(green.frame().colour(), 12_800);
    }

    #[test]
    fn colours_below_grey_count_as_much_as_above() {
        for value in [126, 130] {
            let picture = Picture::flat(100).with_chroma(value);
            assert_eq!(Mode::of(picture.frame()), Some(Mode::Day), "{value}");
        }
    }

    fn is_plain(frame: Frame<'_>) -> bool {
        CellSums::of(frame).is_plain()
    }

    /// The left half at one level and the right half at another: the mean lies
    /// between them, and the deviation is half the distance.
    fn halves(left: u8, right: u8) -> Picture {
        let mut picture = Picture::flat(left);
        picture.fill(160, 0, 160, 240, right);
        picture
    }

    #[test]
    fn a_picture_is_plain_below_a_deviation_of_5() {
        assert!(is_plain(halves(100, 100).frame()));
        assert!(is_plain(halves(100, 109).frame()));
        let mut exact = halves(100, 110);
        assert!(!is_plain(exact.frame()));
        exact.fill(319, 239, 1, 1, 109);
        assert!(is_plain(exact.frame()));
    }

    #[test]
    fn a_picture_is_plain_below_a_mean_of_20() {
        let mut exact = halves(0, 40);
        assert!(!is_plain(exact.frame()));
        exact.fill(319, 239, 1, 1, 39);
        assert!(is_plain(exact.frame()));
        assert!(!is_plain(halves(255, 0).frame()));
    }

    #[test]
    fn detail_smaller_than_a_cell_does_not_count() {
        let mut picture = Picture::flat(60);
        for x in (0..320).step_by(2) {
            picture.fill(x, 0, 1, 240, 200);
        }
        assert!(is_plain(picture.frame()));
    }

    /// The spread of a picture whose cells have these means, and then 100.
    fn spread_of(means: &[u8]) -> u16 {
        let mut picture = Picture::flat(100);
        for (cell, &mean) in Cell::all().zip(means) {
            picture.fill_cells(&CellSet::from_iter([cell]), mean);
        }
        CellSums::of(picture.frame()).spread()
    }

    #[test]
    fn the_spread_leaves_out_38_cells_at_each_end() {
        // 5 % of 768 are 38.4: the 39th cell from below and from above count.
        for (dark, bright, expected) in [
            (0, 0, 0),
            (38, 38, 0),
            (39, 38, 6_000),
            (38, 39, 10_300),
            (39, 39, 16_300),
        ] {
            let means = [vec![40; dark], vec![203; bright]].concat();
            assert_eq!(spread_of(&means), expected, "{dark} {bright}");
        }
    }

    #[test]
    fn the_spread_reaches_from_0_to_255_levels() {
        assert_eq!(spread_of(&[0; 768]), 0);
        assert_eq!(spread_of(&[255; 768]), 0);
        assert_eq!(spread_of(&[[255; 384], [0; 384]].concat()), 25_500);
    }

    #[test]
    fn the_spread_counts_hundredths_of_a_level() {
        let mut picture = halves(100, 105);
        assert_eq!(CellSums::of(picture.frame()).spread(), 500);
        // One pixel less in each cell of the right half.
        for y in (0..240).step_by(10) {
            for x in (160..320).step_by(10) {
                picture.fill(x, y, 1, 1, 104);
            }
        }
        assert_eq!(CellSums::of(picture.frame()).spread(), 499);
    }
}
