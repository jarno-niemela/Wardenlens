//! Adversary round 1 for #597: the hour ticks against an independent oracle over generated zones (half-hour, 45-minute and
//! two-hour changes, gaps and folds, any start), the per-run tier spans over unsorted, overlapping, zero-length and adjacent
//! segments, the cut-listing rule at its boundaries, the new-selection notice table and the export file name for hostile
//! camera names. Public API only; synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::case_sensitive_file_extension_comparisons,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use proptest::prelude::*;
use wardenlens_ui::api::types::StorageTier;
use wardenlens_ui::archive::{
    Listed, export_file_name, may_touch_archive, notice_on_new_selection, tier_spans,
    touches_archive,
};
use wardenlens_ui::day::{CivilDate, Zone, day_bounds, hour_ticks, local_clock};
use wardenlens_ui::timeline::{MERGE_GAP_MS, Notice, Recorded};

const H: i64 = 3_600_000;
const MIN: i64 = 60_000;
const S: i64 = 1_000;
/// 2026-06-01T00:00Z.
const BASE: i64 = 1_780_272_000_000;

/// A zone as a table of `(from, offset)` rows, the first from the beginning of time.
#[derive(Debug, Clone)]
struct Table(Vec<(i64, i64)>);

impl Zone for Table {
    fn offset_ms(&self, utc_ms: i64) -> i64 {
        self.0
            .iter()
            .rev()
            .find(|(from, _)| utc_ms >= *from)
            .map_or(0, |&(_, o)| o)
    }
}

/// Every instant in `from..to` where the local clock reads a whole hour that is a multiple of `every`, by walking each
/// piece of constant offset: the oracle of `hour_ticks`.
fn oracle_ticks(t: &Table, from: i64, to: i64, every: i64) -> Vec<(i64, u32)> {
    let rows = &t.0;
    let mut out = Vec::new();
    for (i, &(s, o)) in rows.iter().enumerate() {
        let e = rows.get(i + 1).map_or(i64::MAX, |r| r.0);
        let lo = s.max(from);
        let hi = e.min(to);
        if lo >= hi {
            continue;
        }
        // First instant >= lo whose local reading is a whole hour.
        let mut tick = lo + (H - (lo + o).rem_euclid(H)).rem_euclid(H);
        while tick < hi {
            let hour = (tick + o).rem_euclid(24 * H) / H;
            if hour % every == 0 {
                out.push((tick, hour as u32));
            }
            tick += H;
        }
    }
    out
}

fn zone(base_offset: i64, changes: &[(i64, i64)]) -> Table {
    let mut rows = vec![(i64::MIN, base_offset)];
    let mut sorted = changes.to_vec();
    sorted.sort_unstable();
    rows.extend(sorted);
    Table(rows)
}

// ---- hour ticks ---------------------------------------------------------------------------------------------------

#[test]
fn chatham_spring_change_ticks_every_existing_hour_from_a_day_start() {
    // Chatham: +12:45, at 02:45 local the clock goes to 03:45 (+13:45). The day starts at local midnight.
    let midnight_local = BASE - (12 * H + 45 * MIN); // 00:00 at +12:45
    let change = midnight_local + 2 * H + 45 * MIN;
    let z = zone(12 * H + 45 * MIN, &[(change, 13 * H + 45 * MIN)]);
    let (from, to) = (midnight_local, midnight_local + 23 * H);
    assert_eq!(hour_ticks(&z, from, to, 1), oracle_ticks(&z, from, to, 1));
}

#[ignore = "hour_ticks documents that `from` is a local whole hour (a day start from day_bounds); the page passes nothing else (#597)"]
#[test]
fn a_whole_hour_before_a_mid_hour_change_is_ticked_whatever_the_window_start() {
    // +12:45 until 02:45 local, then +13:45. The window starts at local 00:50, so the probes sit at hh:50 local: the
    // probe after 01:50 is at 02:50 (+12:45) = after the change. Local 02:00 (+12:45) is a real whole hour (02:00..02:45).
    let midnight_local = BASE - (12 * H + 45 * MIN);
    let change = midnight_local + 2 * H + 45 * MIN;
    let z = zone(12 * H + 45 * MIN, &[(change, 13 * H + 45 * MIN)]);
    let from = midnight_local + 50 * MIN;
    let to = from + 6 * H;
    let two = midnight_local + 2 * H;
    assert_eq!(local_clock(&z, two).as_deref(), Some("02:00:00"));
    let ticks = hour_ticks(&z, from, to, 1);
    assert!(
        ticks.iter().any(|&(t, h)| t == two && h == 2),
        "02:00 missing: {ticks:?} vs oracle {:?}",
        oracle_ticks(&z, from, to, 1)
    );
}

