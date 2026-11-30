//! Tests of the backstop water-filling (ADR 0007 section 8 rule 3): against a naive oracle that
//! lowers the largest camera by one row at a time, and the properties the ADR states.

use proptest::prelude::*;

use super::backstop_cuts;

/// The definition in words: while the total is above the limit, take one row from the camera with
/// the most rows left (the lowest index among equals).
fn oracle(counts: &[u64], limit: u64) -> Vec<u64> {
    let mut left = counts.to_vec();
    let mut cuts = vec![0u64; counts.len()];
    while left.iter().sum::<u64>() > limit {
        let mut best = 0;
        for (i, n) in left.iter().enumerate() {
            if *n > left[best] {
                best = i;
            }
        }
        left[best] -= 1;
        cuts[best] += 1;
    }
    cuts
}

#[test]
fn nothing_is_cut_at_or_below_the_limit() {
    assert_eq!(backstop_cuts(&[5, 5], 10), vec![0, 0]);
    assert_eq!(backstop_cuts(&[5, 4], 10), vec![0, 0]);
    assert_eq!(backstop_cuts(&[], 10), Vec::<u64>::new());
}

#[test]
fn one_over_cuts_exactly_one_row_from_the_largest() {
    assert_eq!(backstop_cuts(&[5, 6], 10), vec![0, 1]);
    assert_eq!(backstop_cuts(&[6, 5], 10), vec![1, 0]);
}

#[test]
fn the_largest_camera_is_lowered_to_the_next_level_first() {
    // 100 and 10 and 10: cutting 60 leaves 40, 10, 10.
    assert_eq!(backstop_cuts(&[100, 10, 10], 60), vec![60, 0, 0]);
    // Keeping 15 in all: the three end level at 5 each.
    assert_eq!(backstop_cuts(&[100, 10, 10], 15), vec![95, 5, 5]);
    // Keeping 16: the last camera at the level keeps one more row (lower positions give up first).
    assert_eq!(backstop_cuts(&[100, 10, 10], 16), vec![95, 5, 4]);
}

#[test]
fn a_zero_limit_cuts_everything() {
    assert_eq!(backstop_cuts(&[3, 0, 7], 0), vec![3, 0, 7]);
}

#[test]
fn huge_counts_do_not_overflow() {
    let c = backstop_cuts(&[u64::MAX, u64::MAX], 1);
    assert_eq!(
        c.iter().map(|x| u128::from(*x)).sum::<u128>(),
        2 * u128::from(u64::MAX) - 1
    );
}

proptest! {
    #[test]
    fn matches_the_naive_oracle(counts in proptest::collection::vec(0u64..40, 0..8), limit in 0u64..200) {
        prop_assert_eq!(backstop_cuts(&counts, limit), oracle(&counts, limit));
    }

    #[test]
    fn total_is_exactly_the_excess_and_never_more_than_a_camera_has(
        counts in proptest::collection::vec(0u64..1_000_000, 0..16), limit in 0u64..5_000_000
    ) {
        let cuts = backstop_cuts(&counts, limit);
        prop_assert_eq!(cuts.len(), counts.len());
        let total: u64 = counts.iter().sum();
        let cut: u64 = cuts.iter().sum();
        prop_assert_eq!(cut, total.saturating_sub(limit));
        for (c, k) in counts.iter().zip(&cuts) {
            prop_assert!(k <= c);
        }
        // Largest first: a camera that gave rows up never ends more than one row below any other.
        let rem: Vec<u64> = counts.iter().zip(&cuts).map(|(c, k)| c - k).collect();
        for (j, k) in cuts.iter().enumerate() {
            if *k > 0 {
                for r in &rem {
                    prop_assert!(*r <= rem[j] + 1);
                }
            }
        }
    }
}
