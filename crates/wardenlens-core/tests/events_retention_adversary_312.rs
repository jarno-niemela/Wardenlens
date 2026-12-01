//! Adversarial tests for #312 (PR #427): `backstop_cuts` (ADR 0007 section 8 rule 3) against a
//! naive oracle on wider inputs than the unit tests, and at the extremes of `u64`.
#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "adversary tests"
)]

use proptest::prelude::*;
use wardenlens_core::events::{BACKSTOP_ROWS, backstop_cuts};

/// One row at a time from the camera with the most rows left, lowest position among equals.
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

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn many_cameras_with_ties_and_zeros_match_the_oracle(
        counts in proptest::collection::vec(prop_oneof![Just(0u64), Just(7u64), 0u64..20], 0..64),
        limit in 0u64..400,
    ) {
        prop_assert_eq!(backstop_cuts(&counts, limit), oracle(&counts, limit));
    }

    #[test]
    fn extremes_never_overflow_and_cut_exactly_the_excess(
        counts in proptest::collection::vec(prop_oneof![Just(u64::MAX), Just(u64::MAX - 1), Just(0u64), any::<u64>()], 0..12),
        limit in prop_oneof![Just(0u64), Just(u64::MAX), any::<u64>()],
    ) {
        let cuts = backstop_cuts(&counts, limit);
        prop_assert_eq!(cuts.len(), counts.len());
        let total: u128 = counts.iter().map(|c| u128::from(*c)).sum();
        let cut: u128 = cuts.iter().map(|c| u128::from(*c)).sum();
        prop_assert_eq!(cut, total.saturating_sub(u128::from(limit)));
        let rem: Vec<u64> = counts.iter().zip(&cuts).map(|(c, k)| {
            assert!(k <= c);
            c - k
        }).collect();
        // Water level: every camera that gave rows ends at the maximum remaining or one below it.
        let top = rem.iter().copied().max().unwrap_or(0);
        for (r, k) in rem.iter().zip(&cuts) {
            if *k > 0 {
                prop_assert!(*r + 1 >= top);
            }
        }
    }
}

#[test]
fn the_production_backstop_at_max_cameras_is_exact() {
    // 8,192 cameras at the per-camera maximum of 200,000 rows: 1.6384e9 rows down to 1e6.
    let counts = vec![200_000u64; 8_192];
    let cuts = backstop_cuts(&counts, BACKSTOP_ROWS);
    let left: u64 = counts.iter().zip(&cuts).map(|(c, k)| c - k).sum();
    assert_eq!(left, BACKSTOP_ROWS);
    // 1,000,000 / 8,192 = 122 rem 576: the first 7,616 keep 122 rows, the last 576 keep 123.
    assert_eq!(cuts[0], 200_000 - 122);
    assert_eq!(cuts[8_191], 200_000 - 123);
    // A quiet camera (fewer rows than the level) loses nothing.
    let mut counts = vec![200_000u64; 100];
    counts.push(5);
    let cuts = backstop_cuts(&counts, 1_000_000);
    assert_eq!(cuts[100], 0);
}
