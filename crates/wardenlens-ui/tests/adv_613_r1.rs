//! Adversary round 1 for #613: the boundaries the timeline proptests reach only rarely, pinned as fixed cases. Public
//! API only; synthetic values; no network, no clock.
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

use wardenlens_ui::timeline::{Axis, CLICK_SLACK_MS, MIN_WALL_MS, PLAY_TAIL_MS, Span, play_from};

const T0: i64 = 1_768_478_400_000;

fn span(start_ms: i64, end_ms: i64) -> Span {
    Span { start_ms, end_ms }
}

/// The `snapping_goes_to_the_nearer_span` oracle, verbatim, for one input.
fn r2_oracle_agrees(a_len: i64, gap: i64, b_len: i64, ms_off: i64) -> Result<(), String> {
    let a = span(T0 - 1_000_000, T0 - 1_000_000 + a_len);
    let b = span(a.end_ms + gap, a.end_ms + gap + b_len);
    let ms = a.end_ms + ms_off;
    let from = play_from(&[a, b], ms).ok_or("nothing")?;
    let (da, db) = (ms - a.end_ms, b.start_ms - ms);
    let ok = if da <= CLICK_SLACK_MS && da <= db {
        from <= a.end_ms && from >= a.start_ms
    } else {
        from == b.start_ms
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "a_len {a_len} gap {gap} b_len {b_len} off {ms_off} -> {from}"
        ))
    }
}

/// Every boundary of the r2 oracle, exhaustively around the reach and the midpoint: an exact tie, a tie at exactly
/// the reach, one either side, a click on the end of `a`, a click one before the start of `b`.
#[test]
fn the_snapping_oracle_agrees_at_every_boundary() {
    let mut bad = Vec::new();
    for a_len in [
        1_i64,
        2,
        PLAY_TAIL_MS - 1,
        PLAY_TAIL_MS,
        PLAY_TAIL_MS + 1,
        199_999,
    ] {
        for b_len in [1_i64, 199_999] {
            for gap in (5_001_i64..=5_010)
                .chain(2 * CLICK_SLACK_MS - 3..=2 * CLICK_SLACK_MS + 3)
                .chain([39_999])
            {
                let mut offs: Vec<i64> = vec![0, 1, gap - 1];
                for c in [gap / 2, CLICK_SLACK_MS, gap - CLICK_SLACK_MS] {
                    offs.extend((c - 2..=c + 2).filter(|&o| (0..gap).contains(&o)));
                }
                for off in offs {
                    if let Err(e) = r2_oracle_agrees(a_len, gap, b_len, off) {
                        bad.push(e);
                    }
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// Three spans in reach of one click: the click is on the middle one, which wins over both neighbours.
#[test]
fn three_spans_in_reach_play_the_one_clicked() {
    let a = span(T0, T0 + 1);
    let b = span(T0 + 5_000, T0 + 5_001);
    let c = span(T0 + 10_000, T0 + 10_001);
    assert_eq!(play_from(&[a, b, c], T0 + 5_000), Some(T0 + 5_000));
    // On the exclusive end of the middle one, a tie with nothing: its playable tail (its start, it is short).
    assert_eq!(play_from(&[a, b, c], T0 + 5_001), Some(T0 + 5_000));
    // Between b (end 5_001) and c (start 10_000) the midpoint is 7_500.5: 7_500 is nearer b, 7_501 nearer c.
    assert_eq!(play_from(&[a, b, c], T0 + 7_500), Some(T0 + 5_000));
    assert_eq!(play_from(&[a, b, c], T0 + 7_501), Some(T0 + 10_000));
}

/// A distance of exactly `CLICK_SLACK_MS` is in reach; one more is not, on both sides of a span.
#[test]
fn the_reach_is_inclusive_on_both_sides() {
    let s = span(T0, T0 + 60_000);
    assert_eq!(
        play_from(&[s], s.start_ms - CLICK_SLACK_MS),
        Some(s.start_ms)
    );
    assert_eq!(
        play_from(&[s], s.end_ms + CLICK_SLACK_MS),
        Some(s.end_ms - PLAY_TAIL_MS)
    );
    assert_eq!(play_from(&[s], s.end_ms + CLICK_SLACK_MS + 1), None);
    // Before the span, out of reach: the start of the next span (this one).
    assert_eq!(
        play_from(&[s], s.start_ms - CLICK_SLACK_MS - 1),
        Some(s.start_ms)
    );
}

/// The `the_mapping_holds_for_any_window_and_width` proptest (`src/timeline_tests.rs`) asserts
/// `px_to_ms` rounds to a whole millisecond (half a millisecond of error), and a millisecond is `width / span` px, so
/// the round trip `|ms_to_px(px_to_ms(p)) - p|` is at most `max(1, 0.5 * width / span)` px (plus f64 slack). The
/// proptest's oracle once demanded 1 px, which a window of fewer than `width / 2` ms breaks.
#[test]
fn the_mapping_round_trip_bound_of_the_proptest_holds_on_a_tiny_window() {
    let (start, span_ms, width) = (MIN_WALL_MS, 1_i64, 4000_u32);
    let a = Axis::new(start, start + span_ms, width).expect("a valid axis");
    let bound = (0.5 * f64::from(width) / span_ms as f64).max(1.0) + 1e-6;
    for frac in [
        0.0,
        0.196_594_856_420_868_38,
        0.25,
        0.5,
        0.801_290_791_045_557_9,
        1.0,
    ] {
        let p = frac * f64::from(width);
        let back = a.ms_to_px(a.px_to_ms(p));
        assert!(
            (back - p).abs() <= bound,
            "px {p} -> {back} px: off by {} px, bound {bound}",
            (back - p).abs()
        );
    }
}
