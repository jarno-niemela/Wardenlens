//! Tests of the pure playback module (task #309). Host only: the property tests need proptest, which is not a wasm32
//! dependency (see `Cargo.toml`).

#![expect(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::expect_used,
    reason = "test arithmetic on small bounded values; the oracles are written as plainly as possible on purpose"
)]

use proptest::prelude::*;

use super::*;

/// A `(from, to)` window, or none.
type Window = Option<(i64, i64)>;
/// An `(x, width)` rectangle.
type Rect = (u32, u32);
/// A segment map as read: `(media offset ms, wall ms)` per entry.
type MapEntries = Vec<(i64, i64)>;
use crate::stream::plan::{Why, answer};

/// The widths the view is built and shot at (task #285's matrix).
const WIDTHS: [u32; 5] = [360, 768, 1280, 1920, 2560];
/// 2026-01-15T12:00:00Z, the e2e world's start.
const NOON: i64 = 1_768_478_400_000;

fn axis(width: u32) -> Axis {
    Axis::new(NOON - WINDOW_MS, NOON, width).expect("a valid axis")
}

// ---- pixels and time ----

#[test]
fn a_degenerate_axis_is_refused() {
    let t = NOON;
    assert!(Axis::new(t, t, 100).is_none(), "empty span");
    assert!(Axis::new(t, t - 1, 100).is_none(), "reversed span");
    assert!(Axis::new(t - 10, t, 0).is_none(), "no width");
    assert!(Axis::new(MIN_WALL_MS - 1, t, 100).is_none(), "before 2000");
    assert!(Axis::new(t, MAX_WALL_MS + 1, 100).is_none(), "after 2099");
    assert!(
        Axis::new(MIN_WALL_MS, MAX_WALL_MS, 100).is_some(),
        "the whole range"
    );
}

#[test]
fn the_ends_of_the_axis_are_the_ends_of_the_window() {
    for w in WIDTHS {
        let a = axis(w);
        assert_eq!(a.px_to_ms(0.0), NOON - WINDOW_MS, "{w}");
        assert_eq!(a.px_to_ms(f64::from(w)), NOON, "{w}");
        assert!((a.ms_to_px(NOON - WINDOW_MS)).abs() < 1e-9, "{w}");
        assert!((a.ms_to_px(NOON) - f64::from(w)).abs() < 1e-9, "{w}");
    }
}

#[test]
fn positions_and_times_outside_the_axis_are_clamped_and_a_nan_is_the_start() {
    let a = axis(1280);
    let start = NOON - WINDOW_MS;
    for px in [-1.0, -1e300, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(a.px_to_ms(px), start, "{px}");
    }
    for px in [1280.5, 1e300, f64::INFINITY] {
        assert_eq!(a.px_to_ms(px), NOON, "{px}");
    }
    assert!((a.ms_to_px(start - 1) - 0.0).abs() < 1e-9);
    assert!((a.ms_to_px(i64::MIN) - 0.0).abs() < 1e-9);
    assert!((a.ms_to_px(NOON + 1) - 1280.0).abs() < 1e-9);
    assert!((a.ms_to_px(i64::MAX) - 1280.0).abs() < 1e-9);
}

#[test]
fn one_pixel_is_the_window_over_the_width() {
    assert_eq!(axis(360).ms_per_px(), 10_000);
    assert_eq!(axis(1280).ms_per_px(), 2_813);
    assert_eq!(axis(2560).ms_per_px(), 1_406);
    // Never zero, even for a span shorter than the width.
    let tiny = Axis::new(NOON, NOON + 1, 2560).expect("axis");
    assert_eq!(tiny.ms_per_px(), 1);
}

#[test]
fn rectangles_are_whole_pixels_inside_the_axis_and_never_thinner_than_the_minimum() {
    // An axis of 1000 pixels over 1000 s: one pixel is one second.
    let a = Axis::new(NOON, NOON + 1_000_000, 1000).expect("axis");
    let at = |s: i64| NOON + s * 1000;
    // (start s, end s, minimum) -> (x, width)
    let table: [(&str, i64, i64, u32, Rect); 9] = [
        ("a span", 100, 300, 2, (100, 200)),
        ("the whole axis", 0, 1000, 2, (0, 1000)),
        ("thinner than the minimum", 100, 100, 2, (100, 2)),
        ("one second long", 100, 101, 2, (100, 2)),
        ("at the right edge", 999, 1000, 2, (998, 2)),
        ("starting at the right edge", 1000, 1000, 2, (998, 2)),
        ("before the axis", -50, 10, 2, (0, 10)),
        ("after the axis", 990, 5000, 2, (990, 10)),
        ("a wider minimum", 500, 501, 6, (500, 6)),
    ];
    for (name, start, end, min, want) in table {
        assert_eq!(a.span_rect(at(start), at(end), min), want, "{name}");
    }
    // Rounded to the nearest pixel, half up.
    assert_eq!(a.whole_px(NOON + 499), 0);
    assert_eq!(a.whole_px(NOON + 500), 1);
    assert_eq!(a.whole_px(NOON + 1_000_000), 1000);
    assert_eq!(a.whole_px(i64::MAX), 1000);
    assert_eq!(a.whole_px(i64::MIN), 0);
    // A mark centred on its time, inside the axis.
    let marks: [(&str, i64, u32); 6] = [
        ("the middle", 500, 498),
        ("the start", 0, 0),
        ("one in", 1, 0),
        ("the end", 1000, 996),
        ("past the end", 5000, 996),
        ("before the start", -5, 0),
    ];
    for (name, s, want) in marks {
        assert_eq!(a.mark_x(at(s), 4), want, "{name}");
    }
    // An axis narrower than the mark: the mark starts at 0 and is clipped by the drawing.
    let narrow = Axis::new(NOON, NOON + 1000, 3).expect("axis");
    assert_eq!(narrow.mark_x(NOON + 500, 4), 0);
    assert_eq!(narrow.span_rect(NOON, NOON + 1000, 4), (0, 4));
}

proptest! {
    #[test]
    fn rectangles_stay_inside_the_axis_and_in_order(
        width in prop_oneof![Just(360_u32), Just(1000), Just(2560), 1_u32..=4000],
        a in 0_i64..=1_000_000,
        b in 0_i64..=1_000_000,
        min in 1_u32..=8,
    ) {
        let axis = Axis::new(NOON, NOON + 1_000_000, width).expect("axis");
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        let (x, w) = axis.span_rect(NOON + lo, NOON + hi, min);
        prop_assert!(w >= min);
        // Inside the axis whenever the axis can hold the minimum.
        if width >= min {
            prop_assert!(x + w <= width);
        }
        // Monotonic: a later start is not drawn further left.
        let (x2, _) = axis.span_rect(NOON + hi, NOON + hi, min);
        prop_assert!(x2 >= x);
        prop_assert!(axis.mark_x(NOON + lo, 4) <= axis.mark_x(NOON + hi, 4));
    }
}

