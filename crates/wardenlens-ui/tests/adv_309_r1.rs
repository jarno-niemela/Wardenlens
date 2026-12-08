//! Adversary round 1 for #309: the pure half of recorded playback (`timeline`, `routes::playback_time`), public API
//! only. Synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use proptest::prelude::*;
use wardenlens_ui::routes::{playback_path, playback_time};
use wardenlens_ui::stream::plan::answer;
use wardenlens_ui::timeline::{
    Axis, CLIP_SPAN_MS, ClipInfo, MAX_CLIP_BYTES, MAX_WALL_MS, MERGE_GAP_MS, MIN_WALL_MS, Notice,
    Recorded, Span, WINDOW_MS, clip_window, continue_after, declared_too_large, merge_spans,
    notice_for, parse_segment_map, play_from, retry_after_secs, rfc3339,
};

/// The drawing width the page uses for the timeline's `viewBox` (`recorded.rs` `DRAW_WIDTH`).
const DRAW_WIDTH: u32 = 1000;
/// The narrowest drawn span, drawing units (`recorded.rs` `MIN_SPAN_UNITS`).
const MIN_SPAN_UNITS: u32 = 2;
const T0: i64 = 1_768_478_400_000;

// ---- a click on what is drawn plays what is drawn ---------------------------------------------------------------

/// `recorded.rs` draws each span as `Axis::new(window, 1000).span_rect(span, 2)` in a `viewBox` of 1000 units that the
/// SVG stretches to the element's CSS width, and maps a click with `Axis::new(window, css_width).px_to_ms(x)` and then
/// `play_from`. The doc of `span_rect` says a recording shorter than a pixel "stays visible and clickable". So a click
/// anywhere on the drawn rectangle of the **last** span must play something from that span, not nothing.
#[test]
fn a_click_anywhere_on_a_short_last_span_plays_it() {
    let (start, end) = (T0 - WINDOW_MS, T0);
    let draw = Axis::new(start, end, DRAW_WIDTH).expect("axis");
    // A one-second recording half-way through the hour: under one drawing unit (3.6 s).
    let s = Span {
        start_ms: start + WINDOW_MS / 2,
        end_ms: start + WINDOW_MS / 2 + 1_000,
    };
    let spans = [s];
    let mut misses = Vec::new();
    for css_width in [360_u32, 768, 1280, 1920, 2560] {
        let click = Axis::new(start, end, css_width).expect("axis");
        let (x, w) = draw.span_rect(s.start_ms, s.end_ms, MIN_SPAN_UNITS);
        let scale = f64::from(css_width) / f64::from(DRAW_WIDTH);
        // Every whole CSS pixel whose centre is on the drawn rectangle.
        let first = (f64::from(x) * scale).ceil() as i64;
        let last = (f64::from(x + w) * scale).floor() as i64 - 1;
        for px in first..=last {
            let ms = click.px_to_ms(px as f64 + 0.5);
            if play_from(&spans, ms).is_none() {
                misses.push((css_width, px, ms - s.end_ms));
            }
        }
    }
    assert!(
        misses.is_empty(),
        "clicks on the drawn rectangle that play nothing (width, css px, ms after the span end): {misses:?}"
    );
}

