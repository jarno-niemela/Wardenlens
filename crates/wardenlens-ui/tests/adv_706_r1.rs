//! #706 adversary: `keyboard_fresh` against an exact i128 oracle (boundaries, saturation, a clock that went back) and
//! `click_is_keyboard` over every pointer type a browser reports. Host only.

#![cfg(not(target_arch = "wasm32"))]

use proptest::prelude::*;
use wardenlens_ui::tiles::{KEYBOARD_IDLE_MS, click_is_keyboard, keyboard_fresh};

/// Fresh exactly while the time since the key is under the limit; a negative span (the clock went back) is fresh.
fn oracle(last: i64, now: i64) -> bool {
    i128::from(now).checked_sub(i128::from(last)) < Some(i128::from(KEYBOARD_IDLE_MS))
}

#[test]
fn the_idle_limit_is_a_minute() {
    assert_eq!(KEYBOARD_IDLE_MS, 60_000);
}

#[test]
fn keyboard_fresh_matches_the_oracle_at_the_edges() {
    let edges = [
        i64::MIN,
        i64::MIN + 1,
        -KEYBOARD_IDLE_MS,
        -1,
        0,
        1,
        KEYBOARD_IDLE_MS - 1,
        KEYBOARD_IDLE_MS,
        KEYBOARD_IDLE_MS + 1,
        i64::MAX - KEYBOARD_IDLE_MS,
        i64::MAX - 1,
        i64::MAX,
    ];
    for last in edges {
        for now in edges {
            assert_eq!(
                keyboard_fresh(last, now),
                oracle(last, now),
                "last {last} now {now}"
            );
        }
    }
}

proptest! {
    #[test]
    fn keyboard_fresh_matches_the_oracle(last in any::<i64>(), now in any::<i64>()) {
        prop_assert_eq!(keyboard_fresh(last, now), oracle(last, now));
    }

    /// Once expired, later instants stay expired (monotone in `now`): the pin never comes back by time alone moving forward.
    #[test]
    fn expiry_is_monotone_in_time(last in any::<i64>(), now in any::<i64>(), later in 0_i64..=i64::MAX) {
        if !keyboard_fresh(last, now) {
            prop_assert!(!keyboard_fresh(last, now.saturating_add(later)));
        }
    }
}

#[test]
fn only_clicks_without_a_pointer_are_the_keyboards() {
    for detail in [i32::MIN, -1, 0, 1, 2, 3, i32::MAX] {
        for pointer in [
            None,
            Some(""),
            Some("mouse"),
            Some("pen"),
            Some("touch"),
            Some("unknown"),
        ] {
            let expect = detail == 0 || pointer == Some("");
            assert_eq!(
                click_is_keyboard(detail, pointer),
                expect,
                "detail {detail} pointer {pointer:?}"
            );
        }
    }
}
