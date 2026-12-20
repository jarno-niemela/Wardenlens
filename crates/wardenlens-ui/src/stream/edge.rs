//! The client live-edge policy (ADR 0008 section 8, the policy its measurement used), as pure functions.
//!
//! Every [`POLL_MS`], if `currentTime` is outside the buffered ranges or more than [`MAX_LAG`] seconds behind the end
//! of the newest one, seek to `end - SEEK_BEHIND` (this also hops a loss gap); play at [`CATCH_UP_RATE`] while more
//! than [`CATCH_UP_LAG`] behind, else at 1.0. Every [`TRIM_EVERY_MS`] remove what is more than [`KEEP_BEHIND`]
//! seconds before the playhead or before the newest buffered end, whichever is earlier ([`trim_before`]).
//!
//! A seek is made once per buffered end (#685): [`decide_remembering`] suppresses a seek while the end of the newest
//! range is the one the last seek was made at. A stalled stream does not grow its buffer. Measured in Chrome 158 on the
//! production page (nothing watching the video's frames): after the one startup seek the playhead keeps running at 1 s/s
//! past the end of the media without limit (5.7 s past it after 6 s), `readyState` stays 4, no `waiting` or `stalled`
//! event fires and no new frame is decoded; the old policy seeked that playhead back about five times a second, and each
//! seek decoded a frame. With a `requestVideoFrameCallback` pending Chrome instead holds the playhead 0.03 s before the end
//! and fires one `waiting`. The playhead being past the end is also why the trim is relative to the newest end.

/// How often the policy runs, milliseconds.
pub const POLL_MS: i32 = 100;
/// How often old media is removed, milliseconds.
pub const TRIM_EVERY_MS: i32 = 10_000;
/// Farther behind the live edge than this (seconds) is a seek.
pub const MAX_LAG: f64 = 1.0;
/// A seek lands this far (seconds) before the end of the buffered media.
pub const SEEK_BEHIND: f64 = 0.15;
/// Farther behind than this (seconds) plays faster.
pub const CATCH_UP_LAG: f64 = 0.4;
/// The playback rate while catching up.
pub const CATCH_UP_RATE: f64 = 1.1;
/// Media older than this many seconds before `currentTime` is removed.
pub const KEEP_BEHIND: f64 = 10.0;

/// What to do now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    /// Where to seek, if to seek.
    pub seek_to: Option<f64>,
    /// The playback rate to set.
    pub rate: f64,
}

/// The decision for a `currentTime` and the buffered ranges `(start, end)` in seconds, oldest first.
#[must_use]
pub fn decide(current: f64, buffered: &[(f64, f64)]) -> Decision {
    let idle = Decision {
        seek_to: None,
        rate: 1.0,
    };
    let Some(&(newest_start, edge)) = buffered.last() else {
        return idle;
    };
    if !current.is_finite() || !edge.is_finite() || !newest_start.is_finite() {
        return idle;
    }
    let inside = buffered.iter().any(|&(s, e)| current >= s && current <= e);
    let lag = edge - current;
    if !inside || lag > MAX_LAG {
        // Never before the start of what is buffered: a range shorter than the offset has no better place.
        let target = (edge - SEEK_BEHIND).max(newest_start);
        return Decision {
            seek_to: Some(target),
            rate: 1.0,
        };
    }
    Decision {
        seek_to: None,
        rate: if lag > CATCH_UP_LAG {
            CATCH_UP_RATE
        } else {
            1.0
        },
    }
}

/// What the policy remembers between two ticks: the end of the newest buffered range at the last seek.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct EdgeMemory {
    end_at_last_seek: Option<f64>,
}

/// Two buffered ends closer than this (seconds) are the same end: no new media arrived between them.
pub const SAME_EDGE: f64 = 1e-6;

/// [`decide`], except that it does not seek again while the buffered end is the one the last seek was made at (a stalled
/// stream): new media has to arrive first. Returns the decision and what to remember for the next tick.
///
/// The end counts as moved when it differs from the remembered one by more than [`SAME_EDGE`] in either direction, so a
/// buffer that was trimmed or replaced is not mistaken for a stall.
#[must_use]
pub fn decide_remembering(
    memory: EdgeMemory,
    current: f64,
    buffered: &[(f64, f64)],
) -> (Decision, EdgeMemory) {
    let decision = decide(current, buffered);
    let (Some(_), Some(&(_, edge))) = (decision.seek_to, buffered.last()) else {
        return (decision, memory);
    };
    if memory
        .end_at_last_seek
        .is_some_and(|at| (at - edge).abs() <= SAME_EDGE)
    {
        let held = Decision {
            seek_to: None,
            rate: 1.0,
        };
        return (held, memory);
    }
    (
        decision,
        EdgeMemory {
            end_at_last_seek: Some(edge),
        },
    )
}

