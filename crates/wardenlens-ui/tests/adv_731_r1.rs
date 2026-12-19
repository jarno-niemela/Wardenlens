//! #731 adversary: `dom_slots` against the keyed `<For>` diff it is meant to feed. The oracle is a line-for-line copy of
//! `tachys` 0.2.19 `view/keyed.rs::diff` (the per-index scan and its `move_in_dom` rule), reduced to the question that matters:
//! which kept items are re-inserted into the document (a re-insert blurs a focused tile and pauses its `<video>`). Host only.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "the oracle is a helper outside #[test] fns; clippy.toml's in-test allowances do not reach it"
)]

use std::collections::BTreeSet;

use proptest::prelude::*;
use wardenlens_ui::tiles::dom_slots;

fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

/// The kept ids that tachys 0.2.19 moves in the DOM going from `from` to `to` (both duplicate-free, as an `IndexSet`).
/// Copied from `tachys::view::keyed::diff`: the add and remove counts are cumulative up to and including the current index.
fn dom_moves(from: &[String], to: &[String]) -> Vec<String> {
    if from.is_empty() || to.is_empty() {
        return Vec::new();
    }
    let pos = |list: &[String], id: &String| list.iter().position(|x| x == id);
    let (mut removed, mut added) = (0_i64, 0_i64);
    let mut moved = Vec::new();
    for index in 0..from.len().max(to.len()) {
        let from_item = from.get(index);
        let to_item = to.get(index);
        if from_item != to_item {
            if let Some(f) = from_item
                && pos(to, f).is_none()
            {
                removed += 1;
            }
            if let Some(t) = to_item
                && pos(from, t).is_none()
            {
                added += 1;
            }
            if let Some(f) = from_item
                && let Some(at) = pos(to, f)
            {
                let forward = i64::try_from(at).unwrap() - i64::try_from(index).unwrap();
                if forward != added - removed {
                    moved.push(f.clone());
                }
            }
        }
    }
    moved
}

/// The DOM order before #731: the shown tiles in registry order.
fn registry_order(shown: &[String], registry: &[String]) -> Vec<String> {
    registry
        .iter()
        .filter(|id| shown.contains(id))
        .cloned()
        .collect()
}

#[test]
fn the_oracle_reproduces_the_731_root_cause() {
    // [sub, main] -> [main, yard] in registry order: `main` is re-inserted (the bug #731 fixed).
    assert_eq!(
        dom_moves(
            &ids(&["cam-sub", "cam-main"]),
            &ids(&["cam-main", "cam-yard"])
        ),
        ids(&["cam-main"])
    );
    // And dom_slots avoids it.
    let registry = ids(&["cam-sub", "cam-main", "cam-yard"]);
    let next = dom_slots(
        &ids(&["cam-sub", "cam-main"]),
        &ids(&["cam-yard", "cam-main"]),
        &registry,
    );
    assert_eq!(
        dom_moves(&ids(&["cam-sub", "cam-main"]), &next),
        Vec::<String>::new()
    );
}

/// A camera leaves the registry (deleted, or no longer visible to this user) while four of four are shown and the keyboard
/// user is on the LAST tile. Before #731 the DOM went [a,b,c,d] -> [b,c,d] with no move; `dom_slots` gives [d,b,c] and tachys
/// re-inserts `d`, the focused tile: it is blurred (the pin ends) and its `<video>` pauses.
#[test]
fn a_camera_removed_from_the_front_does_not_move_the_focused_last_tile() {
    let before = ids(&["a", "b", "c", "d"]);
    let registry = ids(&["b", "c", "d"]);
    let shown = ids(&["b", "c", "d"]);
    let old = registry_order(&shown, &registry);
    assert!(
        dom_moves(&before, &old).is_empty(),
        "precondition: the pre-#731 order moved nothing"
    );
    let next = dom_slots(&before, &shown, &registry);
    assert_eq!(
        dom_moves(&before, &next),
        Vec::<String>::new(),
        "dom_slots {before:?} -> {next:?} re-inserts a tile that stays shown"
    );
}

