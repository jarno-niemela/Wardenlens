//! The client live-edge policy (ADR 0008 section 8, the policy its measurement used), as pure functions.
//!
//! Every [`POLL_MS`], if `currentTime` is outside the buffered ranges or more than [`MAX_LAG`] seconds behind the end
//! of the newest one, seek to `end - SEEK_BEHIND` (this also hops a loss gap); play at [`CATCH_UP_RATE`] while more
//! than [`CATCH_UP_LAG`] behind, else at 1.0. Every [`TRIM_EVERY_MS`] remove what is more than [`KEEP_BEHIND`]
//! seconds before `currentTime`.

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

/// The end of the range to remove (`remove(0, end)`), or `None` while there is nothing that old.
#[must_use]
pub fn trim_before(current: f64) -> Option<f64> {
    let end = current - KEEP_BEHIND;
    (current.is_finite() && end > 0.0).then_some(end)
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

    #[test]
    fn a_non_finite_time_changes_nothing() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let got = decide(bad, &[(0.0, 5.0)]);
            assert_eq!((got.seek_to, got.rate.to_bits()), (None, 1.0_f64.to_bits()));
            let got = decide(1.0, &[(0.0, bad)]);
            assert_eq!(got.seek_to, None);
            assert_eq!(trim_before(bad), None);
        }
    }

    #[test]
    fn trimming_keeps_ten_seconds() {
        assert_eq!(trim_before(0.0), None);
        assert_eq!(trim_before(10.0), None);
        assert_eq!(trim_before(10.5), Some(0.5));
        assert!(near(trim_before(100.0), Some(90.0)));
        assert_eq!(trim_before(-5.0), None);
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