/// The two mappings are monotonic and round-trip within one pixel at every supported width: every whole pixel and a
/// quarter step between (the pointer reports fractions at a zoom), then every millisecond sampled across the window.
#[test]
fn the_mapping_is_monotonic_and_round_trips_within_one_pixel_at_every_width() {
    for w in WIDTHS {
        let a = axis(w);
        let mut last_ms = i64::MIN;
        let steps = w * 4;
        for i in 0..=steps {
            let px = f64::from(i) / 4.0;
            let ms = a.px_to_ms(px);
            assert!(ms >= last_ms, "px_to_ms went back at {px} px, width {w}");
            last_ms = ms;
            assert!(
                (a.ms_to_px(ms) - px).abs() <= 1.0,
                "px {px} -> {ms} -> {} at width {w}",
                a.ms_to_px(ms)
            );
        }
        let mut last_px = f64::NEG_INFINITY;
        let mut ms = NOON - WINDOW_MS;
        while ms <= NOON {
            let px = a.ms_to_px(ms);
            assert!(px >= last_px, "ms_to_px went back at {ms}, width {w}");
            last_px = px;
            assert!(
                (a.px_to_ms(px) - ms).abs() <= a.ms_per_px(),
                "ms {ms} -> {px} px -> {} at width {w}",
                a.px_to_ms(px)
            );
            ms += 997;
        }
    }
}

/// The most a px -> ms -> px round trip can be off, for a window of `span` ms drawn `width` px wide. `px_to_ms` rounds
/// to a whole millisecond (at most half a millisecond of error), and a millisecond is `width / span` px, so the error
/// is at most `0.5 * width / span` px; when a millisecond is narrower than half a pixel, one pixel is the floor. The
/// `1e-6` is slack for f64 rounding.
fn round_trip_bound_px(span: i64, width: u32) -> f64 {
    (0.5 * f64::from(width) / span as f64).max(1.0) + 1e-6
}

#[test]
fn the_round_trip_bound_is_half_a_millisecond_in_pixels_on_a_tiny_window() {
    assert!((round_trip_bound_px(1, 4000) - 2000.0).abs() < 1e-3);
    assert!((round_trip_bound_px(8000, 4000) - 1.0).abs() < 1e-3);
    let a = Axis::new(MIN_WALL_MS, MIN_WALL_MS + 1, 360).expect("a valid axis");
    for i in 0..=360 {
        let p = f64::from(i);
        assert!((a.ms_to_px(a.px_to_ms(p)) - p).abs() <= round_trip_bound_px(1, 360));
    }
}

proptest! {
    #[test]
    fn the_mapping_holds_for_any_window_and_width(
        start in MIN_WALL_MS..(MAX_WALL_MS - 1_000_000_000),
        span in 1_i64..=1_000_000_000,
        width in prop_oneof![Just(360_u32), Just(768), Just(1280), Just(1920), Just(2560), 1_u32..=4000],
        frac_a in 0.0_f64..=1.0,
        frac_b in 0.0_f64..=1.0,
    ) {
        let a = Axis::new(start, start + span, width).expect("a valid axis");
        let (lo, hi) = if frac_a <= frac_b { (frac_a, frac_b) } else { (frac_b, frac_a) };
        let (p_lo, p_hi) = (lo * f64::from(width), hi * f64::from(width));
        // Monotonic.
        prop_assert!(a.px_to_ms(p_lo) <= a.px_to_ms(p_hi));
        prop_assert!(a.ms_to_px(a.px_to_ms(p_lo)) <= a.ms_to_px(a.px_to_ms(p_hi)) + 1e-6);
        // Inside the window.
        prop_assert!((start..=start + span).contains(&a.px_to_ms(p_lo)));
        // Round trip within half a millisecond (at least one pixel), and a millisecond back.
        prop_assert!((a.ms_to_px(a.px_to_ms(p_lo)) - p_lo).abs() <= round_trip_bound_px(span, width));
        let ms = start + (frac_a * span as f64) as i64;
        prop_assert!((a.px_to_ms(a.ms_to_px(ms)) - ms).abs() <= a.ms_per_px());
    }
}

// ---- spans ----

fn rec(start: i64, end: i64) -> Recorded {
    Recorded {
        start_ms: start,
        end_ms: end,
    }
}

fn span(start: i64, end: i64) -> Span {
    Span {
        start_ms: start,
        end_ms: end,
    }
}

#[test]
fn segments_merge_into_spans() {
    let g = MERGE_GAP_MS;
    let m = 100_000_i64;
    let table: Vec<(&str, Vec<Recorded>, Vec<Span>)> = vec![
        ("none", vec![], vec![]),
        ("one", vec![rec(0, m)], vec![span(0, m)]),
        (
            "touching",
            vec![rec(0, m), rec(m, 2 * m)],
            vec![span(0, 2 * m)],
        ),
        (
            "a small gap",
            vec![rec(0, m), rec(m + g, 2 * m)],
            vec![span(0, 2 * m)],
        ),
        (
            "a gap one past the tolerance",
            vec![rec(0, m), rec(m + 1 + g, 2 * m)],
            vec![span(0, m), span(m + 1 + g, 2 * m)],
        ),
        (
            "overlapping",
            vec![rec(0, 2 * m), rec(m, 3 * m)],
            vec![span(0, 3 * m)],
        ),
        (
            "contained",
            vec![rec(0, 10 * m), rec(m, 2 * m)],
            vec![span(0, 10 * m)],
        ),
        (
            "unsorted",
            vec![rec(5 * m, 6 * m), rec(0, m), rec(m, 2 * m)],
            vec![span(0, 2 * m), span(5 * m, 6 * m)],
        ),
        (
            "a reversed segment is dropped",
            vec![rec(100, 50), rec(0, 10)],
            vec![span(0, 10)],
        ),
        (
            "a zero-length segment is kept",
            vec![rec(7, 7)],
            vec![span(7, 7)],
        ),
        (
            "saturating",
            vec![rec(i64::MAX - 1, i64::MAX), rec(0, 1)],
            vec![span(0, 1), span(i64::MAX - 1, i64::MAX)],
        ),
    ];
    for (name, input, want) in table {
        assert_eq!(merge_spans(&input), want, "{name}");
    }
}

#[test]
fn a_position_is_on_a_span_or_plays_the_next_one() {
    let spans = [span(100, 200), span(400, 500)];
    let table: [(i64, Option<usize>, Option<i64>); 9] = [
        (50, None, Some(100)),
        (100, Some(0), Some(100)),
        (150, Some(0), Some(150)),
        (200, Some(0), Some(100)),
        (201, None, Some(400)),
        (399, None, Some(400)),
        (400, Some(1), Some(400)),
        (500, Some(1), Some(400)),
        (501, None, None),
    ];
    for (at, contained, plays) in table {
        assert_eq!(span_containing(&spans, at), contained, "containing {at}");
        assert_eq!(play_at_or_after(&spans, at), plays, "play from {at}");
    }
    assert_eq!(span_containing(&[], 5), None);
    assert_eq!(play_at_or_after(&[], 5), None);
}

#[test]
fn a_finished_clip_goes_on_to_the_next_recording_or_live() {
    let g = MERGE_GAP_MS;
    let spans = [span(100_000, 200_000), span(400_000, 500_000)];
    // (end of the clip, where it goes on)
    let table: [(&str, i64, Option<i64>); 10] = [
        ("inside the first span", 150_000, Some(150_001)),
        ("at the end of the first span", 200_000, Some(400_000)),
        (
            "one ms before the end of the first span",
            199_999,
            Some(400_000),
        ),
        ("in the gap", 300_000, Some(400_000)),
        (
            "inside the last span, well before its end",
            400_000,
            Some(400_001),
        ),
        (
            "one ms before the live margin",
            500_000 - g - 1,
            Some(500_000 - g),
        ),
        ("at the live margin", 500_000 - g, None),
        ("at the end of the last span", 500_000, None),
        ("after everything", 900_000, None),
        ("before everything", 1, Some(100_000)),
    ];
    for (name, end, want) in table {
        assert_eq!(continue_after(&spans, end), want, "{name}");
    }
    assert_eq!(continue_after(&[], 5), None, "no recordings: live");
}

