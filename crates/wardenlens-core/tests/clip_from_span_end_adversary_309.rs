//! Adversary round 2 for #309, server side of the snapping click: what the real clip planner does with the `from` the UI
//! sends when a click on a span's drawn rectangle is clamped to the span's **end** (`wardenlens-ui` `timeline::play_from`).
//! Synthetic fragment tables only; no I/O.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code over bounded synthetic values"
)]

use wardenlens_core::clip::{CLIP_TIMESCALE, ClipRange, SegmentFragments, plan_clip};
use wardenlens_core::live::ClipLimits;
use wardenlens_core::mp4box::{FragmentEntry, FragmentTable};

const T0: i64 = 1_768_476_600_000;

/// A segment of `n` one-second keyframe fragments starting at `started_at_ms`: the listing reports it as
/// `started_at .. started_at + n s` (`ended_at = started_at + duration`).
fn segment(started_at_ms: i64, n: u64) -> SegmentFragments {
    let s = u64::from(CLIP_TIMESCALE);
    let fragments = (0..n)
        .map(|i| FragmentEntry {
            offset: 1000 + i * 2000,
            moof_len: 100,
            mdat_len: 1900,
            tfdt: i * s,
            duration_ticks: s,
            sample_count: 25,
            first_sample_sync: true,
            seq_offset: 12,
            tfdt_offset: 40,
            tfdt_wide: true,
        })
        .collect();
    SegmentFragments {
        started_at_ms,
        table: FragmentTable {
            init_len: 1000,
            timescale: CLIP_TIMESCALE,
            avcc: vec![1, 0x42, 0, 0x0a, 0xff, 0xe1],
            fragments,
        },
    }
}

/// The planner's contract the UI relies on (`wardenlens-ui` `timeline::play_from` never asks from a span's end): the
/// range is half-open, so a clip from exactly the end of a recording holds none of it and is "no fragments".
#[test]
fn a_clip_from_the_end_of_a_recording_holds_none_of_it() {
    let a = segment(T0, 1);
    let end = T0 + 1_000;
    let got = plan_clip(
        std::slice::from_ref(&a),
        ClipRange {
            from_ms: end,
            to_ms: end + 60_000,
        },
        &ClipLimits::default(),
    );
    assert!(
        got.is_err(),
        "from = the recording's end holds none of it, so the UI must not ask from there: {got:?}"
    );
    // One millisecond before the end the recording is in the clip: what the UI asks from.
    let held = plan_clip(
        &[a],
        ClipRange {
            from_ms: end - 1,
            to_ms: end + 60_000,
        },
        &ClipLimits::default(),
    );
    assert!(held.is_ok(), "from = 1 ms before the end: {held:?}");
}

/// The same with a recording 30 s later: the clip from a span's end starts at the later recording (so the UI must not
/// ask from the end), and from before the end it starts at the span itself.
#[test]
fn a_clip_from_the_end_of_a_recording_starts_at_the_one_after_it() {
    let a = segment(T0, 1);
    let b = segment(T0 + 31_000, 60);
    let end = T0 + 1_000;
    let range = |from_ms| ClipRange {
        from_ms,
        to_ms: from_ms + 60_000,
    };
    let from_end =
        plan_clip(&[a.clone(), b.clone()], range(end), &ClipLimits::default()).expect("a clip");
    assert!(
        from_end.start_ms() > end,
        "from the end the clip starts at the later recording, {} ms after it",
        from_end.start_ms() - end
    );
    let before = plan_clip(&[a, b], range(end - 1), &ClipLimits::default()).expect("a clip");
    assert!(
        before.start_ms() < end,
        "from before the end the clip holds the recording"
    );
}
