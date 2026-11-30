//! The global backstop's quotas (ADR 0007 section 8 retention rule 3): a pure function, so the
//! store can compute them once from the counts it read, outside any lock.

/// How many rows each camera gives up so that the total left is at most `limit`, **lowering the
/// largest cameras first** (water-filling): the largest is cut to the level of the next largest,
/// then those together, and so on. Returns one cut per entry of `counts`, in the same order. The
/// total cut is exactly `sum(counts) - limit` when that is positive (minimal: not one row more),
/// otherwise every cut is 0, and no cut exceeds its camera's count. When the last step cannot be
/// shared evenly, the cameras at the final level with the lowest positions give up one more row.
///
/// ADR 0007 section 8 (retention rule 3).
#[must_use]
pub fn backstop_cuts(counts: &[u64], limit: u64) -> Vec<u64> {
    let total: u128 = counts.iter().map(|c| u128::from(*c)).sum();
    let excess = total.saturating_sub(u128::from(limit));
    if excess == 0 {
        return counts.iter().map(|_| 0).collect();
    }
    // The rows above `level`: what cutting everything to `level` removes.
    let above = |level: u64| -> u128 {
        counts
            .iter()
            .map(|c| u128::from(c.saturating_sub(level)))
            .sum()
    };
    // The smallest level whose cut does not exceed the excess (`above` falls as the level rises).
    let (mut lo, mut hi) = (0u64, counts.iter().copied().max().unwrap_or(0));
    while lo < hi {
        let mid = lo.saturating_add(hi.saturating_sub(lo) / 2);
        if above(mid) <= excess {
            hi = mid;
        } else {
            lo = mid.saturating_add(1);
        }
    }
    let level = lo;
    // Fewer than the cameras at the level: the level just below would cut more than the excess.
    let mut extra = excess.saturating_sub(above(level));
    counts
        .iter()
        .map(|c| {
            let mut cut = c.saturating_sub(level);
            if *c >= level && extra > 0 && *c > 0 {
                extra = extra.saturating_sub(1);
                cut = cut.saturating_add(1);
            }
            cut
        })
        .collect()
}