#[test]
fn previous_and_next_segment() {
    let starts = [30_000, 0, 90_000, 60_000];
    let g = PREVIOUS_GRACE_MS;
    // (playhead, previous, next)
    let table: [(i64, Option<i64>, Option<i64>); 11] = [
        (-5, None, Some(0)),
        (0, None, Some(30_000)),
        (g, None, Some(30_000)),
        (g + 1, Some(0), Some(30_000)),
        (29_999, Some(0), Some(30_000)),
        (30_000, Some(0), Some(60_000)),
        (30_000 + g, Some(0), Some(60_000)),
        (30_000 + g + 1, Some(30_000), Some(60_000)),
        (89_999, Some(60_000), Some(90_000)),
        (90_000, Some(60_000), None),
        (i64::MAX, Some(90_000), None),
    ];
    for (at, prev, next) in table {
        assert_eq!(previous_start(&starts, at), prev, "previous of {at}");
        assert_eq!(next_start(&starts, at), next, "next of {at}");
    }
    assert_eq!(previous_start(&[], 5), None);
    assert_eq!(next_start(&[], 5), None);
    // Saturating at the minimum.
    assert_eq!(previous_start(&[i64::MIN], i64::MIN), None);
}

// ---- the clip request ----

#[test]
fn the_clip_window_is_a_minute_ending_no_later_than_now() {
    let now = NOON;
    let table: [(&str, i64, Window); 9] = [
        (
            "a minute fits",
            now - 120_000,
            Some((now - 120_000, now - 60_000)),
        ),
        (
            "exactly a minute before now",
            now - CLIP_SPAN_MS,
            Some((now - CLIP_SPAN_MS, now)),
        ),
        ("clamped to now", now - 10_000, Some((now - 10_000, now))),
        ("one ms before now", now - 1, Some((now - 1, now))),
        ("now itself is empty", now, None),
        ("the future", now + 1, None),
        ("before 2000", MIN_WALL_MS - 1, None),
        (
            "the first instant",
            MIN_WALL_MS,
            Some((MIN_WALL_MS, MIN_WALL_MS + CLIP_SPAN_MS)),
        ),
        ("negative", -5, None),
    ];
    for (name, from, want) in table {
        assert_eq!(clip_window(from, now), want, "{name}");
    }
    assert_eq!(clip_window(MAX_WALL_MS, i64::MAX), None, "after 2099");
    assert_eq!(
        clip_window(NOON, i64::MIN),
        None,
        "a clock before everything"
    );
}

// ---- date text ----

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm), the oracle for the loop-based formatter.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn from_text(text: &str) -> i64 {
    let n = |a: usize, b: usize| text[a..b].parse::<i64>().expect("digits");
    let days = days_from_civil(n(0, 4), n(5, 7), n(8, 10));
    ((days * 24 + n(11, 13)) * 60 + n(14, 16)) * 60_000 + n(17, 19) * 1000 + n(20, 23)
}

#[test]
fn dates_are_written_the_way_the_api_reads_them() {
    let table: [(i64, &str); 9] = [
        (MIN_WALL_MS, "2000-01-01T00:00:00.000Z"),
        (MIN_WALL_MS + 59_999, "2000-01-01T00:00:59.999Z"),
        (951_782_400_000, "2000-02-29T00:00:00.000Z"),
        (NOON, "2026-01-15T12:00:00.000Z"),
        (NOON + 1, "2026-01-15T12:00:00.001Z"),
        (1_709_164_800_000, "2024-02-29T00:00:00.000Z"),
        (1_709_251_199_999, "2024-02-29T23:59:59.999Z"),
        (4_070_908_800_000, "2099-01-01T00:00:00.000Z"),
        (MAX_WALL_MS - 1, "2099-12-31T23:59:59.999Z"),
    ];
    for (ms, text) in table {
        assert_eq!(rfc3339(ms).as_deref(), Some(text), "{ms}");
    }
    // 1900 and 2100 are not leap years in the table of month lengths; the range stops before 2100.
    assert_eq!(rfc3339(MIN_WALL_MS - 1), None);
    assert_eq!(rfc3339(MAX_WALL_MS), None);
    assert_eq!(rfc3339(i64::MIN), None);
    assert_eq!(rfc3339(i64::MAX), None);
    assert_eq!(rfc3339(-1), None);
}

#[test]
fn the_clock_text_is_hours_minutes_seconds_in_utc() {
    assert_eq!(clock_text(NOON).as_deref(), Some("12:00:00"));
    assert_eq!(clock_text(NOON + 3_723_999).as_deref(), Some("13:02:03"));
    assert_eq!(clock_text(MIN_WALL_MS - 1), None);
    assert_eq!(clock_text(MAX_WALL_MS), None);
}

proptest! {
    #[test]
    fn the_date_text_reads_back_to_the_same_instant_and_sorts_like_it(
        a in MIN_WALL_MS..MAX_WALL_MS,
        b in MIN_WALL_MS..MAX_WALL_MS,
    ) {
        let (ta, tb) = (rfc3339(a).expect("in range"), rfc3339(b).expect("in range"));
        prop_assert_eq!(ta.len(), 24);
        prop_assert_eq!(from_text(&ta), a);
        prop_assert_eq!(a.cmp(&b), ta.cmp(&tb));
    }
}

// ---- the clip's headers ----

#[test]
fn the_segment_map_is_read_strictly() {
    let long_ok = (0..32)
        .map(|i| format!("{i}@{}", NOON + i))
        .collect::<Vec<_>>()
        .join(",");
    let one_too_many = (0..33)
        .map(|i| format!("{i}@{}", NOON + i))
        .collect::<Vec<_>>()
        .join(",");
    let too_long = format!("0@{NOON},{}", "1".repeat(1030));
    let table: Vec<(&str, String, Option<MapEntries>)> = vec![
        ("one", "0@1768478400000".into(), Some(vec![(0, NOON)])),
        (
            "two",
            "0@1768478400000,60000@1768478520000".into(),
            Some(vec![(0, NOON), (60_000, NOON + 120_000)]),
        ),
        (
            "equal offsets and walls",
            "5@10,5@10".into(),
            Some(vec![(5, 10), (5, 10)]),
        ),
        (
            "32 entries",
            long_ok,
            Some((0..32).map(|i| (i, NOON + i)).collect()),
        ),
        ("33 entries", one_too_many, None),
        ("over 1 KiB", too_long, None),
        ("empty", String::new(), None),
        ("no at", "12".into(), None),
        ("two ats", "1@2@3".into(), None),
        ("a missing offset", "@5".into(), None),
        ("a missing wall", "5@".into(), None),
        ("a sign", "-1@5".into(), None),
        ("a plus", "+1@5".into(), None),
        ("a space", "1@ 5".into(), None),
        ("a hex number", "0x1@5".into(), None),
        ("a fraction", "1.5@5".into(), None),
        ("a trailing comma", "1@2,".into(), None),
        ("a leading comma", ",1@2".into(), None),
        ("offsets that go down", "10@5,9@6".into(), None),
        ("walls that go back", "1@10,2@9".into(), None),
        ("20 digits", "1@18446744073709551615".into(), None),
        ("past i64", "1@9223372036854775808".into(), None),
        ("a non-ascii digit", "1@\u{0665}".into(), None),
    ];
    for (name, text, want) in table {
        assert_eq!(parse_segment_map(&text), want, "{name}");
    }
}

