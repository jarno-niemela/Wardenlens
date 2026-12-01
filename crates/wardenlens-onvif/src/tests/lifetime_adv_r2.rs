//! Adversarial: `epoch_ms` against a naive day-counting oracle over every 4-digit year (task
//! #314 round 2). The parser accepts any `YYYY`, so every accepted value must be exact.

use proptest::prelude::*;

use crate::pullpoint_lifetime::epoch_ms;

const fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// Days from 1970-01-01 by counting whole years and months (no clever arithmetic).
fn oracle_days(y: i64, m: i64, d: i64) -> i64 {
    let mut days = 0_i64;
    if y >= 1970 {
        for yy in 1970..y {
            days += if leap(yy) { 366 } else { 365 };
        }
    } else {
        for yy in y..1970 {
            days -= if leap(yy) { 366 } else { 365 };
        }
    }
    let lens = [
        31,
        if leap(y) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    for len in lens.iter().take(usize::try_from(m - 1).unwrap_or(0)) {
        days += len;
    }
    days + d - 1
}

fn days_in(y: i64, m: i64) -> i64 {
    [
        31,
        if leap(y) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ][usize::try_from(m - 1).unwrap_or(0)]
}

#[test]
fn year_zero_is_counted_exactly() {
    for (text, y, m, d) in [
        ("0000-01-01T00:00:00Z", 0, 1, 1),
        ("0000-02-29T00:00:00Z", 0, 2, 29),
        ("0000-03-01T00:00:00Z", 0, 3, 1),
        ("0001-01-01T00:00:00Z", 1, 1, 1),
    ] {
        assert_eq!(
            epoch_ms(text),
            Some(oracle_days(y, m, d) * 86_400_000),
            "{text}"
        );
    }
}

#[test]
fn a_grant_across_the_year_zero_leap_day_is_not_negative() {
    // 20 s across 0000-02-29 -> 0000-03-01 on a camera whose clock was never set.
    let a = epoch_ms("0000-02-29T23:59:50Z").unwrap();
    let b = epoch_ms("0000-03-01T00:00:10Z").unwrap();
    assert_eq!(b - a, 20_000);
}

proptest! {
    #[test]
    fn epoch_ms_equals_the_oracle_for_every_year(
        y in 0_i64..=9999,
        m in 1_i64..=12,
        d in 1_i64..=31,
        h in 0_i64..=23,
        mi in 0_i64..=59,
        s in 0_i64..=59,
    ) {
        prop_assume!(d <= days_in(y, m));
        let text = format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z");
        let want = ((oracle_days(y, m, d) * 24 + h) * 60 + mi) * 60_000 + s * 1000;
        prop_assert_eq!(epoch_ms(&text), Some(want), "{}", text);
    }
}