/// The window narrows from four places to two while the keyboard user is pinned on `d` (shown keeps the pinned tile in the
/// last place: [b, d]). Before #731: [a,b,c,d] -> [b,d], no move. `dom_slots`: [d,b], and `d` is re-inserted.
#[test]
fn a_narrower_window_does_not_move_the_pinned_tile() {
    let before = ids(&["a", "b", "c", "d"]);
    let registry = before.clone();
    let shown = ids(&["b", "d"]);
    assert_eq!(
        dom_moves(&before, &registry_order(&shown, &registry)),
        Vec::<String>::new()
    );
    let next = dom_slots(&before, &shown, &registry);
    assert_eq!(
        dom_moves(&before, &next),
        Vec::<String>::new(),
        "dom_slots {before:?} -> {next:?} re-inserts a tile that stays shown"
    );
}

fn subset(registry: &[String], mask: u32) -> Vec<String> {
    registry
        .iter()
        .enumerate()
        .filter(|(i, _)| (mask >> i) & 1 == 1)
        .map(|(_, id)| id.clone())
        .collect()
}

/// Exhaustive over five cameras: from any DOM order `dom_slots` can reach (built by chaining it from nothing), to any shown set
/// of the SAME size (a motion swap, the case #731 is about), no kept tile is re-inserted.
#[test]
fn a_same_size_change_never_reinserts_a_kept_tile() {
    let registry = ids(&["a", "b", "c", "d", "e"]);
    for m1 in 0_u32..32 {
        for m2 in 0_u32..32 {
            for m3 in 0_u32..32 {
                if m2.count_ones() != m3.count_ones() {
                    continue;
                }
                let p1 = dom_slots(&[], &subset(&registry, m1), &registry);
                let p2 = dom_slots(&p1, &subset(&registry, m2), &registry);
                let mut s3 = subset(&registry, m3);
                s3.reverse();
                let p3 = dom_slots(&p2, &s3, &registry);
                assert!(
                    dom_moves(&p2, &p3).is_empty(),
                    "{p2:?} -> {p3:?} re-inserts {:?}",
                    dom_moves(&p2, &p3)
                );
            }
        }
    }
}

/// Exhaustive over five cameras: whenever the pre-#731 registry order moved no kept tile, `dom_slots` must not move one
/// either (no regression on shrink, growth or a registry change).
#[test]
fn dom_slots_never_moves_a_tile_the_registry_order_kept_in_place() {
    let registry = ids(&["a", "b", "c", "d", "e"]);
    let mut regressions = Vec::new();
    for m1 in 0_u32..32 {
        for m2 in 0_u32..32 {
            let before = subset(&registry, m1);
            let shown = subset(&registry, m2);
            if !dom_moves(&before, &registry_order(&shown, &registry)).is_empty() {
                continue;
            }
            let next = dom_slots(&before, &shown, &registry);
            if !dom_moves(&before, &next).is_empty() {
                regressions.push((before, next));
            }
        }
    }
    assert!(
        regressions.is_empty(),
        "{} transitions now re-insert a kept tile, e.g. {:?}",
        regressions.len(),
        regressions.first()
    );
}

proptest! {
    /// `dom_slots` returns exactly the shown set: no duplicate, nothing missing, nothing extra, no stale id, whatever
    /// `previous`, `shown` (duplicates allowed) and `registry` (ids missing from it, duplicates) are.
    #[test]
    fn dom_slots_is_exactly_the_shown_set(
        previous in prop::collection::vec(0_u8..8, 0..10),
        shown in prop::collection::vec(0_u8..8, 0..10),
        registry in prop::collection::vec(0_u8..8, 0..10),
    ) {
        let s = |v: &[u8]| v.iter().map(|n| format!("c{n}")).collect::<Vec<_>>();
        let (previous, shown, registry) = (s(&previous), s(&shown), s(&registry));
        let got = dom_slots(&previous, &shown, &registry);
        let as_set: BTreeSet<&String> = got.iter().collect();
        prop_assert_eq!(as_set.len(), got.len(), "duplicate in {:?}", got);
        let want: BTreeSet<&String> = shown.iter().collect();
        prop_assert_eq!(as_set, want);
    }

    /// Idempotent: the same shown set again changes nothing.
    #[test]
    fn dom_slots_is_idempotent(
        previous in prop::collection::vec(0_u8..8, 0..10),
        shown in prop::collection::vec(0_u8..8, 0..10),
    ) {
        let s = |v: &[u8]| v.iter().map(|n| format!("c{n}")).collect::<Vec<_>>();
        let registry: Vec<String> = (0..8).map(|n| format!("c{n}")).collect();
        let once = dom_slots(&s(&previous), &s(&shown), &registry);
        let twice = dom_slots(&once, &s(&shown), &registry);
        prop_assert_eq!(once, twice);
    }
}