/// The 1 KiB bound is on the text: exactly 1024 bytes is read, 1025 is not (ADR 0008 section 10).
#[test]
fn the_segment_map_bound_is_exactly_one_kib() {
    // 32 entries `<zeros>@<wall>` whose offsets (all 0) are zero-padded, at most 19 digits each, so that the whole text is
    // `total` bytes long.
    let build = |total: usize| {
        let wall = NOON.to_string();
        let base = 32 * (2 + wall.len()) + 31;
        let mut extra = total - base;
        let parts: Vec<String> = (0..32)
            .map(|_| {
                let pad = extra.min(18);
                extra -= pad;
                format!("{}@{wall}", "0".repeat(pad + 1))
            })
            .collect();
        assert_eq!(extra, 0, "the padding fits");
        parts.join(",")
    };
    let at = build(MAX_MAP_BYTES);
    assert_eq!(at.len(), MAX_MAP_BYTES);
    assert_eq!(parse_segment_map(&at).map(|m| m.len()), Some(32));
    let over = build(MAX_MAP_BYTES + 1);
    assert_eq!(over.len(), MAX_MAP_BYTES + 1);
    assert_eq!(parse_segment_map(&over), None);
}

#[test]
fn the_clip_headers_are_read_and_checked() {
    let s = NOON.to_string();
    let e = (NOON + 60_000).to_string();
    let ok = ClipInfo::parse(Some(&s), Some(&e), Some("0@1768478400000"));
    assert_eq!(
        ok,
        Some(ClipInfo {
            start_ms: NOON,
            end_ms: NOON + 60_000,
            map: vec![(0, NOON)],
        })
    );
    // A malformed or absent map is empty, not an error: the start and end still say where the clip is.
    for map in [None, Some("garbage"), Some("")] {
        let got = ClipInfo::parse(Some(&s), Some(&e), map).expect("clip info");
        assert!(got.map.is_empty(), "{map:?}");
    }
    let table: [(&str, Option<&str>, Option<&str>); 9] = [
        ("no start", None, Some(&e)),
        ("no end", Some(&s), None),
        ("end before start", Some(&e), Some(&s)),
        ("a start that is not a number", Some("soon"), Some(&e)),
        ("an end that is not a number", Some(&s), Some("-1")),
        ("a start before 2000", Some("5"), Some(&e)),
        ("an end after 2099", Some(&s), Some("4102444800001")),
        ("empty", Some(""), Some("")),
        (
            "a start of 20 digits",
            Some("00000000000000000001"),
            Some(&e),
        ),
    ];
    for (name, start, end) in table {
        assert_eq!(ClipInfo::parse(start, end, None), None, "{name}");
    }
    // Equal start and end is a clip of nothing but is well-formed.
    assert!(ClipInfo::parse(Some(&s), Some(&s), None).is_some());
}

#[test]
fn the_playhead_is_mapped_to_wall_time_through_the_segment_map() {
    let info = ClipInfo {
        start_ms: NOON,
        end_ms: NOON + 200_000,
        // Two segments; the second starts 100 s of wall time after the first ended (a gap that the contiguous media
        // time hides).
        map: vec![(0, NOON), (60_000, NOON + 160_000)],
    };
    let table: [(i64, i64); 7] = [
        (-1_000, NOON),
        (0, NOON),
        (1, NOON + 1),
        (59_999, NOON + 59_999),
        (60_000, NOON + 160_000),
        (75_500, NOON + 175_500),
        (i64::MAX, i64::MAX),
    ];
    for (media, want) in table {
        assert_eq!(info.wall_at(media), want, "media {media}");
    }
    // No map: the clip start plus the media time.
    let bare = ClipInfo {
        start_ms: NOON,
        end_ms: NOON + 10,
        map: vec![],
    };
    assert_eq!(bare.wall_at(2_500), NOON + 2_500);
    // A map entry that is earlier than the clip start (a header pair that disagree) never puts the playhead before the clip.
    let early = ClipInfo {
        start_ms: NOON,
        end_ms: NOON + 10,
        map: vec![(0, NOON - 5_000)],
    };
    assert_eq!(
        early.wall_at(1_000),
        NOON,
        "the playhead is not before the clip start"
    );
    assert_eq!(early.wall_at(9_000), NOON + 4_000);
    // A map whose first entry is later than the playhead is not used before it.
    let late = ClipInfo {
        start_ms: NOON,
        end_ms: NOON + 10,
        map: vec![(5_000, NOON + 5_000)],
    };
    assert_eq!(late.wall_at(1_000), NOON + 1_000);
}

// ---- speeds and notices ----

#[test]
fn the_speed_button_steps_through_every_speed_and_wraps() {
    let mut at = SPEEDS[0];
    let mut seen = vec![at];
    for _ in 0..SPEEDS.len() {
        at = next_speed(at);
        seen.push(at);
    }
    let mut want = SPEEDS.to_vec();
    want.push(SPEEDS[0]);
    assert_eq!(seen, want);
    // An unknown speed is real time.
    for odd in [0, 1, 999, 1001, u32::MAX] {
        assert_eq!(next_speed(odd), 1000, "{odd}");
    }
    assert!(SPEEDS.windows(2).all(|w| w[0] < w[1]), "slowest first");
    assert!(SPEEDS.contains(&1000));
}

#[test]
fn speeds_read_as_multiples() {
    let table: [(u32, &str); 6] = [
        (500, "0.5x"),
        (1000, "1x"),
        (1500, "1.5x"),
        (2000, "2x"),
        (4000, "4x"),
        (0, "0x"),
    ];
    for (p, text) in table {
        assert_eq!(speed_text(p), text, "{p}");
    }
}

#[test]
fn every_answer_to_a_clip_request_has_a_notice() {
    let a = |status: u16, code: Option<&str>| {
        let ans = answer(status, code, None);
        notice_for(status, code, ans)
    };
    let table: [(u16, Option<&str>, Notice); 19] = [
        (404, None, Notice::NoRecording),
        (404, Some("not_found"), Notice::NoRecording),
        (400, Some("empty_range"), Notice::NoRecording),
        (400, Some("span_too_long"), Notice::Unplayable),
        (400, None, Notice::Unplayable),
        (401, None, Notice::Failed),
        (403, None, Notice::Unplayable),
        (413, Some("clip_too_large"), Notice::TooLarge),
        (413, None, Notice::TooLarge),
        (425, None, Notice::NotIndexed),
        (425, Some("not_indexed"), Notice::NotIndexed),
        (422, Some("no_sync_start"), Notice::Unplayable),
        (429, None, Notice::Busy),
        (503, Some("connection_busy"), Notice::Busy),
        (503, None, Notice::Busy),
        (500, None, Notice::Failed),
        (502, None, Notice::Failed),
        (302, None, Notice::Failed),
        (204, None, Notice::Failed),
    ];
    for (status, code, want) in table {
        assert_eq!(a(status, code), want, "{status} {code:?}");
    }
}

