//! Adversary round 2 of #685: the trim relative to the newest end (`stream::edge::trim_before`) and its interplay with
//! the remembering policy over long simulated stalls, gaps and recoveries.

#![cfg(not(target_arch = "wasm32"))]

use proptest::prelude::*;
use wardenlens_ui::stream::edge::{
    EdgeMemory, KEEP_BEHIND, POLL_MS, TRIM_EVERY_MS, decide_remembering, trim_before,
};

/// The pre-#685 trim, written out independently (`current - 10` when positive and finite).
fn old_trim(current: f64) -> Option<f64> {
    let end = current - 10.0;
    (current.is_finite() && end > 0.0).then_some(end)
}

/// `SourceBuffer.remove(0, cut)` on a list of ranges.
fn remove_before(ranges: &[(f64, f64)], cut: f64) -> Vec<(f64, f64)> {
    ranges
        .iter()
        .filter_map(|&(s, e)| {
            if e <= cut {
                None
            } else {
                Some((s.max(cut), e))
            }
        })
        .collect()
}

proptest! {
    /// With the playhead at or behind the newest end (normal live play), the cut is exactly the old one.
    #[test]
    fn a_playhead_inside_the_media_trims_exactly_as_before(current in -50.0f64..1e6, ahead in 0.0f64..100.0) {
        let end = current + ahead;
        prop_assert_eq!(trim_before(current, Some(end)), old_trim(current));
    }

    /// The cut never reaches into the newest ten seconds of media, wherever the playhead is.
    #[test]
    fn the_cut_never_reaches_the_newest_ten_seconds(current in -1e6f64..1e9, end in -1e3f64..1e9) {
        if let Some(cut) = trim_before(current, Some(end)) {
            prop_assert!(cut > 0.0);
            prop_assert!(cut <= end - KEEP_BEHIND, "cut {cut} end {end}");
            prop_assert!(cut <= current - KEEP_BEHIND, "cut {cut} current {current}");
        }
    }
}

/// A simulated player: the playhead runs at 1 s/s (Chrome's production behaviour, never held at the end), the policy ticks
/// every `POLL_MS` and the trim runs on every 100th tick. The stream delivers one second of media per second with `outage`
/// windows (seconds, start..end) in which nothing arrives, then resumes either contiguously or after a loss gap.
fn simulate(
    total_s: f64,
    outages: &[(f64, f64)],
    gap_after_outage: bool,
) -> Vec<(f64, Vec<(f64, f64)>)> {
    let dt = f64::from(POLL_MS) / 1000.0;
    let every = u32::try_from(TRIM_EVERY_MS / POLL_MS).unwrap_or(u32::MAX);
    let mut ranges: Vec<(f64, f64)> = vec![(0.0, 2.0)];
    let mut media_clock = 2.0_f64; // the next media timestamp the camera produces (real time)
    let mut current = 0.0_f64;
    let mut memory = EdgeMemory::default();
    let mut ticks = 0_u32;
    let mut wall = 0.0_f64;
    let mut log = Vec::new();
    let mut was_out = false;
    while wall < total_s {
        wall += dt;
        current += dt;
        let out = outages.iter().any(|&(a, b)| wall >= a && wall < b);
        if out {
            was_out = true;
            media_clock += dt; // the camera's clock moves on; nothing is delivered
        } else {
            let start = media_clock;
            media_clock += dt;
            let mut appended = false;
            if was_out && gap_after_outage {
                ranges.push((start, media_clock));
                appended = true;
            } else if was_out {
                // Contiguous: the server goes on from the last delivered end.
                let last = ranges.last().map_or(0.0, |r| r.1);
                ranges.push((last, last + dt));
                media_clock = last + dt;
                appended = true;
            }
            was_out = false;
            if let (false, Some(last)) = (appended, ranges.last_mut()) {
                last.1 = media_clock.max(last.1 + dt);
                media_clock = last.1;
            }
            // Merge touching ranges, as the browser does.
            let mut merged: Vec<(f64, f64)> = Vec::new();
            for r in ranges.drain(..) {
                match merged.last_mut() {
                    Some(m) if (r.0 - m.1).abs() < 1e-9 || r.0 <= m.1 => m.1 = m.1.max(r.1),
                    _ => merged.push(r),
                }
            }
            ranges = merged;
        }
        let (d, next) = decide_remembering(memory, current, &ranges);
        memory = next;
        if let Some(t) = d.seek_to {
            current = t;
        }
        ticks = ticks.saturating_add(1);
        if ticks.is_multiple_of(every)
            && let Some(cut) = trim_before(current, ranges.last().map(|r| r.1))
        {
            ranges = remove_before(&ranges, cut);
        }
        log.push((current, ranges.clone()));
    }
    log
}