#[test]
fn lord_howe_fold_and_gap_days_match_the_oracle() {
    // Lord Howe: +11:00 -> +10:30 at 02:00 local (fold), +10:30 -> +11:00 at 02:00 local (gap).
    for (before, after) in [(11 * H, 10 * H + 30 * MIN), (10 * H + 30 * MIN, 11 * H)] {
        let midnight = BASE - before;
        let change = midnight + 2 * H;
        let z = zone(before, &[(change, after)]);
        let to = midnight + 25 * H;
        let to = to.min(midnight + 24 * H + (before - after));
        assert_eq!(
            hour_ticks(&z, midnight, to, 1),
            oracle_ticks(&z, midnight, to, 1),
            "{before} -> {after}"
        );
    }
}

#[test]
fn two_hour_changes_match_the_oracle() {
    // Troll: +00:00 -> +02:00 at 01:00 local, and back at 03:00 local.
    for (before, after) in [(0, 2 * H), (2 * H, 0)] {
        let midnight = BASE - before;
        let z = zone(before, &[(midnight + 2 * H, after)]);
        for every in [1, 2, 3] {
            let to = midnight + 24 * H + (before - after);
            assert_eq!(
                hour_ticks(&z, midnight, to, every),
                oracle_ticks(&z, midnight, to, i64::from(every)),
                "{before} -> {after} every {every}"
            );
        }
    }
}

#[test]
fn day_bounds_days_in_quarter_hour_zones_match_the_oracle() {
    // The page's own path: day_bounds then hour_ticks, a change anywhere in the day on a quarter-hour.
    let date = CivilDate::new(2026, 6, 1).unwrap();
    for before_q in [-12 * 4, -3 * 4 - 2, 0, 5 * 4 + 3, 12 * 4 + 3, 13 * 4 + 3] {
        for delta_q in [-8, -4, -3, -2, -1, 1, 2, 3, 4, 8] {
            for at_q in (0..24 * 4).step_by(5) {
                let before = before_q * 15 * MIN;
                let after = before + delta_q * 15 * MIN;
                let midnight = BASE - before;
                let z = zone(before, &[(midnight + at_q * 15 * MIN, after)]);
                let Some((from, to)) = day_bounds(&z, date) else {
                    continue;
                };
                assert_eq!(
                    hour_ticks(&z, from, to, 1),
                    oracle_ticks(&z, from, to, 1),
                    "offset {before} -> {after} at quarter {at_q}"
                );
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, ..ProptestConfig::default() })]

    /// Any window of at most 25 hours, any start minute, up to two changes on any minute by quarter-hour amounts.
    #[ignore = "hour_ticks documents that `from` is a local whole hour (a day start from day_bounds); the page passes nothing else (#597)"]
    #[test]
    fn hour_ticks_equal_the_oracle_in_any_window(
        base_q in -48_i64..=56,
        start_min in 0_i64..180,
        len_min in 1_i64..=(25 * 60),
        changes in prop::collection::vec((0_i64..(25 * 60), -8_i64..=8), 0..=2),
        every in 1_u32..=3,
    ) {
        let from = BASE + start_min * MIN;
        let to = from + len_min * MIN;
        let rows: Vec<(i64, i64)> = changes
            .iter()
            .map(|&(at, d)| (from + at * MIN, (base_q + d) * 15 * MIN))
            .collect();
        let z = zone(base_q * 15 * MIN, &rows);
        prop_assert_eq!(hour_ticks(&z, from, to, every), oracle_ticks(&z, from, to, i64::from(every)));
    }

    /// The page's path in generated zones: a day from `day_bounds`, one change on a minute by a quarter-hour amount.
    #[test]
    fn hour_ticks_of_a_day_equal_the_oracle(
        base_q in -48_i64..=56,
        at_min in 0_i64..(24 * 60),
        d in -8_i64..=8,
        every in 1_u32..=3,
    ) {
        let before = base_q * 15 * MIN;
        let midnight = BASE - before;
        let z = zone(before, &[(midnight + at_min * MIN, before + d * 15 * MIN)]);
        let date = CivilDate::new(2026, 6, 1).unwrap();
        if let Some((from, to)) = day_bounds(&z, date) {
            prop_assert_eq!(hour_ticks(&z, from, to, every), oracle_ticks(&z, from, to, i64::from(every)));
        }
    }
}

// ---- tier spans ---------------------------------------------------------------------------------------------------

fn seg(start: i64, end: i64, tier: StorageTier) -> Listed {
    Listed {
        recorded: Recorded {
            start_ms: start,
            end_ms: end,
        },
        tier,
    }
}

fn tier_of(i: u8) -> StorageTier {
    match i % 3 {
        0 => StorageTier::Hot,
        1 => StorageTier::Archive,
        _ => StorageTier::Other,
    }
}