#[test]
fn a_clip_is_asked_for_again_only_after_a_429_or_503_and_at_most_three_times() {
    let busy = |secs: u32| Answer::Retry { after_secs: secs };
    for retries in 0..=MAX_CLIP_RETRIES.saturating_add(2) {
        let allowed = retries < MAX_CLIP_RETRIES;
        for status in [429_u16, 503] {
            let got = retry_after_secs(status, busy(7), retries);
            assert_eq!(
                got,
                allowed.then_some(7),
                "{status} after {retries} repeats"
            );
        }
        // Retryable by the live player's table, but not for a clip: a server error and a timeout are final here.
        for status in [408_u16, 500, 502, 504, 302, 204] {
            assert_eq!(retry_after_secs(status, busy(7), retries), None, "{status}");
        }
        // Whatever the answer says, a final answer is not repeated.
        for reply in [
            Answer::Stream,
            Answer::UseWs,
            Answer::SessionEnded,
            Answer::Refused(Why::NotFound),
            Answer::Refused(Why::Unsupported),
            Answer::Refused(Why::Forbidden),
            Answer::Refused(Why::Rejected),
        ] {
            assert_eq!(retry_after_secs(503, reply, retries), None, "{reply:?}");
        }
    }
    assert_eq!(MAX_CLIP_RETRIES, 3);
    // The wait is the answer's own, which `answer` has already bounded.
    assert_eq!(
        retry_after_secs(429, answer(429, None, Some(9)), 0),
        Some(9)
    );
    assert_eq!(retry_after_secs(503, answer(503, None, None), 2), Some(5));
    assert_eq!(
        retry_after_secs(503, answer(503, None, Some(9999)), 0),
        Some(60)
    );
}

#[test]
fn a_declared_length_over_the_clip_cap_is_refused_before_a_byte_is_read() {
    let over = (MAX_CLIP_BYTES + 1).to_string();
    let at = MAX_CLIP_BYTES.to_string();
    let table: [(&str, Option<&str>, bool); 11] = [
        ("absent", None, false),
        ("zero", Some("0"), false),
        ("small", Some("27002"), false),
        ("exactly the cap", Some(&at), false),
        ("one over", Some(&over), true),
        ("far over", Some("9223372036854775807"), true),
        ("past u64", Some("99999999999999999999"), true),
        ("a sign", Some("-1"), false),
        ("a plus", Some("+999999999999"), false),
        ("text", Some("big"), false),
        ("empty", Some(""), false),
    ];
    for (name, header, want) in table {
        assert_eq!(declared_too_large(header), want, "{name}");
    }
    assert_eq!(MAX_CLIP_BYTES, 512 * 1024 * 1024);
}

#[test]
fn notices_have_distinct_attributes_and_the_text_is_there_exactly_when_something_is_wrong() {
    let all = [
        Notice::None,
        Notice::Loading,
        Notice::NoRecording,
        Notice::Busy,
        Notice::TooLarge,
        Notice::Unplayable,
        Notice::Failed,
    ];
    let attrs: std::collections::BTreeSet<&str> = all.iter().map(|n| n.attribute()).collect();
    assert_eq!(attrs.len(), all.len());
    for n in all {
        assert_eq!(n.text().is_none(), n == Notice::None, "{n:?}");
    }
}

// ---- the click agrees with the drawing (round 2) ----

/// One drawing unit in ms: the window over the drawing.
const UNIT_MS: i64 = WINDOW_MS / 1000;

#[test]
fn play_on_takes_the_slack_of_the_window_and_never_falls_back_to_the_next_span() {
    let spans = [span(10_000_000, 10_001_000), span(10_600_000, 10_700_000)];
    // The slack is the caller's: exact is on it, one more is a miss; and a gap click plays nothing (`play_from` plays the next).
    for slack in [0, 1_000, 259_200] {
        assert_eq!(
            play_on(&spans, 10_000_500, slack),
            Some(10_000_500),
            "inside, slack {slack}"
        );
        assert_eq!(
            play_on(&spans, 10_000_000 - slack, slack),
            Some(10_000_000),
            "exact {slack}"
        );
        assert_eq!(
            play_on(&spans, 10_000_000 - slack - 1, slack),
            None,
            "one past {slack}"
        );
        assert_eq!(
            play_on(&spans, 10_700_000 + slack + 1, slack),
            None,
            "past the last {slack}"
        );
    }
    assert_eq!(play_on(&spans, 10_300_000, 1_000), None, "a gap");
    assert_eq!(
        play_from(&spans, 10_300_000),
        Some(10_600_000),
        "play_from still falls forward"
    );
    assert_eq!(play_on(&[], 5, 1_000_000), None);
}

#[test]
fn a_click_within_the_slack_of_a_span_plays_that_span_from_a_time_inside_it() {
    let spans = [span(10_000_000, 10_001_000), span(10_600_000, 10_700_000)];
    let s0 = spans[0];
    // (click, what it plays): on the span, past either end within the slack, just out of reach, between, past the last.
    let table: [(&str, i64, Option<i64>); 12] = [
        ("inside a short span", 10_000_500, Some(10_000_500)),
        ("exactly the end", 10_001_000, Some(s0.start_ms)),
        (
            "slack past the end",
            s0.end_ms + CLICK_SLACK_MS,
            Some(s0.start_ms),
        ),
        (
            "one past the slack",
            s0.end_ms + CLICK_SLACK_MS + 1,
            Some(10_600_000),
        ),
        (
            "a unit past the end",
            s0.end_ms + UNIT_MS,
            Some(s0.start_ms),
        ),
        (
            "two and a half units past",
            s0.end_ms + UNIT_MS * 5 / 2,
            Some(s0.start_ms),
        ),
        (
            "before the start, in reach",
            s0.start_ms - UNIT_MS,
            Some(s0.start_ms),
        ),
        ("far before the first", 9_000_000, Some(s0.start_ms)),
        ("in the gap, nearer the next", 10_590_000, Some(10_600_000)),
        ("inside the next", 10_650_000, Some(10_650_000)),
        (
            "past the last, in reach",
            10_700_000 + CLICK_SLACK_MS,
            Some(10_700_000 - PLAY_TAIL_MS),
        ),
        (
            "past the last, out of reach",
            10_700_000 + CLICK_SLACK_MS + 1,
            None,
        ),
    ];
    for (name, at, want) in table {
        let from = play_from(&spans, at);
        assert_eq!(from, want, "{name}");
        // Every row that plays a span plays from before the span's end: the clip route is half-open.
        if let Some(f) = from
            && let Some(i) = spans.iter().position(|s| s.start_ms <= f && f <= s.end_ms)
        {
            assert!(f < spans[i].end_ms, "{name}: from {f} is the end");
        }
    }
    assert_eq!(play_from(&[], 5), None);
}

#[test]
fn of_two_spans_in_reach_the_nearer_wins_and_a_containing_span_beats_a_near_one() {
    // Two short spans 6 s apart (not merged: the gap is over MERGE_GAP_MS).
    let spans = [span(1_000_000, 1_001_000), span(1_007_000, 1_008_000)];
    assert_eq!(
        play_from(&spans, 1_002_000),
        Some(1_000_000),
        "nearer the first"
    );
    assert_eq!(
        play_from(&spans, 1_005_000),
        Some(1_007_000),
        "nearer the second"
    );
    // A tie goes to the earlier span.
    assert_eq!(play_from(&spans, 1_004_000), Some(1_000_000), "tie");
    // Inside the second wins over the first's slack.
    assert_eq!(play_from(&spans, 1_007_500), Some(1_007_500), "inside");
}