/// The end of the range to remove (`remove(0, end)`), or `None` while there is nothing that old.
///
/// The newest [`KEEP_BEHIND`] seconds of media are kept: the cut is [`KEEP_BEHIND`] before the playhead or before
/// `newest_end` (the end of the newest buffered range, `None` with nothing buffered), whichever is earlier. A stalled
/// stream's playhead runs on past the end of its media (#685), and a cut relative to the playhead alone would remove all
/// of it after a stall of 20 s or more.
#[must_use]
pub fn trim_before(current: f64, newest_end: Option<f64>) -> Option<f64> {
    let newest_end = newest_end?;
    let end = current.min(newest_end) - KEEP_BEHIND;
    (current.is_finite() && newest_end.is_finite() && end > 0.0).then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    fn near(a: Option<f64>, b: Option<f64>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(x), Some(y)) => (x - y).abs() < EPS,
            _ => false,
        }
    }

    type Case<'a> = (&'a str, f64, &'a [(f64, f64)], Option<f64>, f64);

    /// `(name, current, buffered, seek, rate)`.
    const CASES: [Case<'static>; 18] = [
        ("nothing buffered", 3.0, &[], None, 1.0),
        ("at the edge", 10.0, &[(5.0, 10.0)], None, 1.0),
        (
            "0.375 behind is not yet fast",
            9.625,
            &[(5.0, 10.0)],
            None,
            1.0,
        ),
        (
            "0.4375 behind plays fast",
            9.5625,
            &[(5.0, 10.0)],
            None,
            CATCH_UP_RATE,
        ),
        (
            "1.0 behind is not yet a seek",
            9.0,
            &[(5.0, 10.0)],
            None,
            CATCH_UP_RATE,
        ),
        (
            "over 1.0 behind seeks",
            8.99,
            &[(5.0, 10.0)],
            Some(9.85),
            1.0,
        ),
        (
            "before the buffer seeks",
            3.0,
            &[(5.0, 10.0)],
            Some(9.85),
            1.0,
        ),
        (
            "past the buffer seeks",
            11.0,
            &[(5.0, 10.0)],
            Some(9.85),
            1.0,
        ),
        (
            "in an older range hops the gap",
            6.0,
            &[(5.0, 7.0), (9.0, 10.0)],
            Some(9.85),
            1.0,
        ),
        (
            "in the gap seeks",
            8.0,
            &[(5.0, 7.0), (9.0, 10.0)],
            Some(9.85),
            1.0,
        ),
        (
            "a short newest range seeks to its start",
            0.0,
            &[(1.0, 1.1)],
            Some(1.0),
            1.0,
        ),
        ("at the start of the buffer", 5.0, &[(5.0, 5.2)], None, 1.0),
        ("negative current", -1.0, &[(0.0, 2.0)], Some(1.85), 1.0),
        ("a zero-length range", 5.0, &[(5.0, 5.0)], None, 1.0),
        (
            "exactly 0.4 behind is not yet fast",
            0.0,
            &[(0.0, 0.4)],
            None,
            1.0,
        ),
        (
            "just over 0.4 behind is fast",
            0.0,
            &[(0.0, 0.5)],
            None,
            CATCH_UP_RATE,
        ),
        (
            "in an older range within 1.0 s of the edge: no seek yet",
            6.4,
            &[(5.0, 6.5), (7.0, 7.4)],
            None,
            CATCH_UP_RATE,
        ),
        (
            "in an older range once the edge is over 1.0 s away: seek",
            6.4,
            &[(5.0, 6.5), (7.0, 7.5)],
            Some(7.35),
            1.0,
        ),
    ];

    #[test]
    fn the_decision_table() {
        for (name, current, buffered, seek, rate) in CASES {
            let got = decide(current, buffered);
            assert!(near(got.seek_to, seek), "{name}: {got:?}");
            assert!((got.rate - rate).abs() < EPS, "{name}: {got:?}");
        }
    }

    /// Runs `ticks` of `(current, buffered)` through the memory; the seeks made, in order.
    fn seeks(ticks: &[(f64, &[(f64, f64)])]) -> Vec<Option<f64>> {
        let mut memory = EdgeMemory::default();
        ticks
            .iter()
            .map(|&(current, buffered)| {
                let (d, next) = decide_remembering(memory, current, buffered);
                memory = next;
                d.seek_to
            })
            .collect()
    }

    /// The reported bug: the playhead stuck a little past a buffer that no longer grows. a playhead
    /// that stays past the end of a range that no longer grows (2.02 against a range ending at 2.0; Chrome's runs on at 1 s/s, so
    /// every tick is past the end), so `decide` alone seeks on every tick that follows a stall.
    #[test]
    fn a_stalled_stream_is_seeked_at_most_once() {
        let stalled: &[(f64, f64)] = &[(0.0, 2.0)];
        assert!(
            near(decide(2.02, stalled).seek_to, Some(1.85)),
            "the bug's premise"
        );
        let ticks = vec![(2.02, stalled); 200];
        let got = seeks(&ticks);
        assert_eq!(got.iter().flatten().count(), 1, "{got:?}");
        assert!(near(got[0], Some(1.85)), "the first tick seeks: {got:?}");
    }

    /// The same at the 5-per-second the ticket measured, with the playhead moving between seeks as it does after one: it
    /// plays from 1.85 to the end and stalls there, again and again.
    #[test]
    fn a_playhead_that_keeps_coming_back_to_a_stalled_edge_is_seeked_once() {
        let stalled: &[(f64, f64)] = &[(0.0, 2.0)];
        let ticks: Vec<(f64, &[(f64, f64)])> = (0..300)
            .map(|i| (if i % 2 == 0 { 2.02 } else { 1.9 }, stalled))
            .collect();
        assert_eq!(seeks(&ticks).iter().flatten().count(), 1);
    }

    /// New media after a stall: normal behaviour resumes, and the end it resumes at is stalled in its turn.
    #[test]
    fn new_media_after_a_stall_seeks_again_once_the_playhead_is_far_behind() {
        let old: &[(f64, f64)] = &[(0.0, 2.0)];
        let grown: &[(f64, f64)] = &[(0.0, 5.0)];
        let got = seeks(&[
            (2.02, old),
            (2.02, old),
            (2.02, grown),
            (2.02, grown),
            (5.000_001, grown),
        ]);
        // Tick 3: 3.0 s behind the new end, so it seeks to 4.85. Tick 4 is the same end: held. Tick 5: past it, same end.
        assert!(near(got[0], Some(1.85)), "{got:?}");
        assert_eq!(got[1], None, "{got:?}");
        assert!(near(got[2], Some(4.85)), "{got:?}");
        assert_eq!(got[3], None, "{got:?}");
        assert_eq!(got[4], None, "{got:?}");
    }

    /// New media that leaves the playhead within `MAX_LAG` is not a seek at all, and does not use up the one a later stall
    /// needs.
    #[test]
    fn new_media_within_reach_of_the_playhead_is_not_a_seek() {
        let grown: &[(f64, f64)] = &[(0.0, 2.8)];
        assert_eq!(seeks(&[(2.0, grown)]), [None]);
    }

    /// A playhead at or inside the buffered end is not seeked, remembered or not.
    #[test]
    fn a_playhead_within_the_buffered_end_is_not_seeked() {
        let r: &[(f64, f64)] = &[(0.0, 2.0)];
        assert_eq!(seeks(&[(2.0, r), (1.9, r), (1.5, r), (1.0, r)]), [None; 4]);
    }

    /// A shrunk or replaced buffer is a new end, in either direction.
    #[test]
    fn an_end_that_moved_back_is_not_a_stall() {
        let a: &[(f64, f64)] = &[(0.0, 5.0)];
        let b: &[(f64, f64)] = &[(0.0, 2.0)];
        let got = seeks(&[(5.1, a), (5.1, a), (5.1, b)]);
        assert!(near(got[0], Some(4.85)) && got[1].is_none(), "{got:?}");
        assert!(near(got[2], Some(1.85)), "{got:?}");
    }

    /// The tolerance of "the same end", at -1, exact and +1 around it. The ends are exact in binary (`0.0` and a multiple of
    /// `SAME_EDGE` from it), so the difference is exactly the tolerance.
    #[test]
    fn the_same_end_is_within_one_micro_second_of_the_remembered() {
        let at = |edge: f64| -> Vec<(f64, f64)> { vec![(0.0, edge)] };
        for (delta, held) in [
            (0.0, true),
            (SAME_EDGE / 2.0, true),
            (SAME_EDGE, true),
            (SAME_EDGE * 2.0, false),
        ] {
            let first = at(0.0);
            let second = at(delta);
            let (_, memory) = decide_remembering(EdgeMemory::default(), 1.0, &first);
            let (d, _) = decide_remembering(memory, 1.0, &second);
            assert_eq!(d.seek_to.is_none(), held, "delta {delta}");
        }
    }

    /// Non-finite input neither seeks nor disturbs what is remembered.
    #[test]
    fn a_non_finite_tick_keeps_the_memory() {
        let r: &[(f64, f64)] = &[(0.0, 2.0)];
        let (_, memory) = decide_remembering(EdgeMemory::default(), 3.0, r);
        let (d, next) = decide_remembering(memory, f64::NAN, r);
        assert_eq!((d.seek_to, next), (None, memory));
        let (d, next) = decide_remembering(memory, 3.0, &[]);
        assert_eq!((d.seek_to, next), (None, memory));
    }

    /// What a held tick does besides not seeking: the rate stays 1.0.
    #[test]
    fn a_held_tick_plays_at_normal_speed() {
        let r: &[(f64, f64)] = &[(0.0, 2.0)];
        let (_, memory) = decide_remembering(EdgeMemory::default(), 9.0, r);
        let (d, _) = decide_remembering(memory, 9.0, r);
        assert_eq!((d.seek_to, d.rate.to_bits()), (None, 1.0_f64.to_bits()));
    }

    #[test]
    fn a_non_finite_time_changes_nothing() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let got = decide(bad, &[(0.0, 5.0)]);
            assert_eq!((got.seek_to, got.rate.to_bits()), (None, 1.0_f64.to_bits()));
            let got = decide(1.0, &[(0.0, bad)]);
            assert_eq!(got.seek_to, None);
            assert_eq!(trim_before(bad, Some(50.0)), None);
            assert_eq!(trim_before(50.0, Some(bad)), None);
        }
    }

    /// A playhead inside the media (at or behind the newest end): the cut is ten seconds before the playhead, as before.
    #[test]
    fn trimming_keeps_ten_seconds() {
        assert_eq!(trim_before(0.0, Some(0.0)), None);
        assert_eq!(trim_before(10.0, Some(10.0)), None);
        assert_eq!(trim_before(10.5, Some(10.5)), Some(0.5));
        assert!(near(trim_before(100.0, Some(100.0)), Some(90.0)));
        assert!(near(trim_before(100.0, Some(100.4)), Some(90.0)));
        assert_eq!(trim_before(-5.0, Some(20.0)), None);
    }

    /// A stalled stream's playhead runs past the end of its media: the newest ten seconds stay buffered, however far past.
    #[test]
    fn a_playhead_past_the_end_keeps_the_last_ten_seconds() {
        assert!(near(trim_before(100.0, Some(30.0)), Some(20.0)));
        assert!(near(trim_before(1e6, Some(30.0)), Some(20.0)));
        assert!(near(trim_before(30.5, Some(30.0)), Some(20.0)));
        // Nothing older than ten seconds before the end: nothing to remove, however far the playhead ran.
        assert_eq!(trim_before(100.0, Some(10.0)), None);
        assert_eq!(trim_before(100.0, Some(5.0)), None);
    }

    /// Nothing buffered, or an end that is no number: no cut.
    #[test]
    fn no_ranges_or_no_end_is_no_trim() {
        assert_eq!(trim_before(100.0, None), None);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(trim_before(100.0, Some(bad)), None);
        }
    }

    #[test]
    fn the_constants_are_the_adr_values() {
        assert_eq!(POLL_MS, 100);
        assert_eq!(TRIM_EVERY_MS, 10_000);
        assert!((MAX_LAG - 1.0).abs() < EPS);
        assert!((SEEK_BEHIND - 0.15).abs() < EPS);
        assert!((CATCH_UP_LAG - 0.4).abs() < EPS);
        assert!((CATCH_UP_RATE - 1.1).abs() < EPS);
        assert!((KEEP_BEHIND - 10.0).abs() < EPS);
    }
}
