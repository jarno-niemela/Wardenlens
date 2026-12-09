//! Adversary round 2 for #309: the snapping click (`play_from`), the seek inside a clip (`seek_offset_ms`), the arrow
//! keys (`step_target`), the bounded clip read (`clip_length_refusal`) and the capped `Retry-After`
//! (`retry_wait_secs`). Public API only; synthetic values; no network, no clock.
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
use wardenlens_ui::stream::plan::answer;
use wardenlens_ui::timeline::{
    Axis, CLICK_SLACK_MS, ClipInfo, DRAW_WIDTH, MAX_RETRY_WAIT_SECS, MIN_SPAN_UNITS, Notice,
    SEEK_STEP_MS, Span, WINDOW_MS, clip_length_refusal, clip_window, play_at_or_after, play_from,
    retry_header_secs, retry_wait_secs, seek_offset_ms, step_target,
};

const T0: i64 = 1_768_478_400_000;

/// The clip route's selection (`wardenlens-core/src/clip/mod.rs`, "Selection"): the range is half-open
/// `[from, to)` and a fragment `[start, end)` is a candidate when `end > from && start < to`. Fragments of `gop` ms
/// back to back over each recording. Returns the clip's `(start, end)` or `None` (no recording: 404).
fn serve(recordings: &[(i64, i64)], gop: i64, from: i64, to: i64) -> Option<(i64, i64)> {
    let mut first: Option<i64> = None;
    let mut last: Option<i64> = None;
    for &(s, e) in recordings {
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

/// Every CSS pixel centre on the drawn rectangle of `s` at `css_width`, mapped to the time the page computes for it.
fn clicks_on_drawn_rect(s: Span, css_width: u32) -> Vec<(i64, i64)> {
    let (start, end) = (T0 - WINDOW_MS, T0);
    let draw = Axis::new(start, end, DRAW_WIDTH).expect("axis");
    let click = Axis::new(start, end, css_width).expect("axis");
    let (x, w) = draw.span_rect(s.start_ms, s.end_ms, MIN_SPAN_UNITS);
    let scale = f64::from(css_width) / f64::from(DRAW_WIDTH);
    let first = (f64::from(x) * scale).ceil() as i64;
    let last = (f64::from(x + w) * scale).floor() as i64 - 1;
    (first..=last)
        .map(|px| (px, click.px_to_ms(px as f64 + 0.5)))
        .collect()
}

// ---- the snapping click must ask for a clip that holds the span clicked -----------------------------------------

/// A click on the drawn rectangle of a short recording past its true end is snapped to the span and clamped to its
/// **end**: the clip request is then `from = end`, and the clip route (half-open, a fragment counts when
/// `end > from`) has nothing of that span to give. Alone in the window, the click asks for a clip and gets "No
/// recording". The r1 test only checked that `play_from` returned something `<= s.end_ms`.
#[test]
fn a_click_on_a_short_lone_span_asks_for_a_clip_that_holds_it() {
    let (_, now) = (T0 - WINDOW_MS, T0);
    let s = Span {
        start_ms: T0 - WINDOW_MS / 2,
        end_ms: T0 - WINDOW_MS / 2 + 1_000,
    };
    let recordings = [(s.start_ms, s.end_ms)];
    let mut empty = Vec::new();
    for css_width in [768_u32, 1280, 1920, 2560] {
        for (px, ms) in clicks_on_drawn_rect(s, css_width) {
            let Some(from) = play_from(&[s], ms) else {
                empty.push((css_width, px, ms, None));
                continue;
            };
            let (a, b) = clip_window(from, now).expect("a window");
            let clip = serve(&recordings, 1_000, a, b);
            if clip.is_none_or(|(cs, _)| cs >= s.end_ms) {
                empty.push((css_width, px, ms, Some(from)));
            }
        }
    }
    assert!(
        empty.is_empty(),
        "clicks on the drawn span whose clip holds none of it (width, px, click ms, from): {empty:?}; span {s:?}"
    );
}

/// The same with a later recording 30 s after it (not merged: the gap is over `MERGE_GAP_MS`, under the one-minute
/// clip window): the clip asked for from the clamped end is the **later** recording, not the one clicked.
#[test]
fn a_click_on_a_short_span_does_not_play_the_recording_after_it() {
    let now = T0;
    let s = Span {
        start_ms: T0 - WINDOW_MS / 2,
        end_ms: T0 - WINDOW_MS / 2 + 1_000,
    };
    let later = Span {
        start_ms: s.end_ms + 30_000,
        end_ms: s.end_ms + 90_000,
    };
    let spans = [s, later];
    let recordings = [(s.start_ms, s.end_ms), (later.start_ms, later.end_ms)];
    let mut wrong = Vec::new();
    for css_width in [768_u32, 1280, 1920, 2560] {
        for (px, ms) in clicks_on_drawn_rect(s, css_width) {
            let from = play_from(&spans, ms).expect("snapped");
            let (a, b) = clip_window(from, now).expect("a window");
            let clip = serve(&recordings, 1_000, a, b).expect("some clip");
            if clip.0 >= s.end_ms {
                wrong.push((css_width, px, ms - s.end_ms, clip.0 - s.end_ms));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "clicks on the short span's rectangle whose clip starts at the later recording (width, px, click ms after end, clip start after end): {wrong:?}"
    );
}

/// The direct form: a click that `play_from` snaps onto a span must give a `from` the clip route can serve from that
/// span, i.e. strictly before its end (a zero-length span aside).
#[test]
fn play_from_never_returns_the_exclusive_end_of_a_span() {
    let s = Span {
        start_ms: T0 - 600_000,
        end_ms: T0 - 540_000,
    };
    for after in [0_i64, 1, 500, 1_800, 5_000, CLICK_SLACK_MS] {
        let from = play_from(&[s], s.end_ms + after).expect("snapped");
        assert!(
            from < s.end_ms,
            "a click {after} ms after the span's end plays from {from} = its end: the clip route has no fragment there"
        );
    }
}

/// Control: a click inside the span plays from the click; before it, from its start.
#[test]
fn play_from_inside_and_before_a_span() {
    let s = Span {
        start_ms: T0 - 600_000,
        end_ms: T0 - 540_000,
    };
    assert_eq!(play_from(&[s], s.start_ms + 7), Some(s.start_ms + 7));
    assert_eq!(
        play_from(&[s], s.start_ms - CLICK_SLACK_MS),
        Some(s.start_ms)
    );
    assert_eq!(play_from(&[s], s.end_ms - 1), Some(s.end_ms - 1));
    // Out of reach after the last span: nothing.
    assert_eq!(play_from(&[s], s.end_ms + CLICK_SLACK_MS + 1), None);
}

// ---- snapping picks the span pointed at ---------------------------------------------------------------------------

proptest! {
    /// Between two spans, a click goes to the nearer one (the earlier on an exact tie) when both are within reach,
    /// and is never moved further from the click than the reach (snapped) or to anything but the next span's start
    /// (not snapped).
    #[test]
    fn snapping_goes_to_the_nearer_span(
        a_len in 1_i64..200_000,
        gap in 5_001_i64..40_000,
        b_len in 1_i64..200_000,
        at in 0.0_f64..1.0,
    ) {
        let a = Span { start_ms: T0 - 1_000_000, end_ms: T0 - 1_000_000 + a_len };
        let b = Span { start_ms: a.end_ms + gap, end_ms: a.end_ms + gap + b_len };
        let ms = a.end_ms + (gap as f64 * at) as i64;
        let from = play_from(&[a, b], ms).expect("something after");
        let (da, db) = (ms - a.end_ms, b.start_ms - ms);
        if da <= CLICK_SLACK_MS && da <= db {
            prop_assert!(from <= a.end_ms && from >= a.start_ms, "{ms} -> {from}");
        } else {
            prop_assert_eq!(from, b.start_ms);
        }
    }
}

/// #613: a click exactly halfway between two spans, both within reach, plays the earlier span.
#[test]
fn an_exact_tie_goes_to_the_earlier_span() {
    let a = Span {
        start_ms: T0,
        end_ms: T0 + 1,
    };
    let b = Span {
        start_ms: a.end_ms + 5_126,
        end_ms: a.end_ms + 5_127,
    };
    let ms = a.end_ms + 2_563;
    assert_eq!((ms - a.end_ms, b.start_ms - ms), (2_563, 2_563));
    assert_eq!(play_from(&[a, b], ms), Some(a.end_ms - 1));
}

// ---- the seek inside a clip ---------------------------------------------------------------------------------------

/// A clip of segments back to back from `start`, each `len` ms, cut at a fragment boundary `lead` ms before `from`.
fn contiguous_clip(start: i64, lens: &[i64]) -> ClipInfo {
    let mut map = Vec::new();
    let (mut offset, mut wall) = (0_i64, start);
    for &len in lens {
        map.push((offset, wall));
        offset += len;
        wall += len;
    }
    ClipInfo {
        start_ms: start,
        end_ms: wall,
        map,
    }
}

proptest! {
    /// The seek is the inverse of the playhead: the media time the player seeks to reads back as the wall time asked
    /// for, for a clip with or without a segment map.
    #[test]
    fn the_seek_reads_back_as_the_time_asked_for(
        lens in prop::collection::vec(1_000_i64..30_000, 1..6),
        frac in 0.0_f64..1.0,
        with_map in any::<bool>(),
    ) {
        let mut info = contiguous_clip(T0 - 120_000, &lens);
        if !with_map {
            info.map.clear();
        }
        let from = info.start_ms + ((info.end_ms - info.start_ms) as f64 * frac) as i64;
        match seek_offset_ms(&info, from) {
            Some(offset) => {
                prop_assert!(offset > 0 && offset < info.end_ms - info.start_ms);
                prop_assert_eq!(info.wall_at(offset), from);
            }
            None => prop_assert!(from == info.start_ms),
        }
    }

    /// With a gap between two segments, a time in the gap seeks to the start of the next segment's media (never past
    /// it), and the playhead there reads the next segment's wall start, not a time before the click.
    #[test]
    fn a_seek_into_a_wall_gap_lands_on_the_next_segment(
        first in 1_000_i64..20_000,
        gap in 1_i64..20_000,
        second in 1_000_i64..20_000,
        frac in 0.0_f64..1.0,
    ) {
        let start = T0 - 120_000;
        let info = ClipInfo {
            start_ms: start,
            end_ms: start + first + gap + second,
            map: vec![(0, start), (first, start + first + gap)],
        };
        let from = start + first + (gap as f64 * frac) as i64;
        let offset = seek_offset_ms(&info, from).expect("inside");
        prop_assert!(offset <= first, "{offset} past the next segment's media offset {first}");
        prop_assert!(info.wall_at(offset) >= from.min(start + first));
    }
}

/// A GOP of 10 s and of 30 s: the clip starts at the fragment before the click; the seek puts the playhead on the
/// click, and an arrow step from there moves it forward by a step (the r1 defect: with no seek, the playhead sat on the
/// fragment start and `ArrowRight` re-asked for the same fragment forever).
#[test]
fn arrow_right_advances_with_a_long_gop_once_the_seek_applies() {
    let recording = (T0 - 600_000, T0 - 300_000);
    let spans = [Span {
        start_ms: recording.0,
        end_ms: recording.1,
    }];
    for gop in [10_000_i64, 30_000] {
        let mut here = recording.0 + gop / 2 + 1;
        for _ in 0..20 {
            let Some(target) = step_target(&spans, here, 1) else {
                break;
            };
            assert!(target > here, "gop {gop}: {here} -> {target}");
            let (a, b) = clip_window(target, T0).expect("window");
            let (cs, ce) = serve(&[recording], gop, a, b).expect("clip");
            let info = ClipInfo {
                start_ms: cs,
                end_ms: ce,
                map: vec![(0, cs)],
            };
            let head = seek_offset_ms(&info, target).map_or(cs, |o| info.wall_at(o));
            assert_eq!(head, target, "gop {gop}: the playhead after the seek");
            here = head;
        }
    }
}

/// `ArrowLeft` at the very start of a span with an earlier span 20 s before: the step lands in the gap, and the rule
/// "a step back does not jump forward past `here`" gives back `here` itself: the key does nothing visible (the same
/// address). Reported as minor if it fails.
#[test]
fn arrow_left_at_a_span_start_goes_back_to_the_span_before() {
    let a = Span {
        start_ms: T0 - 600_000,
        end_ms: T0 - 300_000,
    };
    let b = Span {
        start_ms: a.end_ms + 20_000,
        end_ms: a.end_ms + 200_000,
    };
    let here = b.start_ms;
    let target = step_target(&[a, b], here, -1);
    assert!(
        target.is_none_or(|t| t < here),
        "ArrowLeft at {here} goes to {target:?}: no move back"
    );
}

/// `play_at_or_after` with the end of the last span: playing from the exclusive end asks the route for nothing.
#[test]
fn play_at_or_after_the_end_of_the_last_span() {
    let s = Span {
        start_ms: T0 - 600_000,
        end_ms: T0 - 300_000,
    };
    assert_eq!(play_at_or_after(&[s], s.end_ms + 1), None);
}

// ---- reading the clip ---------------------------------------------------------------------------------------------

#[test]
fn clip_length_refusal_table() {
    let table: [(Option<&str>, Option<Notice>); 14] = [
        (None, Some(Notice::Failed)),
        (Some(""), Some(Notice::Failed)),
        (Some(" 10"), Some(Notice::Failed)),
        (Some("10 "), Some(Notice::Failed)),
        (Some("+10"), Some(Notice::Failed)),
        (Some("-1"), Some(Notice::Failed)),
        (Some("1e3"), Some(Notice::Failed)),
        (Some("10, 10"), Some(Notice::Failed)),
        (Some("\u{661}\u{662}"), Some(Notice::Failed)),
        (Some("536870912"), None),
        (Some("536870913"), Some(Notice::TooLarge)),
        (Some("18446744073709551616"), Some(Notice::TooLarge)),
        (Some("1"), None),
        (Some("0536870912"), None),
    ];
    for (header, want) in table {
        assert_eq!(clip_length_refusal(header), want, "{header:?}");
    }
}

// ---- Retry-After -------------------------------------------------------------------------------------------------

/// The claim: a server that asks to wait longer than 60 s is given up on (`Notice::Busy`). The page reads the header
/// with `parse_retry_after`, which keeps at most 9 digits; a longer (or an HTTP-date) `Retry-After` is "absent", and
/// `answer` then waits its 5 s default and repeats. The composition the page runs (`recorded.rs` `fetch_clip`):
#[test]
fn a_retry_after_longer_than_nine_digits_is_given_up_on() {
    for raw in [
        "61",
        "86400",
        "999999999",
        "1000000000",
        "99999999999999999999",
    ] {
        let parsed = retry_header_secs(Some(raw));
        let reply = answer(503, None, parsed);
        let wait = retry_wait_secs(503, reply, 0, parsed);
        assert_eq!(
            wait, None,
            "Retry-After {raw:?} (parsed {parsed:?}) waits {wait:?} s and repeats"
        );
    }
}

#[test]
fn a_retry_after_up_to_sixty_seconds_is_waited_for() {
    for (raw, want) in [("0", 1), ("1", 1), ("5", 5), ("60", MAX_RETRY_WAIT_SECS)] {
        let parsed = retry_header_secs(Some(raw));
        let reply = answer(429, None, parsed);
        assert_eq!(retry_wait_secs(429, reply, 0, parsed), Some(want), "{raw}");
        assert_eq!(
            retry_wait_secs(429, reply, 3, parsed),
            None,
            "{raw}: the fourth"
        );
    }
    // Only 429 and 503 are repeated.
    let reply = answer(500, None, Some(1));
    assert_eq!(retry_wait_secs(500, reply, 0, Some(1)), None);
    let reply = answer(408, None, Some(1));
    assert_eq!(retry_wait_secs(408, reply, 0, Some(1)), None);
}

/// Sanity: a step is ten seconds.
#[test]
fn the_step_is_ten_seconds() {
    assert_eq!(SEEK_STEP_MS, 10_000);
}