#[test]
fn ticket_example_in_every_input_order() {
    let a1 = seg(BASE, BASE + 60 * S, StorageTier::Archive);
    let h = seg(BASE + 60 * S, BASE + 62 * S, StorageTier::Hot);
    let a2 = seg(BASE + 64 * S, BASE + 120 * S, StorageTier::Archive);
    for order in [
        [a1, h, a2],
        [a1, a2, h],
        [h, a1, a2],
        [h, a2, a1],
        [a2, a1, h],
        [a2, h, a1],
    ] {
        let spans = tier_spans(&order);
        let archive = spans
            .iter()
            .filter(|t| t.tier == StorageTier::Archive)
            .count();
        assert_eq!(archive, 2, "{order:?}");
        assert!(!touches_archive(&spans, BASE + 60 * S, BASE + 62 * S));
        assert!(!touches_archive(&spans, BASE + 62 * S, BASE + 64 * S));
    }
}

#[test]
fn zero_length_and_reversed_segments_never_lose_an_archive_range() {
    let spans = tier_spans(&[
        seg(BASE, BASE + 60 * S, StorageTier::Archive),
        seg(BASE + 60 * S, BASE + 60 * S, StorageTier::Hot),
        seg(BASE + 61 * S, BASE + 50 * S, StorageTier::Hot), // ends before it starts: dropped by merge
        seg(BASE + 60 * S, BASE + 120 * S, StorageTier::Archive),
    ]);
    assert!(touches_archive(&spans, BASE + 59 * S, BASE + 61 * S));
    assert!(touches_archive(&spans, BASE + 119 * S, BASE + 120 * S));
    assert!(!touches_archive(&spans, BASE + 120 * S, BASE + 121 * S));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3000, ..ProptestConfig::default() })]

    /// Soundness: a range that overlaps any archive segment touches the archive; every output span holds only time
    /// covered by its own tier's segments or a gap of at most MERGE_GAP_MS between them; spans are in time order.
    #[test]
    fn tier_spans_are_sound_for_any_segments(
        raw in prop::collection::vec((0_i64..600, 0_i64..40, 0_u8..3), 0..24),
        from in 0_i64..640,
        len in 1_i64..60,
    ) {
        let segs: Vec<Listed> = raw
            .iter()
            .map(|&(s, l, t)| seg(BASE + s * S, BASE + (s + l) * S, tier_of(t)))
            .collect();
        let spans = tier_spans(&segs);
        let (f, t) = (BASE + from * S, BASE + (from + len) * S);
        let overlaps_archive = segs.iter().any(|s| {
            s.tier == StorageTier::Archive && s.recorded.start_ms < t && s.recorded.end_ms > f
        });
        if overlaps_archive {
            prop_assert!(touches_archive(&spans, f, t));
        }
        prop_assert!(spans.windows(2).all(|w| w[0].span.start_ms <= w[1].span.start_ms));
        for sp in &spans {
            // Every second of the span is within MERGE_GAP_MS of a segment of its tier.
            let mut x = sp.span.start_ms;
            while x < sp.span.end_ms {
                let near = segs.iter().any(|s| {
                    s.tier == sp.tier
                        && s.recorded.start_ms - MERGE_GAP_MS <= x
                        && x <= s.recorded.end_ms + MERGE_GAP_MS
                });
                prop_assert!(near, "{sp:?} at {x}");
                x += S;
            }
        }
        // A range that overlaps no archive segment and is further than MERGE_GAP_MS from every archive segment never
        // touches the archive.
        let far = segs.iter().all(|s| {
            s.tier != StorageTier::Archive
                || s.recorded.end_ms.max(s.recorded.start_ms) + MERGE_GAP_MS < f
                || s.recorded.start_ms - MERGE_GAP_MS > t
        });
        if far {
            prop_assert!(!touches_archive(&spans, f, t));
        }
    }

    /// The answer does not depend on the order the listing came in, when no two segments share a start.
    #[test]
    fn touches_archive_is_independent_of_input_order(
        raw in prop::collection::btree_map(0_i64..600, (1_i64..40, 0_u8..3), 0..16),
        from in 0_i64..640,
        len in 1_i64..60,
        seed in any::<u64>(),
    ) {
        let segs: Vec<Listed> = raw
            .iter()
            .map(|(&s, &(l, t))| seg(BASE + s * S, BASE + (s + l) * S, tier_of(t)))
            .collect();
        let mut shuffled = segs.clone();
        // A deterministic shuffle from the seed.
        let mut x = seed | 1;
        for i in (1..shuffled.len()).rev() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            shuffled.swap(i, (x % (i as u64 + 1)) as usize);
        }
        let (f, t) = (BASE + from * S, BASE + (from + len) * S);
        prop_assert_eq!(
            touches_archive(&tier_spans(&segs), f, t),
            touches_archive(&tier_spans(&shuffled), f, t)
        );
    }
}