#[test]
fn every_click_on_a_drawn_rectangle_plays_that_span_at_every_width_and_position() {
    let draw = axis(DRAW_WIDTH);
    // Short and long spans, at the very start, the middle and the very end of the window.
    let lens = [0_i64, 1, 999, 1_000, 3_599, 3_600, 7_200, 60_000];
    let offsets = [
        0_i64,
        1,
        1_799_000,
        WINDOW_MS / 2,
        WINDOW_MS - 61_000,
        WINDOW_MS - 1_000,
    ];
    for len in lens {
        for offset in offsets {
            let s = span(NOON - WINDOW_MS + offset, NOON - WINDOW_MS + offset + len);
            let (x, w) = draw.span_rect(s.start_ms, s.end_ms, MIN_SPAN_UNITS);
            for width in WIDTHS {
                let click = axis(width);
                let scale = f64::from(width) / f64::from(DRAW_WIDTH);
                let first = (f64::from(x) * scale).ceil() as i64;
                let last = (f64::from(x + w) * scale).floor() as i64 - 1;
                for px in first..=last {
                    let ms = click.px_to_ms(px as f64 + 0.5);
                    let from = play_from(&[s], ms);
                    assert!(
                        from.is_some_and(|f| s.start_ms <= f && f <= s.end_ms),
                        "span {s:?} width {width} px {px} ms {ms}: {from:?}"
                    );
                }
            }
        }
    }
}

/// A model of the clip route's selection (`wardenlens-core` `clip::plan_clip`; ADR 0010 section 1 keeps this crate off
/// workspace crates, so the real planner is exercised by `crates/wardenlens-core/tests/clip_from_span_end_adversary_309.rs`
/// and this model is faithful to it): the range is `[from, to)` and a fragment `[start, end)`, `gop` ms long back to back
/// over each recording, is in the clip when `end > from && start < to`. The clip's start, or `None` (no recording).
fn serve_start(recordings: &[Span], gop: i64, from: i64, to: i64) -> Option<i64> {
    let mut first: Option<i64> = None;
    for r in recordings {
        let mut f = r.start_ms;
        while f < r.end_ms {
            let fe = (f + gop).min(r.end_ms);
            if fe > from && f < to {
                first = Some(first.map_or(f, |x: i64| x.min(f)));
            }
            f = fe;
        }
    }
    first
}