fn span(r: &[(f64, f64)]) -> f64 {
    match (r.first(), r.last()) {
        (Some(a), Some(b)) => b.1 - a.0,
        _ => 0.0,
    }
}

/// A 1000 s outage: the buffer never empties, and what is kept stays bounded (never more than two trim periods plus the
/// keep window).
#[test]
fn a_very_long_stall_keeps_media_and_stays_bounded() {
    let log = simulate(1100.0, &[(5.0, 1005.0)], false);
    for (i, (_, r)) in log.iter().enumerate() {
        assert!(!r.is_empty(), "tick {i}: nothing buffered");
        assert!(
            span(r) <= 2.0 * KEEP_BEHIND + 2.0,
            "tick {i}: {} s buffered: {r:?}",
            span(r)
        );
    }
}

/// Outages followed by new media after a loss gap (a second range): the old range is trimmed away once the playhead is
/// past it, so ranges and seconds kept stay bounded over many cycles.
#[test]
fn repeated_outages_with_loss_gaps_stay_bounded() {
    let outages: Vec<(f64, f64)> = (0..30)
        .map(|k| (10.0 + 40.0 * f64::from(k), 35.0 + 40.0 * f64::from(k)))
        .collect();
    let log = simulate(1250.0, &outages, true);
    for (i, (c, r)) in log.iter().enumerate() {
        assert!(!r.is_empty(), "tick {i}: nothing buffered");
        assert!(
            r.len() <= 3,
            "tick {i}: {} ranges kept: {r:?} at {c}",
            r.len()
        );
        assert!(
            span(r) <= 2.0 * KEEP_BEHIND + 30.0,
            "tick {i}: span {} {r:?} at {c}",
            span(r)
        );
    }
    // In steady play after the last outage the playhead is near the live edge.
    let (c, r) = log.last().unwrap();
    let end = r.last().unwrap().1;
    assert!(
        end - *c <= 1.0 && *c <= end + 0.2,
        "not at the live edge: {c} vs {r:?}"
    );
}

/// Outages followed by contiguous media (the server goes on from the last delivered end): after each, the playhead that ran
/// past is seeked back into the new media and the media it plays is not trimmed out from under it.
#[test]
fn contiguous_recovery_is_reached_and_not_trimmed_away() {
    let outages: Vec<(f64, f64)> = (0..20)
        .map(|k| (10.0 + 50.0 * f64::from(k), 40.0 + 50.0 * f64::from(k)))
        .collect();
    let log = simulate(1050.0, &outages, false);
    for (i, (c, r)) in log.iter().enumerate() {
        assert!(!r.is_empty(), "tick {i}: nothing buffered at {c}");
        assert!(
            span(r) <= 2.0 * KEEP_BEHIND + 2.0,
            "tick {i}: span {} {r:?}",
            span(r)
        );
    }
    let (c, r) = log.last().unwrap();
    let end = r.last().unwrap().1;
    assert!(
        end - *c <= 1.0 && *c <= end + 0.2,
        "not at the live edge: {c} vs {r:?}"
    );
}
