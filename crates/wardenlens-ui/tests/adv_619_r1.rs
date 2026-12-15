//! #619 adversary: `focus_step` and `tab_stop` against a naive row/column oracle over every grid of up to 40 tiles and 12
//! columns, every place (and places past the end), every key and both Shift states. Host only.

#![cfg(not(target_arch = "wasm32"))]

use wardenlens_ui::tiles::{FocusKey, focus_step, tab_stop};

const KEYS: [FocusKey; 7] = [
    FocusKey::Tab,
    FocusKey::Right,
    FocusKey::Left,
    FocusKey::Down,
    FocusKey::Up,
    FocusKey::Home,
    FocusKey::End,
];

/// The grid as drawn: row-major, `columns` wide (0 treated as 1), a short last row left-aligned.
fn oracle(key: FocusKey, shift: bool, at: usize, count: usize, columns: usize) -> Option<usize> {
    if count == 0 || at >= count {
        return None;
    }
    let c = columns.max(1);
    let (row, col) = (at.checked_div(c)?, at.checked_rem(c)?);
    let last_row = count.checked_sub(1)?.checked_div(c)?;
    let to = match key {
        FocusKey::Tab if shift => at.checked_sub(1)?,
        FocusKey::Tab | FocusKey::Right => at.checked_add(1)?,
        FocusKey::Left => at.checked_sub(1)?,
        FocusKey::Down => {
            if row == last_row {
                return None;
            }
            // Directly below, else the last tile of the short last row.
            row.checked_add(1)?
                .checked_mul(c)?
                .checked_add(col)?
                .min(count.checked_sub(1)?)
        }
        FocusKey::Up => {
            if row == 0 {
                return None;
            }
            row.checked_sub(1)?.checked_mul(c)?.checked_add(col)?
        }
        FocusKey::Home => 0,
        FocusKey::End => count.checked_sub(1)?,
    };
    (to < count && to != at).then_some(to)
}

#[test]
fn focus_step_matches_a_row_column_oracle_on_every_small_grid() {
    let mut checked = 0_u32;
    for count in 0_usize..=40 {
        for columns in 0..=12 {
            for at in 0..=count.saturating_add(2) {
                for key in KEYS {
                    for shift in [false, true] {
                        let want = oracle(key, shift, at, count, columns);
                        let got = focus_step(key, shift, at, count, columns);
                        assert_eq!(
                            got, want,
                            "{key:?} shift={shift} at={at} count={count} columns={columns}"
                        );
                        checked = checked.saturating_add(1);
                    }
                }
            }
        }
    }
    assert!(checked > 100_000, "the table ran: {checked}");
}

#[test]
fn up_then_down_returns_to_the_same_tile_when_the_row_below_is_full() {
    for count in 1..=40 {
        for columns in 1..=12 {
            for at in 0..count {
                if let Some(up) = focus_step(FocusKey::Up, false, at, count, columns) {
                    assert_eq!(
                        focus_step(FocusKey::Down, false, up, count, columns),
                        Some(at),
                        "at={at} count={count} columns={columns}"
                    );
                }
            }
        }
    }
}

#[test]
fn tab_then_shift_tab_is_the_identity_inside_the_grid() {
    for count in 1..=40 {
        for at in 0..count {
            if let Some(next) = focus_step(FocusKey::Tab, false, at, count, 3) {
                assert_eq!(focus_step(FocusKey::Tab, true, next, count, 3), Some(at));
            }
        }
    }
}

#[test]
fn extreme_inputs_do_not_panic_or_escape_the_grid() {
    for key in KEYS {
        for shift in [false, true] {
            for (at, count, columns) in [
                (usize::MAX, usize::MAX, usize::MAX),
                (usize::MAX.saturating_sub(1), usize::MAX, 1),
                (usize::MAX.saturating_sub(1), usize::MAX, usize::MAX),
                (0, usize::MAX, usize::MAX),
                (usize::MAX.saturating_sub(2), usize::MAX, 2),
                (5, 6, usize::MAX),
            ] {
                if let Some(to) = focus_step(key, shift, at, count, columns) {
                    assert!(
                        to < count && to != at,
                        "{key:?} {shift} {at} {count} {columns} -> {to}"
                    );
                }
            }
        }
    }
}

#[test]
fn the_tab_stop_with_duplicate_and_odd_ids() {
    let ids = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    // Unicode, empty and NUL ids are matched exactly.
    let shown = ids(&["", "caf\u{e9}", "cafe\u{301}", "a\0b"]);
    assert_eq!(tab_stop(Some(""), &shown), Some(0));
    assert_eq!(tab_stop(Some("cafe\u{301}"), &shown), Some(2));
    assert_eq!(tab_stop(Some("caf\u{e9}"), &shown), Some(1));
    assert_eq!(tab_stop(Some("a\0b"), &shown), Some(3));
    assert_eq!(tab_stop(Some("a"), &shown), Some(0));
}
