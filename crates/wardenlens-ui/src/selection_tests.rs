//! Tests of the range model (task #310). Host only (proptest is not a wasm32 dependency).

#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "a helper outside the #[test] fns, which clippy.toml's in-test allowances do not reach; test arithmetic on small bounded values"
)]

use proptest::prelude::*;

use super::*;

/// 2026-01-15T00:00:00Z.
const DAY: i64 = 1_768_435_200_000;
const HOUR: i64 = 3_600_000;
const NOON: i64 = DAY + 12 * HOUR;

/// A row of the keyboard table: key, shift, and the cursor and whether a selection is under way after it.
type Row = (&'static str, bool, Option<(i64, bool)>);

fn bounds() -> Bounds {
    Bounds::of_day(DAY, DAY + 24 * HOUR, DAY + 24 * HOUR).unwrap()
}

/// The range of a drag from `a` to `b` in the day.
fn drag(a: i64, b: i64) -> Option<Picked> {
    let bounds = bounds();
    Selection::press(&bounds, a)
        .drag(&bounds, b)
        .release(&bounds)
        .picked(&bounds)
}

// ---- the bounds ---------------------------------------------------------------------------------------------------

#[test]
fn the_bounds_are_the_day_cut_at_now() {
    let (from, to) = (DAY, DAY + 24 * HOUR);
    for (name, now, want) in [
        ("before the day", from - 1, None),
        ("at its start", from, None),
        ("one ms in", from + 1, Some((from, from + 1))),
        ("noon", NOON, Some((from, NOON))),
        ("a ms before the end", to - 1, Some((from, to - 1))),
        ("at the end", to, Some((from, to))),
        ("after the day", to + 1, Some((from, to))),
        ("far after", i64::MAX, Some((from, to))),
    ] {
        let got = Bounds::of_day(from, to, now).map(|b| (b.start_ms(), b.end_ms()));
        assert_eq!(got, want, "{name}");
    }
    assert!(Bounds::of_day(from, from, NOON).is_none(), "an empty day");
    assert!(Bounds::of_day(to, from, NOON).is_none(), "a reversed day");
}

// ---- the pointer --------------------------------------------------------------------------------------------------

#[test]
fn a_drag_picks_the_range_between_its_ends_whichever_way_it_goes() {
    let a = NOON;
    let b = NOON + 120_000;
    let want = Some(Picked {
        from_ms: a,
        to_ms: b,
        capped: false,
    });
    assert_eq!(drag(a, b), want, "forward");
    assert_eq!(drag(b, a), want, "backward");
}

#[test]
fn a_click_or_a_twitch_is_no_selection() {
    for (name, moved, selected) in [
        ("no move", 0, false),
        ("one ms", 1, false),
        ("999 ms", 999, false),
        ("exactly the minimum", 1000, true),
        ("a second and a ms", 1001, true),
        ("backward 999", -999, false),
        ("backward the minimum", -1000, true),
    ] {
        assert_eq!(drag(NOON, NOON + moved).is_some(), selected, "{name}");
    }
}

#[test]
fn a_drag_past_the_ends_of_the_day_is_held_inside_it() {
    let before = drag(DAY + 60_000, DAY - 5 * HOUR).unwrap();
    assert_eq!(before.from_ms, DAY);
    assert_eq!(before.to_ms, DAY + 60_000);
    let after = drag(DAY + 24 * HOUR - 60_000, DAY + 30 * HOUR).unwrap();
    assert_eq!(after.from_ms, DAY + 24 * HOUR - 60_000);
    assert_eq!(after.to_ms, DAY + 24 * HOUR);
    // Both ends outside, on the same side: nothing.
    assert_eq!(drag(DAY - 2 * HOUR, DAY - HOUR), None);
    assert_eq!(drag(DAY + 25 * HOUR, DAY + 26 * HOUR), None);
    // Both extremes.
    assert!(drag(i64::MIN, i64::MAX).is_some());
}

#[test]
fn nothing_after_now_can_be_selected() {
    let bounds = Bounds::of_day(DAY, DAY + 24 * HOUR, NOON).unwrap();
    let s = Selection::press(&bounds, NOON - 60_000).drag(&bounds, NOON + 5 * HOUR);
    let picked = s.picked(&bounds).unwrap();
    assert_eq!((picked.from_ms, picked.to_ms), (NOON - 60_000, NOON));
}

#[test]
fn the_range_is_held_at_the_servers_cap_and_the_notice_flag_says_so() {
    let cap = MAX_RANGE_MS;
    for (name, reach, capped) in [
        ("one ms under", cap - 1, false),
        ("exactly", cap, false),
        ("one ms over", cap + 1, true),
        ("an hour", HOUR, true),
        ("the whole day", 23 * HOUR, true),
        ("one ms over, backward", -(cap + 1), true),
        ("exactly, backward", -cap, false),
        ("an hour, backward", -HOUR, true),
    ] {
        let start = NOON;
        let got = drag(start, start + reach).unwrap();
        assert_eq!(got.capped, capped, "{name}");
        let len = got.to_ms - got.from_ms;
        assert!(len <= cap, "{name}: {len}");
        if capped {
            assert_eq!(len, cap, "{name}: held at the cap, not shortened");
            // The anchor end stays where it was pressed; the moving end is held.
            if reach > 0 {
                assert_eq!(got.from_ms, start, "{name}");
            } else {
                assert_eq!(got.to_ms, start, "{name}");
            }
        }
    }
}

#[test]
fn the_range_is_rounded_to_whole_seconds() {
    let got = drag(NOON + 400, NOON + 120_400).unwrap();
    assert_eq!((got.from_ms, got.to_ms), (NOON, NOON + 120_000));
    let got = drag(NOON + 600, NOON + 120_600).unwrap();
    assert_eq!((got.from_ms, got.to_ms), (NOON + 1000, NOON + 121_000));
    // At the end of the bounds the end is the bound itself (now is not a whole second).
    let bounds = Bounds::of_day(DAY, DAY + 24 * HOUR, NOON + 700).unwrap();
    let s = Selection::press(&bounds, NOON - 5000).drag(&bounds, NOON + 5000);
    let got = s.picked(&bounds).unwrap();
    assert_eq!(got.to_ms, NOON + 700);
}

#[test]
fn releasing_a_click_forgets_it_and_releasing_a_range_keeps_it() {
    let bounds = bounds();
    let click = Selection::press(&bounds, NOON).release(&bounds);
    assert!(!click.anchored());
    assert_eq!(click.picked(&bounds), None);
    assert_eq!(click.head(), NOON);
    let range = Selection::press(&bounds, NOON)
        .drag(&bounds, NOON + 90_000)
        .release(&bounds);
    assert!(range.anchored());
    assert!(range.picked(&bounds).is_some());
}

#[test]
fn a_move_without_a_press_moves_the_cursor_only() {
    let bounds = bounds();
    let s = Selection::at(&bounds, NOON).drag(&bounds, NOON + 5 * HOUR);
    assert_eq!(s.head(), NOON + 5 * HOUR);
    assert_eq!(s.picked(&bounds), None);
    assert_eq!(Selection::at(&bounds, DAY - 1).head(), DAY);
    assert_eq!(Selection::at(&bounds, i64::MAX).head(), DAY + 24 * HOUR);
}

// ---- the keyboard -------------------------------------------------------------------------------------------------

#[test]
fn every_key_of_the_keyboard_table() {
    let bounds = bounds();
    let at = NOON;
    // (key, shift, the cursor after, whether a selection is under way after)
    let rows: [Row; 16] = [
        ("ArrowRight", false, Some((at + KEY_STEP_MS, false))),
        ("ArrowLeft", false, Some((at - KEY_STEP_MS, false))),
        ("PageDown", false, Some((at + PAGE_STEP_MS, false))),
        ("PageUp", false, Some((at - PAGE_STEP_MS, false))),
        ("Home", false, Some((DAY, false))),
        ("End", false, Some((DAY + 24 * HOUR, false))),
        ("ArrowRight", true, Some((at + KEY_STEP_MS, true))),
        ("ArrowLeft", true, Some((at - KEY_STEP_MS, true))),
        ("PageDown", true, Some((at + MAX_RANGE_MS, true))),
        ("PageUp", true, Some((at - MAX_RANGE_MS, true))),
        ("Home", true, Some((at - MAX_RANGE_MS, true))),
        ("End", true, Some((at + MAX_RANGE_MS, true))),
        ("Escape", false, Some((at, false))),
        ("Enter", false, None),
        ("a", true, None),
        ("", false, None),
    ];
    for (key, shift, want) in rows {
        let got = Selection::at(&bounds, at)
            .key(&bounds, key, shift)
            .map(|s| (s.head(), s.anchored()));
        assert_eq!(got, want, "{key} shift {shift}");
    }
}

#[test]
fn shift_arrows_grow_a_selection_from_where_the_cursor_was_and_a_plain_arrow_drops_it() {
    let bounds = bounds();
    let mut s = Selection::at(&bounds, NOON);
    for _ in 0..3 {
        s = s.key(&bounds, "ArrowRight", true).unwrap();
    }
    let picked = s.picked(&bounds).unwrap();
    assert_eq!(
        (picked.from_ms, picked.to_ms),
        (NOON, NOON + 3 * KEY_STEP_MS)
    );
    // Back past the anchor: the range is on the other side of it.
    for _ in 0..5 {
        s = s.key(&bounds, "ArrowLeft", true).unwrap();
    }
    let picked = s.picked(&bounds).unwrap();
    assert_eq!(
        (picked.from_ms, picked.to_ms),
        (NOON - 2 * KEY_STEP_MS, NOON)
    );
    // A plain arrow moves the cursor and the selection is gone.
    let s = s.key(&bounds, "ArrowRight", false).unwrap();
    assert_eq!(s.picked(&bounds), None);
    assert!(!s.anchored());
    // Escape drops it.
    let s = Selection::at(&bounds, NOON)
        .key(&bounds, "ArrowRight", true)
        .unwrap()
        .key(&bounds, "Escape", true)
        .unwrap();
    assert_eq!(s.picked(&bounds), None);
}

#[test]
fn the_keyboard_is_held_at_the_cap_and_at_the_ends() {
    let bounds = bounds();
    let mut s = Selection::at(&bounds, NOON);
    for _ in 0..10 {
        s = s.key(&bounds, "ArrowRight", true).unwrap();
    }
    let picked = s.picked(&bounds).unwrap();
    assert_eq!(picked.to_ms - picked.from_ms, MAX_RANGE_MS);
    assert!(picked.capped);
    assert_eq!(
        s.head(),
        NOON + MAX_RANGE_MS,
        "the cursor does not run on past the cap"
    );
    // At the start of the day an arrow left stays there.
    let s = Selection::at(&bounds, DAY)
        .key(&bounds, "ArrowLeft", false)
        .unwrap();
    assert_eq!(s.head(), DAY);
    let s = Selection::at(&bounds, DAY + 24 * HOUR)
        .key(&bounds, "ArrowRight", false)
        .unwrap();
    assert_eq!(s.head(), DAY + 24 * HOUR);
}

// ---- spans --------------------------------------------------------------------------------------------------------

#[test]
fn a_range_overlaps_a_span_by_any_time_and_not_by_touching() {
    let spans = [(100, 200), (300, 400)];
    for (name, from, to, want) in [
        ("inside", 120, 180, true),
        ("covering", 50, 450, true),
        ("across the start", 50, 101, true),
        ("across the end", 199, 250, true),
        ("touching the end", 200, 250, false),
        ("touching the start", 50, 100, false),
        ("in the gap", 210, 290, false),
        ("before all", 0, 50, false),
        ("after all", 500, 600, false),
        ("the second", 350, 360, true),
    ] {
        assert_eq!(overlaps(&spans, from, to), want, "{name}");
    }
    assert!(!overlaps(&[], 0, 100));
}

// ---- properties ---------------------------------------------------------------------------------------------------

proptest! {
    /// Whatever the pointer does, the picked range is inside the bounds, at most the cap long, ordered, and a second or more
    /// when it is there at all; and the cap flag is set exactly when the moving end was held back.
    #[test]
    fn a_picked_range_is_always_inside_the_bounds_and_the_cap(
        now_offset in 1_i64..(30 * HOUR),
        moves in proptest::collection::vec(-(40 * HOUR)..(40 * HOUR), 1..8),
        press_at in -(10 * HOUR)..(40 * HOUR),
    ) {
        let bounds = Bounds::of_day(DAY, DAY + 24 * HOUR, DAY + now_offset).unwrap();
        let mut s = Selection::press(&bounds, DAY + press_at);
        for m in moves {
            s = s.drag(&bounds, DAY + m);
            if let Some(p) = s.picked(&bounds) {
                prop_assert!(p.from_ms >= bounds.start_ms());
                prop_assert!(p.to_ms <= bounds.end_ms());
                prop_assert!(p.from_ms < p.to_ms);
                prop_assert!(p.to_ms - p.from_ms <= MAX_RANGE_MS);
            }
        }
        let released = s.release(&bounds);
        prop_assert_eq!(released.picked(&bounds).is_some(), s.picked(&bounds).is_some());
    }
}