/// The same with a later span: a click on the drawn rectangle of a short recording must not jump to a different,
/// later recording.
#[test]
fn a_click_on_a_short_span_does_not_play_the_next_one() {
    let (start, end) = (T0 - WINDOW_MS, T0);
    let draw = Axis::new(start, end, DRAW_WIDTH).expect("axis");
    let s = Span {
        start_ms: start + WINDOW_MS / 2,
        end_ms: start + WINDOW_MS / 2 + 1_000,
    };
    let later = Span {
        start_ms: start + WINDOW_MS / 2 + 600_000,
        end_ms: start + WINDOW_MS / 2 + 700_000,
    };
    let spans = [s, later];
    let mut wrong = Vec::new();
    for css_width in [360_u32, 768, 1280, 1920, 2560] {
        let click = Axis::new(start, end, css_width).expect("axis");
        let (x, w) = draw.span_rect(s.start_ms, s.end_ms, MIN_SPAN_UNITS);
        let scale = f64::from(css_width) / f64::from(DRAW_WIDTH);
        let first = (f64::from(x) * scale).ceil() as i64;
        let last = (f64::from(x + w) * scale).floor() as i64 - 1;
        for px in first..=last {
            let ms = click.px_to_ms(px as f64 + 0.5);
            if let Some(from) = play_from(&spans, ms)
                && from > s.end_ms
            {
                wrong.push((css_width, px, from));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "clicks on the short span's rectangle that play the later span (width, css px, from): {wrong:?}"
    );
}

proptest! {
    /// For an ordinary span (several drawing units wide), the click on any CSS pixel inside the drawn rectangle plays
    /// from inside that span. Control for the two tests above: rounding alone gives at most half a unit of slack.
    #[test]
    fn a_click_inside_a_wide_drawn_span_plays_that_span(
        offset in 0_i64..(WINDOW_MS - 120_000),
        len in 60_000_i64..120_000,
        css_width in prop::sample::select(vec![360_u32, 768, 1280, 1920, 2560]),
    ) {
        let (start, end) = (T0 - WINDOW_MS, T0);
        let draw = Axis::new(start, end, DRAW_WIDTH).expect("axis");
        let click = Axis::new(start, end, css_width).expect("axis");
        let s = Span { start_ms: start + offset, end_ms: start + offset + len };
        let (x, w) = draw.span_rect(s.start_ms, s.end_ms, MIN_SPAN_UNITS);
        let scale = f64::from(css_width) / f64::from(DRAW_WIDTH);
        // Stay one CSS pixel inside the rectangle: the edges are within rounding of the span ends.
        let first = (f64::from(x) * scale).ceil() as i64 + 1;
        let last = (f64::from(x + w) * scale).floor() as i64 - 2;
        for px in first..=last {
            let ms = click.px_to_ms(px as f64 + 0.5);
            let from = play_from(&[s], ms);
            prop_assert!(from.is_some_and(|f| f >= s.start_ms && f <= s.end_ms), "px {px} -> {ms} -> {from:?}");
        }
    }
}

// ---- following a recording to its end -----------------------------------------------------------------------------

/// A model of the clip route over back-to-back fragments of `gop` ms: whole fragments that overlap `from..to` (the first
/// can start before `from`, the last end after `to`), or `None` (no recording, 404).
fn serve(segments: &[(i64, i64)], gop: i64, from: i64, to: i64) -> Option<(i64, i64)> {
    let mut first: Option<i64> = None;
    let mut last: Option<i64> = None;
    for &(s, e) in segments {
        let mut f = s;
        while f < e {
            let fe = (f + gop).min(e);
            if fe > from && f < to {
                first = Some(first.map_or(f, |x: i64| x.min(f)));
                last = Some(last.map_or(fe, |x: i64| x.max(fe)));
            }
            f = fe;
        }
    }
    first.zip(last)
}

/// Plays from `click` and follows `continue_after` like the `ended` handler, with the clip route modelled by `serve`.
/// Returns the clips played and whether it went live.
fn follow(segments: &[(i64, i64)], gop: i64, click: i64, now: i64) -> (Vec<(i64, i64)>, bool) {
    let recorded: Vec<Recorded> = segments
        .iter()
        .map(|&(s, e)| Recorded {
            start_ms: s,
            end_ms: e,
        })
        .collect();
    let spans = merge_spans(&recorded);
    let mut played = Vec::new();
    let Some(mut at) = play_from(&spans, click) else {
        return (played, true);
    };
    for _ in 0..10_000 {
        let Some((from, to)) = clip_window(at, now) else {
            return (played, false);
        };
        let Some(clip) = serve(segments, gop, from, to) else {
            return (played, false);
        };
        played.push(clip);
        match continue_after(&spans, clip.1) {
            Some(next) => {
                assert!(
                    next > at,
                    "continuing went from {at} to {next}: no progress"
                );
                at = next;
            }
            None => return (played, true),
        }
    }
    panic!("playback never ended");
}

proptest! {
    /// Over many clips: playback started on a recording plays every recorded millisecond after the click (but the last
    /// `MERGE_GAP_MS` of the last span, the live margin), never asks for the same clip twice, and ends live.
    #[test]
    fn following_recordings_covers_them_all_and_ends_live(
        lens in prop::collection::vec((1_i64..400, 0_i64..20), 1..12),
        gop_s in 1_i64..6,
        click_frac in 0.0_f64..1.0,
    ) {
        let gop = gop_s * 1000;
        let mut segments = Vec::new();
        let mut t = T0 - 2 * WINDOW_MS;
        for (len_s, gap_s) in lens {
            let s = t + gap_s * 1000;
            let e = s + len_s * 1000;
            segments.push((s, e));
            t = e;
        }
        let now = t + 1;
        let first = segments[0].0;
        let click = first + ((t - first) as f64 * click_frac) as i64;
        let (played, live) = follow(&segments, gop, click, now);
        prop_assert!(live, "did not end live: {played:?}");
        // Every whole second recorded after the click and before the live margin was in some clip.
        let last_end = segments.last().expect("one").1;
        for &(s, e) in &segments {
            let mut ms = s.max(click);
            while ms < e && ms < last_end - MERGE_GAP_MS {
                prop_assert!(
                    played.iter().any(|&(a, b)| a <= ms && ms < b),
                    "{ms} never played; clips {played:?}, segments {segments:?}"
                );
                ms += 1000;
            }
        }
        let mut seen = std::collections::HashSet::new();
        for c in &played {
            prop_assert!(seen.insert(*c), "clip {c:?} asked for twice");
        }
    }
}

// ---- the address -------------------------------------------------------------------------------------------------

proptest! {
    /// Anything `playback_time` accepts is exactly `t=<the number>` with or without one leading `?`: one canonical
    /// form per time.
    #[test]
    fn playback_time_accepts_only_the_canonical_text(text in "\\??t=[0-9+\\-.eE%&tT=]{0,20}") {
        if let Some(ms) = playback_time(&text) {
            let bare = text.strip_prefix('?').unwrap_or(&text);
            prop_assert_eq!(bare, format!("t={ms}"));
        }
    }

    #[test]
    fn every_time_in_range_round_trips_through_the_address(ms in MIN_WALL_MS..MAX_WALL_MS) {
        let path = playback_path("cam-1", ms).expect("a path");
        let (_, query) = path.split_once('?').expect("query");
        prop_assert_eq!(playback_time(query), Some(ms));
        prop_assert_eq!(playback_time(&format!("?{query}")), Some(ms));
    }

    #[test]
    fn playback_time_never_panics(text in "\\PC{0,40}") {
        let _ = playback_time(&text);
    }
}

#[test]
fn playback_time_edge_forms() {
    // Every one of these is not exactly `t=<canonical>`.
    let bad = [
        "t=1768478400000\0",
        "t=1768478400000\r\n",
        "t=\u{FF11}768478400000",
        "t=1768478400000#",
        "t=1768478400000;",
        "&t=1768478400000",
        "?&t=1768478400000",
        "t==1768478400000",
        "t=1768478400000=",
        "%74=1768478400000",
    ];
    for s in bad {
        assert_eq!(playback_time(s), None, "{s:?}");
    }
    assert_eq!(playback_time("t=946684800000"), Some(MIN_WALL_MS));
    assert_eq!(playback_time("t=4102444799999"), Some(MAX_WALL_MS - 1));
}

// ---- the clip request ---------------------------------------------------------------------------------------------

proptest! {
    /// The window is never empty, never after now, never longer than the span, and the server cap (300 s) holds; its
    /// text reads back in order.
    #[test]
    fn the_clip_window_is_always_one_the_server_takes(
        from in (MIN_WALL_MS - 10)..(MAX_WALL_MS + 10),
        ahead in -10_i64..200_000,
    ) {
        let now = from.saturating_add(ahead);
        match clip_window(from, now) {
            None => prop_assert!(from >= now || !(MIN_WALL_MS..MAX_WALL_MS).contains(&from)),
            Some((f, t)) => {
                prop_assert_eq!(f, from);
                prop_assert!(f < t && t <= now && t - f <= CLIP_SPAN_MS && t - f <= 300_000);
                if t < MAX_WALL_MS {
                    let (a, b) = (rfc3339(f).expect("from text"), rfc3339(t).expect("to text"));
                    prop_assert!(a < b);
                } else {
                    // `to` at the very end of the range has no text: the page would refuse a clip it could ask for.
                    prop_assert!(rfc3339(t).is_none());
                }
            }
        }
    }
}

// ---- spans --------------------------------------------------------------------------------------------------------

proptest! {
    /// `merge_spans` against a naive oracle: a millisecond is in some span iff it is in some (well-formed) segment or in
    /// a gap of at most `MERGE_GAP_MS` between two; spans are sorted, disjoint and separated by more than the gap.
    #[test]
    fn merge_spans_matches_a_naive_oracle(
        segs in prop::collection::vec((0_i64..200, 0_i64..30), 0..20),
    ) {
        let recorded: Vec<Recorded> = segs
            .iter()
            .map(|&(s, l)| Recorded { start_ms: T0 + s * 1000, end_ms: T0 + (s + l) * 1000 })
            .collect();
        let spans = merge_spans(&recorded);
        for w in spans.windows(2) {
            prop_assert!(w[0].end_ms + MERGE_GAP_MS < w[1].start_ms, "{spans:?}");
        }
        for r in &recorded {
            prop_assert!(spans.iter().any(|s| s.start_ms <= r.start_ms && r.end_ms <= s.end_ms));
        }
        for s in &spans {
            prop_assert!(recorded.iter().any(|r| r.start_ms == s.start_ms));
            prop_assert!(recorded.iter().any(|r| r.end_ms == s.end_ms));
        }
    }
}

// ---- headers ------------------------------------------------------------------------------------------------------

#[test]
fn declared_length_boundaries() {
    let cap = MAX_CLIP_BYTES.to_string();
    let over = (MAX_CLIP_BYTES + 1).to_string();
    let table: [(Option<&str>, bool); 10] = [
        (None, false),
        (Some(""), false),
        (Some("0"), false),
        (Some(cap.as_str()), false),
        (Some(over.as_str()), true),
        (Some("0000000000000000000000536870913"), true),
        (Some("00000000000000000000000000000001"), false),
        (Some("18446744073709551616"), true),
        (Some("99999999999999999999999999999999999"), true),
        (Some("1e9"), false),
    ];
    for (v, want) in table {
        assert_eq!(declared_too_large(v), want, "{v:?}");
    }
}

#[test]
fn retries_stop_after_three_and_only_for_429_and_503() {
    for status in [429_u16, 503] {
        let reply = answer(status, None, Some(5));
        for n in 0..3 {
            assert_eq!(
                retry_after_secs(status, reply, n),
                Some(5),
                "{status} after {n}"
            );
        }
        assert_eq!(retry_after_secs(status, reply, 3), None);
        assert_eq!(retry_after_secs(status, reply, u32::MAX), None);
        assert_eq!(notice_for(status, None, reply), Notice::Busy);
    }
    for status in [408_u16, 500, 502, 504, 204, 302] {
        let reply = answer(status, None, Some(5));
        assert_eq!(retry_after_secs(status, reply, 0), None, "{status}");
        assert_eq!(notice_for(status, None, reply), Notice::Failed, "{status}");
    }
    // A huge Retry-After is clamped by `answer`, so the page never sleeps for days.
    let reply = answer(503, None, Some(u32::MAX));
    let secs = retry_after_secs(503, reply, 0).expect("retry");
    assert!(secs <= 60, "slept {secs} s");
}

#[test]
fn the_segment_map_entry_cap_is_exact() {
    let entries = |n: i64| {
        (0..n)
            .map(|i| format!("{}@{}", i * 1000, T0 + i * 1000))
            .collect::<Vec<_>>()
            .join(",")
    };
    assert_eq!(parse_segment_map(&entries(32)).map(|m| m.len()), Some(32));
    assert_eq!(parse_segment_map(&entries(33)), None);
    for bad in [
        "", ",", "0@1,", ",0@1", "0@1,,1@2", "0@-1", "-0@1", "0@1@2", " 0@1",
    ] {
        assert_eq!(parse_segment_map(bad), None, "{bad:?}");
    }
}

proptest! {
    /// The playhead never leaves the clip's start, and with a contiguous map it moves forward with the media.
    #[test]
    fn the_playhead_is_monotonic_with_a_contiguous_map(
        lens in prop::collection::vec(500_i64..60_000, 1..8),
        probes in prop::collection::vec(-1000_i64..400_000, 1..40),
    ) {
        let mut map = Vec::new();
        let (mut off, mut wall) = (0_i64, T0);
        for l in &lens {
            map.push(format!("{off}@{wall}"));
            off += l;
            wall += l;
        }
        let info = ClipInfo::parse(
            Some(&T0.to_string()),
            Some(&wall.to_string()),
            Some(&map.join(",")),
        )
        .expect("headers");
        let mut sorted = probes.clone();
        sorted.sort_unstable();
        let mut prev = i64::MIN;
        for m in sorted {
            let w = info.wall_at(m);
            prop_assert!(w >= T0 && w >= prev);
            prop_assert_eq!(w, T0 + m.max(0));
            prev = w;
        }
    }
}
