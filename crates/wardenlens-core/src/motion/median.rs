//! The median of the change of each pixel. An even change of brightness moves it
//! too, so a method that subtracts it does not take one for movement.

use super::constants::PIXELS;

/// The upper middle of the values of a whole plane, which it may reorder.
pub(super) fn median(plane: &mut [f32]) -> f32 {
    let (_, &mut median, _) = plane.select_nth_unstable_by(PIXELS / 2, f32::total_cmp);
    median
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_median_is_the_upper_middle_in_any_order() {
        for (low, expected) in [
            (PIXELS / 2 - 1, 7.0),
            (PIXELS / 2, 7.0),
            (PIXELS / 2 + 1, -5.0),
        ] {
            let mut plane = vec![7.0; PIXELS];
            plane[..low].fill(-5.0);
            plane.reverse();
            assert_eq!(
                median(&mut plane).to_bits(),
                f32::to_bits(expected),
                "{low}"
            );
        }
    }
}
