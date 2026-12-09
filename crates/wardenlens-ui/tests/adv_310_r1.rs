//! Adversary round 1 for #310: the local-day mapping against an independent oracle over generated zones, the hour ticks of
//! a half-hour change, the selection model under arbitrary operation sequences, the per-tier spans and the archive `503`
//! rule, the listing's paging bound and the export file name. Public API only; synthetic values; no network, no clock.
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
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use proptest::prelude::*;
use wardenlens_ui::api::types::StorageTier;
use wardenlens_ui::archive::{
    Listed, PageNotice, export_file_name, page_notice, tier_spans, touches_archive,
};
use wardenlens_ui::day::{CivilDate, Zone, day_bounds, hour_ticks, local_clock, local_date};
use wardenlens_ui::selection::{Bounds, MAX_RANGE_MS, MIN_RANGE_MS, Selection};
use wardenlens_ui::tiles::Load;
use wardenlens_ui::timeline::{
    MAX_PAGES, MAX_SEGMENTS, Notice, Paging, Recorded, archive_refusal, export_notice, paging,
};

const H: i64 = 3_600_000;
const MIN: i64 = 60_000;
const DAY: i64 = 86_400_000;
/// 2000-01-01T00:00Z.
const D2000: i64 = 946_684_800_000;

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

/// The naive midnight of a date, computed without the module's calendar: days since 2000-01-01 by a simple loop over
/// `CivilDate::new` would reuse it, so the tests pass the midnight in directly.
fn oracle_start(table: &Table, midnight: i64) -> i64 {
    // Pieces: [s_i, s_{i+1}) with offset o_i. In piece i the clock reads before midnight on [s_i, min(e_i, M - o_i)).
    // The day starts at the supremum of every instant that reads before midnight.
    let rows = &table.0;
    let mut best = i64::MIN;
    for (i, &(s, o)) in rows.iter().enumerate() {
        let e = rows.get(i + 1).map_or(i64::MAX, |r| r.0);
        let turns = midnight - o;
        if s < turns {
            best = best.max(e.min(turns));
        }
    }
    best
}