#[test]
fn every_click_on_a_drawn_rectangle_asks_for_a_clip_that_holds_the_span_clicked() {
    let draw = axis(DRAW_WIDTH);
    let lens = [1_i64, 999, 1_000, 3_599, 9_999, 10_000, 10_001, 60_000];
    let offsets = [
        0_i64,
        1,
        WINDOW_MS / 2,
        WINDOW_MS - 61_000,
        WINDOW_MS - 1_000,
    ];
    for len in lens {
        for offset in offsets {
            let sp = span(NOON - WINDOW_MS + offset, NOON - WINDOW_MS + offset + len);
            // The recording after it, 30 s on (not merged), must not be what a click on this span plays.
            let later = span(sp.end_ms + 30_000, sp.end_ms + 90_000);
            let spans = [sp, later];
            let (left, wide) = draw.span_rect(sp.start_ms, sp.end_ms, MIN_SPAN_UNITS);
            for width in WIDTHS {
                let click = axis(width);
                let scale = f64::from(width) / f64::from(DRAW_WIDTH);
                let first = (f64::from(left) * scale).ceil() as i64;
                let last = (f64::from(left + wide) * scale).floor() as i64 - 1;
                for px in first..=last {
                    let ms = click.px_to_ms(px as f64 + 0.5);
                    let from = play_from(&spans, ms).expect("a click on a drawn span plays");
                    assert!(
                        from < sp.end_ms,
                        "span {sp:?} width {width} px {px}: from {from}"
                    );
                    let (win_from, win_to) = clip_window(from, NOON).expect("a window");
                    for gop in [1_000, 10_000] {
                        let start = serve_start(&spans, gop, win_from, win_to);
                        assert!(
                            start.is_some_and(|c| c < sp.end_ms),
                            "span {sp:?} width {width} px {px} gop {gop}: clip starts at {start:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_span_shorter_than_the_tail_plays_from_its_start_and_a_longer_one_keeps_a_tail() {
    let long = span(1_000_000, 1_100_000);
    let tail = long.end_ms - PLAY_TAIL_MS;
    for (name, spans, at, want) in [
        (
            "short, at its end",
            [span(1_000_000, 1_001_000)],
            1_001_000,
            1_000_000,
        ),
        (
            "exactly the tail",
            [span(1_000_000, 1_000_000 + PLAY_TAIL_MS)],
            1_000_000 + PLAY_TAIL_MS,
            1_000_000,
        ),
        ("long, at its end", [long], long.end_ms, tail),
        ("long, past its end", [long], long.end_ms + 500, tail),
        (
            "long, inside the tail: the click is kept",
            [long],
            long.end_ms - 1,
            long.end_ms - 1,
        ),
        ("long, just before the tail", [long], tail - 1, tail - 1),
    ] {
        assert_eq!(play_from(&spans, at), Some(want), "{name}");
    }
    // `play_at_or_after` at the end: the tail; before the end: the time itself.
    assert_eq!(
        play_at_or_after(&[long], long.end_ms),
        Some(long.end_ms - PLAY_TAIL_MS)
    );
    assert_eq!(
        play_at_or_after(&[long], long.end_ms - 1),
        Some(long.end_ms - 1)
    );
    assert_eq!(play_at_or_after(&[span(5, 6)], 6), Some(5));
}

#[test]
fn an_arrow_left_at_a_span_start_goes_to_the_span_before_at_its_playable_tail() {
    let g = PREVIOUS_GRACE_MS;
    let long = span(100_000, 400_000);
    let short = span(500_000, 503_000);
    let b = span(600_000, 700_000);
    // (name, spans, here, direction, want)
    let table: [ArrowRow; 8] = [
        (
            "at the start, long span before",
            vec![long, b],
            b.start_ms,
            -1,
            Some(long.end_ms - PLAY_TAIL_MS),
        ),
        (
            "within the grace",
            vec![long, b],
            b.start_ms + g,
            -1,
            Some(long.end_ms - PLAY_TAIL_MS),
        ),
        (
            "one ms past the grace: a plain step into the gap",
            vec![long, b],
            b.start_ms + g + 1,
            -1,
            Some(b.start_ms),
        ),
        (
            "short span before: its start",
            vec![short, b],
            b.start_ms,
            -1,
            Some(short.start_ms),
        ),
        (
            "never the end of the one before",
            vec![long, b],
            b.start_ms,
            -1,
            Some(390_000),
        ),
        (
            "at the very first start: no move",
            vec![long, b],
            long.start_ms,
            -1,
            Some(long.start_ms),
        ),
        (
            "the key forward is unchanged",
            vec![long, b],
            b.start_ms,
            1,
            Some(b.start_ms + SEEK_STEP_MS),
        ),
        (
            "forward from the tail goes to the next span",
            vec![long, b],
            long.end_ms - 5_000,
            1,
            Some(b.start_ms),
        ),
    ];
    for (name, spans, here, dir, want) in table {
        let got = step_target(&spans, here, dir);
        assert_eq!(got, want, "{name}");
        if dir < 0 && here == b.start_ms {
            let prev_end = spans.first().map(|s| s.end_ms);
            assert!(
                got.is_none_or(|t| Some(t) != prev_end),
                "{name}: never the previous end"
            );
        }
    }
}

#[test]
fn a_retry_after_that_is_present_and_not_a_plain_number_up_to_a_minute_is_given_up_on() {
    let reply = |secs| answer(503, None, secs);
    // (raw header, what the wait is)
    let table: [(Option<&str>, Option<u32>); 16] = [
        (None, Some(5)),
        (Some("1"), Some(1)),
        (Some("0"), Some(1)),
        (Some("60"), Some(60)),
        (Some("060"), Some(60)),
        (Some("61"), None),
        (Some("999999999"), None),
        (Some("1000000000"), None),
        (Some("99999999999999999999"), None),
        (Some("Wed, 21 Oct 2026 07:28:00 GMT"), None),
        (Some(""), None),
        (Some("-1"), None),
        (Some("+5"), None),
        (Some("1.5"), None),
        (Some(" 5"), None),
        (Some("5s"), None),
    ];
    for (raw, want) in table {
        let secs = retry_header_secs(raw);
        assert_eq!(retry_wait_secs(503, reply(secs), 0, secs), want, "{raw:?}");
        // Given up is busy.
        if want.is_none() {
            assert_eq!(notice_for(503, None, reply(secs)), Notice::Busy, "{raw:?}");
        }
    }
}

#[test]
fn a_clip_with_a_content_encoding_other_than_identity_is_refused_before_it_is_read() {
    let table: [(Option<&str>, Option<Notice>); 10] = [
        (None, None),
        (Some("identity"), None),
        (Some("Identity"), None),
        (Some(" identity "), None),
        (Some("gzip"), Some(Notice::Failed)),
        (Some("br"), Some(Notice::Failed)),
        (Some("identity, gzip"), Some(Notice::Failed)),
        (Some(""), None),
        (Some("  "), None),
        (Some("deflate"), Some(Notice::Failed)),
    ];
    for (header, want) in table {
        assert_eq!(clip_encoding_refusal(header), want, "{header:?}");
    }
}

#[test]
fn a_gap_after_a_clip_is_still_crossed_to_the_next_span_not_pulled_back() {
    // `continue_after` must move forward whatever the click slack says.
    let spans = [span(1_000_000, 1_100_000), span(1_104_000, 1_200_000)];
    assert_eq!(continue_after(&spans, 1_100_000), Some(1_104_000));
    let far = [span(1_000_000, 1_100_000), span(1_300_000, 1_400_000)];
    assert_eq!(continue_after(&far, 1_100_000), Some(1_300_000));
}

#[test]
fn an_arrow_step_goes_ten_seconds_in_its_direction_and_never_the_wrong_way() {
    let spans = [span(100_000, 200_000), span(400_000, 500_000)];
    let table: [(&str, i64, i64, Option<i64>); 11] = [
        ("forward inside", 120_000, 1, Some(130_000)),
        ("forward to the end", 195_000, 1, Some(400_000)),
        ("forward off the last", 495_000, 1, None),
        (
            "forward onto a span end goes to the next span",
            190_000,
            1,
            Some(400_000),
        ),
        ("forward onto the last end: nothing", 490_000, 1, None),
        ("back inside", 150_000, -1, Some(140_000)),
        ("back lands in a gap, next start ahead", 310_000, -1, None),
        ("back before the first", 105_000, -1, Some(100_000)),
        ("back to the start exactly", 110_000, -1, Some(100_000)),
        ("forward from nothing recorded after", 600_000, 1, None),
        ("forward lands on the next start", 392_000, 1, Some(402_000)),
    ];
    for (name, here, dir, want) in table {
        assert_eq!(step_target(&spans, here, dir), want, "{name}");
    }
}

/// One row of the arrow-key table: name, spans, here, direction, target.
type ArrowRow = (&'static str, Vec<Span>, i64, i64, Option<i64>);

/// A model of the clip route: the clip starts at the start of the `gop`-long fragment holding `from`.
fn clip_start(from: i64, gop: i64, origin: i64) -> i64 {
    origin + (from - origin).div_euclid(gop) * gop
}

#[test]
fn the_seek_offset_inverts_the_playhead_for_every_map_shape() {
    let start = NOON;
    let plain = ClipInfo {
        start_ms: start,
        end_ms: start + 60_000,
        map: vec![],
    };
    let mapped = ClipInfo {
        start_ms: start,
        end_ms: start + 60_000,
        map: vec![(0, start), (20_000, start + 25_000)],
    };
    let table: [(&str, &ClipInfo, i64, Option<i64>); 11] = [
        ("before the clip", &plain, start - 1, None),
        ("at the start", &plain, start, None),
        ("one in", &plain, start + 1, Some(1)),
        ("middle", &plain, start + 30_000, Some(30_000)),
        ("last ms", &plain, start + 59_999, Some(59_999)),
        ("at the end", &plain, start + 60_000, None),
        ("past the end", &plain, start + 90_000, None),
        ("mapped, first segment", &mapped, start + 5_000, Some(5_000)),
        (
            "mapped, in the gap stays before the next segment",
            &mapped,
            start + 22_000,
            Some(20_000),
        ),
        (
            "mapped, second segment",
            &mapped,
            start + 30_000,
            Some(25_000),
        ),
        (
            "mapped, at the second segment's wall start",
            &mapped,
            start + 25_000,
            Some(20_000),
        ),
    ];
    for (name, info, from, want) in table {
        let got = seek_offset_ms(info, from);
        assert_eq!(got, want, "{name}");
        if let Some(offset) = got
            && info.map.is_empty()
        {
            assert_eq!(info.wall_at(offset), from, "{name}: round trip");
        }
    }
}

#[test]
fn with_the_seek_arrow_right_advances_for_a_long_gop_and_without_it_does_not() {
    for gop in [2_000_i64, 10_000, 30_000] {
        let spans = [span(NOON - 1_800_000, NOON - 60_000)];
        let mut here = NOON - 1_700_123;
        let mut moves = 0;
        for _ in 0..8 {
            let Some(from) = step_target(&spans, here, 1) else {
                break;
            };
            let start = clip_start(from, gop, NOON - 1_800_000);
            let info = ClipInfo {
                start_ms: start,
                end_ms: start + 60_000,
                map: vec![],
            };
            // The playhead after load: with the seek, the time asked for; without it, the clip start.
            let seeked = seek_offset_ms(&info, from).map_or(start, |o| info.wall_at(o));
            let unseeked = start;
            assert_eq!(seeked, from, "gop {gop}: the playhead starts where asked");
            assert!(
                seeked > here,
                "gop {gop}: the key advanced from {here} to {seeked}"
            );
            if gop >= SEEK_STEP_MS {
                assert!(unseeked <= here + SEEK_STEP_MS, "model");
            }
            if gop >= 2 * SEEK_STEP_MS && unseeked <= here {
                moves += 1;
            }
            here = seeked;
        }
        if gop >= 2 * SEEK_STEP_MS {
            assert!(
                moves > 0,
                "gop {gop}: without the seek the playhead stalls at least once"
            );
        }
    }
}

#[test]
fn a_clip_without_a_plain_length_is_refused_and_one_over_the_cap_is_too_large() {
    let at = MAX_CLIP_BYTES.to_string();
    let over = (MAX_CLIP_BYTES + 1).to_string();
    let table: [(&str, Option<&str>, Option<Notice>); 12] = [
        ("absent", None, Some(Notice::Failed)),
        ("empty", Some(""), Some(Notice::Failed)),
        ("text", Some("big"), Some(Notice::Failed)),
        ("a sign", Some("-1"), Some(Notice::Failed)),
        ("a plus", Some("+5"), Some(Notice::Failed)),
        ("a list", Some("5, 5"), Some(Notice::Failed)),
        ("hex", Some("0x10"), Some(Notice::Failed)),
        ("zero", Some("0"), None),
        ("small", Some("27002"), None),
        ("exactly the cap", Some(&at), None),
        ("one over", Some(&over), Some(Notice::TooLarge)),
        (
            "past u64",
            Some("99999999999999999999"),
            Some(Notice::TooLarge),
        ),
    ];
    for (name, header, want) in table {
        assert_eq!(clip_length_refusal(header), want, "{name}");
    }
}

#[test]
fn a_retry_after_over_a_minute_is_given_up_and_one_up_to_it_is_waited_out() {
    let status = 503;
    for retries in 0..=MAX_CLIP_RETRIES.saturating_add(1) {
        let allowed = retries < MAX_CLIP_RETRIES;
        for (raw, want) in [
            (None, Some(5)),
            (Some(1), Some(1)),
            (Some(60), Some(60)),
            (Some(61), None),
            (Some(999_999_999), None),
            (Some(u32::MAX), None),
        ] {
            let reply = answer(status, None, raw);
            assert_eq!(
                retry_wait_secs(status, reply, retries, raw),
                if allowed { want } else { None },
                "raw {raw:?} after {retries}"
            );
        }
    }
    // Given up means busy.
    let reply = answer(429, None, Some(61));
    assert_eq!(retry_wait_secs(429, reply, 0, Some(61)), None);
    assert_eq!(notice_for(429, None, reply), Notice::Busy);
    assert_eq!(MAX_RETRY_WAIT_SECS, 60);
    assert_eq!(DOWNLOAD_URL_LIFETIME_MS, 60_000);
}

#[test]
fn a_control_forces_a_load_only_when_the_address_would_not_change() {
    // (target, the address's time now, forced): a target equal to where the address already is changes nothing in the
    // router, so the load must be asked for explicitly; a different target, or going live, loads (or clears) through the
    // address.
    let table: [(Option<i64>, Option<i64>, bool); 6] = [
        (Some(5), Some(5), true),
        (Some(5), Some(6), false),
        (Some(5), None, false),
        (None, Some(5), false),
        (None, None, false),
        (Some(0), Some(0), true),
    ];
    for (target, at, want) in table {
        assert_eq!(reload_needed(target, at), want, "{target:?} {at:?}");
    }
}

// ---- the export of the Archive page (task #310) ----

#[test]
fn an_export_says_so_when_the_range_is_over_the_servers_cap_and_is_otherwise_a_clip_request() {
    for (status, code) in [
        (404_u16, None),
        (404, Some("not_found")),
        (400, Some("empty_range")),
        (400, None),
        (401, None),
        (403, None),
        (413, Some("clip_too_large")),
        (422, Some("no_sync_start")),
        (429, None),
        (503, None),
        (503, Some("connection_busy")),
        (500, None),
        (302, None),
    ] {
        let reply = answer(status, code, None);
        assert_eq!(
            export_notice(status, code, reply),
            notice_for(status, code, reply),
            "{status} {code:?}"
        );
    }
    let reply = answer(400, Some("span_too_long"), None);
    assert_eq!(
        export_notice(400, Some("span_too_long"), reply),
        Notice::SpanTooLong
    );
    // The player's own table is unchanged: that answer is "cannot be played" there.
    assert_eq!(
        notice_for(400, Some("span_too_long"), reply),
        Notice::Unplayable
    );
    // Only a `400` with that code.
    for status in [404_u16, 413, 422, 500, 503] {
        let reply = answer(status, Some("span_too_long"), None);
        assert_ne!(
            export_notice(status, Some("span_too_long"), reply),
            Notice::SpanTooLong,
            "{status}"
        );
    }
}

#[test]
fn a_503_is_the_archive_only_without_a_retry_after() {
    for (status, header, want) in [
        (503_u16, None, true),
        (503, Some("5"), false),
        (503, Some(""), false),
        (503, Some("Wed, 21 Oct 2026 07:28:00 GMT"), false),
        (429, None, false),
        (500, None, false),
        (502, None, false),
        (404, None, false),
        (200, None, false),
    ] {
        assert_eq!(
            is_archive_unavailable(status, header),
            want,
            "{status} {header:?}"
        );
    }
}

#[test]
fn the_export_notices_are_distinct_from_every_other_and_say_something() {
    let all = [
        Notice::None,
        Notice::Loading,
        Notice::NoRecording,
        Notice::Busy,
        Notice::TooLarge,
        Notice::Unplayable,
        Notice::Failed,
        Notice::ArchiveUnavailable,
        Notice::SpanTooLong,
    ];
    let attrs: std::collections::BTreeSet<&str> = all.iter().map(|n| n.attribute()).collect();
    assert_eq!(attrs.len(), all.len());
    assert_eq!(
        Notice::ArchiveUnavailable.attribute(),
        "archive-unavailable"
    );
    assert_eq!(Notice::SpanTooLong.attribute(), "span-too-long");
    let texts: std::collections::BTreeSet<&str> = all.iter().filter_map(|n| n.text()).collect();
    assert_eq!(texts.len(), all.len() - 1, "a text each, none for None");
    assert!(
        Notice::ArchiveUnavailable
            .text()
            .is_some_and(|t| t.contains("archive"))
    );
    assert!(
        Notice::SpanTooLong
            .text()
            .is_some_and(|t| t.contains("shorter"))
    );
}

#[test]
fn the_archive_notice_needs_a_range_in_the_archive_and_a_bare_503() {
    for touches in [false, true] {
        for (status, header) in [
            (503_u16, None),
            (503, Some("5")),
            (429, None),
            (404, None),
            (500, None),
        ] {
            let want = (touches && status == 503 && header.is_none())
                .then_some(Notice::ArchiveUnavailable);
            assert_eq!(
                archive_refusal(touches, status, header),
                want,
                "{touches} {status} {header:?}"
            );
        }
    }
}

#[test]
fn the_listing_is_read_until_it_ends_or_a_bound_and_a_bound_says_it_cut_the_listing() {
    // The pages bound: the page that is the MAX_PAGES-th is the last read; -1, exact, +1.
    for (pages_read, has_next, want) in [
        (1, true, Paging::Next),
        (MAX_PAGES - 1, true, Paging::Next),
        (MAX_PAGES, true, Paging::Done { cut: true }),
        (MAX_PAGES + 1, true, Paging::Done { cut: true }),
        (1, false, Paging::Done { cut: false }),
        (MAX_PAGES, false, Paging::Done { cut: false }),
    ] {
        assert_eq!(
            paging(has_next, 10, false, pages_read),
            want,
            "{pages_read} {has_next}"
        );
    }
    // The segments bound.
    for (kept, has_next, overflowed, want) in [
        (MAX_SEGMENTS - 1, true, false, Paging::Next),
        (MAX_SEGMENTS, true, false, Paging::Done { cut: true }),
        (MAX_SEGMENTS, false, false, Paging::Done { cut: false }),
        (MAX_SEGMENTS, false, true, Paging::Done { cut: true }),
        (MAX_SEGMENTS, true, true, Paging::Done { cut: true }),
        (0, false, false, Paging::Done { cut: false }),
    ] {
        assert_eq!(
            paging(has_next, kept, overflowed, 1),
            want,
            "{kept} {has_next} {overflowed}"
        );
    }
}
