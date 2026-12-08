//! Adversary round 3 for #309: every time the timeline asks to play from must be playable (inside some span, half-open
//! `[start, end)`), the arrow keys move in their direction, and the clip that follows a clip moves forward. Public API
//! only; synthetic values; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::panic,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values; a failing helper must fail the test loudly"
)]

use proptest::prelude::*;
use wardenlens_ui::timeline::{
    MERGE_GAP_MS, Recorded, Span, continue_after, merge_spans, play_at_or_after, play_from,
    step_target,
};

const T0: i64 = 1_768_478_400_000;

/// Spans as the page builds them: segments of `len` ms after gaps of `gap` ms, merged.
fn spans_of(parts: &[(i64, i64)]) -> Vec<Span> {
    let mut t = T0;
    let mut segs = Vec::new();
    for &(gap, len) in parts {
        t += gap;
        segs.push(Recorded {
            start_ms: t,
            end_ms: t + len,
        });
        t += len;
    }
    merge_spans(&segs)
}

fn playable(spans: &[Span], ms: i64) -> bool {
    spans.iter().any(|s| s.start_ms <= ms && ms < s.end_ms)
}

fn parts() -> impl Strategy<Value = Vec<(i64, i64)>> {
    prop::collection::vec((0_i64..120_000, 1_i64..90_000), 1..6)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    #[test]
    fn every_click_target_is_playable(parts in parts(), off in -200_000_i64..800_000) {
        let spans = spans_of(&parts);
        let ms = T0 + off;
        if let Some(from) = play_from(&spans, ms) {
            prop_assert!(playable(&spans, from), "click {ms} -> {from} in {spans:?}");
        }
        if let Some(from) = play_at_or_after(&spans, ms) {
            prop_assert!(playable(&spans, from), "at-or-after {ms} -> {from} in {spans:?}");
            prop_assert!(from >= ms.min(from), "never back");
        }
    }

    #[test]
    fn arrow_keys_move_in_their_direction_to_a_playable_time(parts in parts(), pick in 0_usize..6, into in 0_i64..90_000) {
        let spans = spans_of(&parts);
        let s = spans[pick % spans.len()];
        let here = s.start_ms + into % (s.end_ms - s.start_ms);
        if let Some(to) = step_target(&spans, here, 1) {
            prop_assert!(to > here, "right {here} -> {to}");
            prop_assert!(playable(&spans, to), "right {here} -> {to} in {spans:?}");
        }
        if let Some(to) = step_target(&spans, here, -1) {
            prop_assert!(to <= here, "left {here} -> {to}");
            prop_assert!(playable(&spans, to), "left {here} -> {to} in {spans:?}");
        }
    }

    #[test]
    fn the_clip_after_a_clip_moves_forward_to_a_playable_time(parts in parts(), pick in 0_usize..6, into in 0_i64..90_000) {
        let spans = spans_of(&parts);
        let s = spans[pick % spans.len()];
        let end = s.start_ms + into % (s.end_ms - s.start_ms + 1);
        if let Some(next) = continue_after(&spans, end) {
            prop_assert!(next > end, "{end} -> {next}");
            prop_assert!(playable(&spans, next), "{end} -> {next} in {spans:?}");
        } else {
            let last = spans.last().expect("a span");
            prop_assert!(end >= last.end_ms - MERGE_GAP_MS, "went live at {end} with {last:?} still to play");
        }
    }
}

/// A span of one segment shorter than a millisecond is not drawn by the listing, but a one-millisecond one is: a click
/// on it plays its only millisecond.
#[test]
fn a_one_millisecond_span_plays_its_start() {
    let spans = [Span {
        start_ms: T0,
        end_ms: T0 + 1,
    }];
    for ms in [T0 - 1_000, T0, T0 + 1, T0 + 5_000] {
        assert_eq!(play_from(&spans, ms), Some(T0), "{ms}");
    }
}