/// `CivilDate` and naive midnight of the `n`th day after 2026-01-01 (2026-01-01 is 9497 days after 2000-01-01).
fn nth(n: i64) -> (CivilDate, i64) {
    // Walk with an independent calendar.
    let (mut y, mut m, mut d) = (2026_i32, 1_u8, 1_u8);
    for _ in 0..n {
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let len = match m {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if d < len {
            d += 1;
        } else {
            d = 1;
            if m == 12 {
                m = 1;
                y += 1;
            } else {
                m += 1;
            }
        }
    }
    let midnight = D2000 + (9_497 + n) * DAY;
    (CivilDate::new(y, m, d).unwrap(), midnight)
}

fn zone_strategy() -> impl Strategy<Value = Table> {
    // Offsets in quarter hours from -12 h to +14 h; changes 2 h to 3 days apart around early 2026, near midnights too.
    let offset = (-48_i64..=56).prop_map(|q| q * 15 * MIN);
    (
        offset.clone(),
        prop::collection::vec((2 * H..3 * DAY, offset), 1..6),
        0..DAY,
    )
        .prop_map(|(first, changes, shift)| {
            let mut rows = vec![(i64::MIN, first)];
            let mut at = D2000 + 9_497 * DAY + 2 * DAY + shift;
            for (gap, o) in changes {
                at += gap;
                // Snap half of the changes onto a whole quarter hour so that midnights are hit exactly.
                let snapped = if gap % 2 == 0 {
                    at - at.rem_euclid(15 * MIN)
                } else {
                    at
                };
                rows.push((snapped.max(rows.last().unwrap().0 + 2 * H), o));
                at = rows.last().unwrap().0;
            }
            Table(rows)
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    /// Every day's range equals the oracle's (the supremum of the instants that read before its midnight), a skipped day
    /// has none, and consecutive days meet.
    #[test]
    fn day_bounds_equal_an_independent_oracle_in_generated_zones(zone in zone_strategy()) {
        let mut last_end: Option<i64> = None;
        for n in 0..24 {
            let (date, midnight) = nth(n);
            let from = oracle_start(&zone, midnight);
            let to = oracle_start(&zone, midnight + DAY);
            let want = (from < to).then_some((from, to));
            let got = day_bounds(&zone, date);
            prop_assert_eq!(got, want, "{:?} {:?}", date, zone);
            if let Some((f, t)) = got {
                if let Some(end) = last_end {
                    prop_assert_eq!(f, end, "days meet");
                }
                // The first instant reads this date or later; the one before reads an earlier date.
                prop_assert!(local_date(&zone, f).unwrap() >= date);
                prop_assert!(local_date(&zone, f - 1).unwrap() < date);
                prop_assert!(local_date(&zone, t - 1).unwrap() <= date || zone.offset_ms(t - 1) != zone.offset_ms(f));
                last_end = Some(t);
            }
        }
    }
}

/// Lord Howe 2026: +11 h, +10:30 from 2026-04-04T15:00Z, +11 h from 2026-10-03T15:30Z (02:00 local became 02:30).
fn lord_howe() -> Table {
    Table(vec![
        (i64::MIN, 11 * H),
        (1_775_314_800_000, 10 * H + 30 * MIN),
        (1_791_041_400_000, 11 * H),
    ])
}

/// `hour_ticks` claims its ticks are "the local whole hours ... as (utc ms, hour of the day)": every tick's instant reads
/// `HH:00:00` on the local clock, with `HH` the hour it carries. Checked on both of Lord Howe's half-hour change days.
#[test]
fn every_hour_tick_reads_its_own_whole_hour_on_a_half_hour_change_day() {
    let zone = lord_howe();
    for (y, m, d) in [(2026, 4, 5), (2026, 10, 4)] {
        let (from, to) = day_bounds(&zone, CivilDate::new(y, m, d).unwrap()).unwrap();
        for (at, hour) in hour_ticks(&zone, from, to, 1) {
            assert_eq!(
                local_clock(&zone, at).unwrap(),
                format!("{hour:02}:00:00"),
                "{y}-{m}-{d}: the tick at {at} labelled {hour}"
            );
        }
    }
}

/// The same check on whole-hour zones passes (a control: the oracle is right).
#[test]
fn every_hour_tick_reads_its_own_whole_hour_in_a_whole_hour_zone() {
    let helsinki = Table(vec![
        (i64::MIN, 2 * H),
        (1_774_746_000_000, 3 * H),
        (1_792_890_000_000, 2 * H),
    ]);
    for (y, m, d) in [(2026, 3, 29), (2026, 10, 25), (2026, 1, 15)] {
        let (from, to) = day_bounds(&helsinki, CivilDate::new(y, m, d).unwrap()).unwrap();
        for (at, hour) in hour_ticks(&helsinki, from, to, 1) {
            assert_eq!(
                local_clock(&helsinki, at).unwrap(),
                format!("{hour:02}:00:00")
            );
        }
    }
}

// ---- the selection --------------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Op {
    Press(i64),
    Drag(i64),
    Release,
    Key(&'static str, bool),
    Rebound(i64),
}

fn op() -> impl Strategy<Value = Op> {
    let ms = -2 * DAY..3 * DAY;
    prop_oneof![
        ms.clone().prop_map(Op::Press),
        ms.clone().prop_map(Op::Drag),
        Just(Op::Release),
        (
            prop::sample::select(vec![
                "ArrowLeft",
                "ArrowRight",
                "PageUp",
                "PageDown",
                "Home",
                "End",
                "Escape",
                "a",
            ]),
            any::<bool>()
        )
            .prop_map(|(k, s)| Op::Key(k, s)),
        (1..DAY).prop_map(Op::Rebound),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 3000, ..ProptestConfig::default() })]

    /// Whatever the user does, a picked range is inside the bounds, after its start, at most the cap, at whole seconds
    /// except at a bound, and not picked when the ends are less than the minimum apart.
    #[test]
    fn a_picked_range_always_keeps_the_invariants(
        start_off in 0..1000_i64,
        len in 2_000..DAY,
        ops in prop::collection::vec(op(), 1..40),
    ) {
        let start = D2000 + 9_497 * DAY + start_off;
        let mut b = Bounds::of_day(start, start + DAY, start + len).unwrap();
        let mut sel = Selection::at(&b, start);
        for o in ops {
            match o {
                Op::Press(ms) => sel = Selection::press(&b, start + ms),
                Op::Drag(ms) => sel = sel.drag(&b, start + ms),
                Op::Release => sel = sel.release(&b),
                Op::Key(k, shift) => {
                    let next = sel.key(&b, k, shift);
                    prop_assert_eq!(next.is_none(), k == "a");
                    if let Some(n) = next {
                        if k == "Escape" || !shift {
                            prop_assert!(!n.anchored(), "{} without Shift drops the selection", k);
                        }
                        sel = n;
                    }
                }
                // "now" moves on (the listing is read again).
                Op::Rebound(more) => {
                    b = Bounds::of_day(start, start + DAY, b.end_ms() + more).unwrap();
                }
            }
            prop_assert!(sel.head() >= b.start_ms() && sel.head() <= b.end_ms());
            if let Some(p) = sel.picked(&b) {
                prop_assert!(p.from_ms >= b.start_ms() && p.to_ms <= b.end_ms(), "{:?} {:?}", p, b);
                prop_assert!(p.from_ms < p.to_ms, "{:?}", p);
                prop_assert!(p.to_ms - p.from_ms <= MAX_RANGE_MS, "{:?}", p);
                prop_assert!(p.from_ms % 1000 == 0 || p.from_ms == b.start_ms(), "{:?} {:?}", p, b);
                prop_assert!(p.to_ms % 1000 == 0 || p.to_ms == b.end_ms(), "{:?} {:?}", p, b);
            }
        }
    }
}

#[test]
fn the_cap_is_exact_at_minus_one_exact_and_plus_one() {
    let start = D2000 + 9_497 * DAY;
    let b = Bounds::of_day(start, start + DAY, start + DAY).unwrap();
    let at = start + 10 * H;
    for (reach, capped) in [
        (MAX_RANGE_MS - 1000, false),
        (MAX_RANGE_MS, false),
        (MAX_RANGE_MS + 1, true),
    ] {
        for dir in [1, -1] {
            let s = Selection::press(&b, at).drag(&b, at + dir * reach);
            let p = s.picked(&b).unwrap();
            assert_eq!(p.capped, capped, "reach {reach} dir {dir}");
            assert_eq!(
                p.to_ms - p.from_ms,
                reach.min(MAX_RANGE_MS),
                "reach {reach}"
            );
        }
    }
    // A click is no selection, a second is.
    let click = Selection::press(&b, at).drag(&b, at + MIN_RANGE_MS - 1);
    assert_eq!(click.picked(&b), None);
    assert!(!click.release(&b).anchored());
    assert!(
        Selection::press(&b, at)
            .drag(&b, at + MIN_RANGE_MS)
            .picked(&b)
            .is_some()
    );
}

#[test]
fn shift_arrows_grow_from_the_cursor_and_stop_at_the_cap() {
    let start = D2000 + 9_497 * DAY;
    let b = Bounds::of_day(start, start + DAY, start + DAY).unwrap();
    let mut s = Selection::at(&b, start + 10 * H);
    for _ in 0..10 {
        s = s.key(&b, "ArrowRight", true).unwrap();
    }
    let p = s.picked(&b).unwrap();
    assert_eq!(
        (p.from_ms, p.to_ms),
        (start + 10 * H, start + 10 * H + MAX_RANGE_MS)
    );
    assert!(p.capped);
    // Back one: no longer capped, 4 minutes.
    let p = s.key(&b, "ArrowLeft", true).unwrap().picked(&b).unwrap();
    assert_eq!(p.to_ms - p.from_ms, 4 * MIN);
    assert!(!p.capped);
    // Shift+Home from late in the day is held at the cap backwards.
    let p = s.key(&b, "Home", true).unwrap().picked(&b).unwrap();
    assert_eq!(p.from_ms, start + 10 * H - MAX_RANGE_MS);
    assert_eq!(p.to_ms, start + 10 * H);
}

// ---- tiers and the archive 503 ---------------------------------------------------------------------------------------

fn seg(start: i64, end: i64, tier: StorageTier) -> Listed {
    Listed {
        recorded: Recorded {
            start_ms: start,
            end_ms: end,
        },
        tier,
    }
}

/// A range wholly inside a hot recording, touching no archive segment, does not "reach into the archive": a `503` with
/// no `Retry-After` to it must not be reported as the archive being unavailable. Here the archive segments either side of
/// a single hot segment are closer than the merge gap, so merging per tier makes one archive span across the hot one.
#[test]
fn a_hot_range_between_two_close_archive_segments_does_not_touch_the_archive() {
    let t = D2000 + 9_497 * DAY;
    let segments = [
        seg(t, t + 60_000, StorageTier::Archive),
        seg(t + 60_000, t + 62_000, StorageTier::Hot),
        seg(t + 64_000, t + 120_000, StorageTier::Archive),
    ];
    let spans = tier_spans(&segments);
    assert!(
        !touches_archive(&spans, t + 60_500, t + 61_500),
        "spans {spans:?}"
    );
}

#[test]
fn touching_the_archive_is_half_open_at_both_ends() {
    let t = D2000 + 9_497 * DAY;
    let spans = tier_spans(&[
        seg(t, t + 60_000, StorageTier::Hot),
        seg(t + 120_000, t + 180_000, StorageTier::Archive),
    ]);
    assert!(!touches_archive(&spans, t, t + 120_000));
    assert!(touches_archive(&spans, t, t + 120_001));
    assert!(!touches_archive(&spans, t + 180_000, t + 200_000));
    assert!(touches_archive(&spans, t + 179_999, t + 200_000));
    // Other is not the archive.
    let other = tier_spans(&[seg(t, t + 60_000, StorageTier::Other)]);
    assert!(!touches_archive(&other, t, t + 60_000));
}

#[test]
fn the_archive_refusal_is_only_a_503_without_retry_after_to_an_archive_range() {
    for status in [
        200_u16, 400, 401, 403, 404, 413, 422, 429, 500, 502, 503, 504,
    ] {
        for header in [None, Some(""), Some("5"), Some("junk")] {
            for touches in [false, true] {
                let want = (touches && status == 503 && header.is_none())
                    .then_some(Notice::ArchiveUnavailable);
                assert_eq!(
                    archive_refusal(touches, status, header),
                    want,
                    "{status} {header:?} {touches}"
                );
            }
        }
    }
    // span_too_long is the export's own notice; another 400 code is not.
    let refused = wardenlens_ui::stream::plan::answer(400, Some("span_too_long"), None);
    assert_eq!(
        export_notice(400, Some("span_too_long"), refused),
        Notice::SpanTooLong
    );
    let other = wardenlens_ui::stream::plan::answer(400, Some("empty_range"), None);
    assert_eq!(
        export_notice(400, Some("empty_range"), other),
        Notice::NoRecording
    );
}

// ---- paging -------------------------------------------------------------------------------------------------------

#[test]
fn paging_reads_at_most_the_bound_and_says_when_it_cut() {
    for pages_read in 1..=MAX_PAGES + 1 {
        for kept in [0, MAX_SEGMENTS - 1, MAX_SEGMENTS] {
            for has_next in [false, true] {
                for overflowed in [false, true] {
                    let got = paging(has_next, kept, overflowed, pages_read);
                    let want = if !has_next {
                        Paging::Done { cut: overflowed }
                    } else if kept >= MAX_SEGMENTS || pages_read >= MAX_PAGES {
                        Paging::Done { cut: true }
                    } else {
                        Paging::Next
                    };
                    assert_eq!(got, want, "{pages_read} {kept} {has_next} {overflowed}");
                    // Never another page past the bound.
                    if pages_read >= MAX_PAGES {
                        assert_ne!(got, Paging::Next);
                    }
                }
            }
        }
    }
}

// ---- export file name --------------------------------------------------------------------------------------------

#[test]
fn the_export_name_is_never_a_path_whatever_the_camera_id() {
    let from = 1_768_477_500_000; // 2026-01-15T11:45:00Z
    let to = from + 300_000;
    let long = "x".repeat(500);
    let ids: [&str; 14] = [
        "cam-1",
        "",
        ".",
        "..",
        "../../etc/passwd",
        "..\\..\\win",
        "a/b",
        "caméra",
        "\u{202e}gpj.exe",
        "nul\0byte",
        " spaced ",
        ".hidden",
        "CON",
        &long,
    ];
    for id in ids {
        let name = export_file_name(id, from, to).unwrap();
        assert!(
            !name.contains('/') && !name.contains('\\') && !name.contains('\0'),
            "{name}"
        );
        assert!(!name.starts_with('.'), "{name}");
        assert!(name.is_ascii(), "{name}");
        assert!(
            name.ends_with("-20260115T114500Z-20260115T115000Z.mp4"),
            "{name}"
        );
        assert!(name.len() <= 64 + 38, "{name}");
    }
    assert_eq!(
        export_file_name("cam-1", from, to).unwrap(),
        "cam-1-20260115T114500Z-20260115T115000Z.mp4"
    );
    assert_eq!(export_file_name("cam", D2000 - 1, to), None);
}

#[test]
fn page_notice_first_wrong_thing_wins() {
    use Load::{Failed, Loading, Ready};
    assert_eq!(
        page_notice(Loading, false, false, Failed, 0, true),
        PageNotice::Loading
    );
    assert_eq!(
        page_notice(Failed, true, true, Ready, 3, true),
        PageNotice::CamerasFailed
    );
    assert_eq!(
        page_notice(Ready, false, true, Loading, 0, false),
        PageNotice::NoCamera
    );
    assert_eq!(
        page_notice(Ready, true, false, Loading, 0, false),
        PageNotice::NoDay
    );
    assert_eq!(
        page_notice(Ready, true, true, Loading, 5, true),
        PageNotice::Loading
    );
    assert_eq!(
        page_notice(Ready, true, true, Failed, 0, false),
        PageNotice::Failed
    );
    assert_eq!(
        page_notice(Ready, true, true, Ready, 0, true),
        PageNotice::Partial
    );
    assert_eq!(
        page_notice(Ready, true, true, Ready, 0, false),
        PageNotice::Empty
    );
    assert_eq!(
        page_notice(Ready, true, true, Ready, 1, false),
        PageNotice::None
    );
}

/// What the page draws (every [`TICK_EVERY_HOURS`] hours) on Lord Howe's change days: each tick reads its own whole hour.
/// A control for the finding above: the page's own cadence does not reach the mislabelled half-hour ticks.
#[test]
fn the_pages_ticks_read_their_own_whole_hour_on_a_half_hour_change_day() {
    let zone = lord_howe();
    for (y, m, d) in [(2026, 4, 5), (2026, 10, 4)] {
        let (from, to) = day_bounds(&zone, CivilDate::new(y, m, d).unwrap()).unwrap();
        let ticks = hour_ticks(&zone, from, to, wardenlens_ui::archive::TICK_EVERY_HOURS);
        assert_ne!(ticks.len(), 0);
        for (at, hour) in ticks {
            assert_eq!(local_clock(&zone, at).unwrap(), format!("{hour:02}:00:00"));
        }
    }
}