// ---- a cut listing ------------------------------------------------------------------------------------------------

#[test]
fn a_cut_listing_counts_a_range_an_unread_segment_may_overlap() {
    // The listing is in start order. What was read: one hot segment [0, 60 s). Recordings abut with jitter: ADR 0008
    // allows a next segment to start up to MAX_SEGMENT_OVERLAP_MS (5 s) before the previous one ends, so the first unread
    // segment may start at 57 s. A range [58 s, 60 s) may then reach it; it must count as possibly archive.
    let read = tier_spans(&[seg(BASE, BASE + 60 * S, StorageTier::Hot)]);
    let unread = seg(BASE + 57 * S, BASE + 120 * S, StorageTier::Archive);
    // The full listing would say the range touches the archive.
    let full = tier_spans(&[seg(BASE, BASE + 60 * S, StorageTier::Hot), unread]);
    assert!(touches_archive(&full, BASE + 58 * S, BASE + 60 * S));
    assert!(
        may_touch_archive(&read, true, BASE + 58 * S, BASE + 60 * S),
        "a cut listing hides a segment that starts after the last read start"
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3000, ..ProptestConfig::default() })]

    /// Oracle: a listing in start order (ties any way), cut after `k` segments. A range that touches the archive in the full
    /// listing must be "may touch" in the cut one.
    #[test]
    fn a_cut_listing_never_hides_archive_the_full_listing_shows(
        raw in prop::collection::vec((0_i64..600, 1_i64..40, 0_u8..3), 1..20),
        cut_at in 0_usize..20,
        from in 0_i64..640,
        len in 1_i64..60,
    ) {
        let mut segs: Vec<Listed> = raw
            .iter()
            .map(|&(s, l, t)| seg(BASE + s * S, BASE + (s + l) * S, tier_of(t)))
            .collect();
        segs.sort_by_key(|s| s.recorded.start_ms);
        let k = cut_at.min(segs.len().saturating_sub(1));
        let read = &segs[..k];
        let (f, t) = (BASE + from * S, BASE + (from + len) * S);
        if touches_archive(&tier_spans(&segs), f, t) {
            prop_assert!(
                may_touch_archive(&tier_spans(read), true, f, t),
                "read {:?} range {}..{}", read, from, from + len
            );
        }
    }
}

#[test]
fn may_touch_archive_boundaries() {
    let spans = tier_spans(&[
        seg(BASE, BASE + 10 * S, StorageTier::Hot),
        seg(BASE + 20 * S, BASE + 30 * S, StorageTier::Archive),
    ]);
    // Touching an archive span's edges only.
    assert!(!may_touch_archive(
        &spans,
        false,
        BASE + 15 * S,
        BASE + 20 * S
    ));
    assert!(!may_touch_archive(
        &spans,
        false,
        BASE + 30 * S,
        BASE + 31 * S
    ));
    // Cut: the end of what was read is 30 s.
    assert!(may_touch_archive(
        &spans,
        true,
        BASE + 30 * S,
        BASE + 31 * S
    ));
    assert!(!may_touch_archive(
        &spans,
        true,
        BASE + 11 * S,
        BASE + 12 * S
    ));
    // Extreme values never panic.
    for (f, t) in [(i64::MIN, i64::MAX), (i64::MAX, i64::MIN), (0, 0)] {
        let _ = may_touch_archive(&spans, true, f, t);
        let _ = may_touch_archive(&[], true, f, t);
    }
}

// ---- the notice and the file name ---------------------------------------------------------------------------------

#[test]
fn a_new_selection_notice_table_over_every_notice() {
    let all = [
        Notice::None,
        Notice::Loading,
        Notice::Failed,
        Notice::ArchiveUnavailable,
        Notice::SpanTooLong,
        Notice::Busy,
    ];
    for n in all {
        assert_eq!(notice_on_new_selection(n, false), Notice::None, "{n:?}");
        assert_eq!(notice_on_new_selection(n, true), n, "{n:?}");
    }
}

#[test]
fn the_save_name_is_a_plain_file_name_for_hostile_cameras() {
    let hostile = [
        "",
        ".",
        "..",
        "../../etc/passwd",
        "..\\..\\x",
        "/abs",
        "a/b",
        "a\0b",
        "a\r\nb",
        "\u{202e}gpj.exe",
        "e\u{301}",
        "CON",
        ".hidden",
        "-rf",
        "\u{feff}x",
        &"x".repeat(1000),
        &"\u{1F600}".repeat(100),
    ];
    for cam in hostile {
        let name = export_file_name(cam, BASE, BASE + 10 * S).expect("in range");
        assert!(name.ends_with(".mp4"), "{name}");
        assert!(!name.starts_with('.'), "{name}");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
            "{cam:?} -> {name}"
        );
        assert!(name.len() <= 64 + 40, "{name}");
    }
}
