//! Whether frames come out at the pace at which their video arrived.
//!
//! A join burst, or the backlog after a stall, brings seconds of video within milliseconds. Those pictures are older than their arrival time says.
//! Equal arrival times cannot show it, because a real clock goes on during a burst. So the two clocks are compared by how far each went.

use std::collections::VecDeque;

use wardenlens_core::time::MonoMs;

/// Media time may be this far ahead of arrival time, measured from the anchor.
const LEAD_MS: i64 = 1000;
/// The clocks run together again when, over the last [`WINDOW`] frames, media time gained at most this much. Video that arrives at up to 1.25 times
/// its own pace therefore counts as live.
const TOGETHER_MS: i64 = 200;
/// One second of frames.
const WINDOW: usize = 5;

/// Media time minus arrival time is constant for live video, but for jitter and the slow drift of the camera's clock.
#[derive(Debug, Default)]
pub(crate) struct Pace {
    /// The difference from which the lead is measured.
    anchor: Option<i64>,
    /// The differences of the last frames.
    recent: VecDeque<i64>,
}

impl Pace {
    /// Forgets everything: a gap was reported, and what follows is measured from there.
    pub(crate) fn restart(&mut self) {
        *self = Self::default();
    }

    /// True if the frame at `media_ms` belongs to video that came in faster than it was filmed.
    pub(crate) fn is_ahead(&mut self, media_ms: u64, arrival: MonoMs) -> bool {
        let signed = |ms| i64::try_from(ms).unwrap_or(i64::MAX);
        let now = signed(media_ms).saturating_sub(signed(arrival.as_millis()));
        let lowest = self.recent.iter().min();
        let together = self.recent.len() == WINDOW
            && lowest.is_some_and(|&low| now.saturating_sub(low) <= TOGETHER_MS);
        // A lower difference is video that came late, and what it lost can be caught up from there.
        let anchor = match self.anchor {
            Some(anchor) if !together => anchor.min(now),
            _ => now,
        };
        self.anchor = Some(anchor);
        self.recent.push_back(now);
        if self.recent.len() > WINDOW {
            self.recent.pop_front();
        }
        now.saturating_sub(anchor) > LEAD_MS
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::arithmetic_side_effects,
        reason = "test helpers on small numbers"
    )]

    use proptest::prelude::*;

    use super::*;

    /// The frames that are ahead; frame `k` arrives at `arrival(k)`.
    fn ahead(frames: u64, arrival: impl Fn(u64) -> u64) -> Vec<u64> {
        let mut pace = Pace::default();
        (0..frames)
            .filter(|&k| pace.is_ahead(k * 200, MonoMs::from_millis(arrival(k))))
            .collect()
    }

    /// 8 s within 40 ms (frame 39 is the last of it), then live. The clock goes on, so no two arrivals are equal.
    #[test]
    fn a_join_burst_is_ahead_from_the_second_second_until_it_is_live_for_one() {
        let marked = ahead(100, |k| {
            if k < 40 {
                9000 + k
            } else {
                9040 + (k - 39) * 200
            }
        });
        assert_eq!(marked, (6..43).collect::<Vec<_>>());
    }

    /// Live, nothing for 6 s, then the backlog within 60 ms, then live again.
    #[test]
    fn the_backlog_after_a_stall_is_ahead() {
        let mut pace = Pace::default();
        let marked: Vec<u64> = (0..100)
            .filter(|&k| {
                if k == 50 {
                    // The stall itself is a gap, which the timeline reports.
                    pace.restart();
                }
                let arrival = match k {
                    0..50 => k * 200,
                    50..80 => 16_000 + (k - 50) * 2,
                    _ => k * 200 + 60,
                };
                pace.is_ahead(k * 200, MonoMs::from_millis(arrival))
            })
            .collect();
        assert_eq!(marked, (56..84).collect::<Vec<_>>());
    }

    #[test]
    fn a_lead_of_one_second_is_allowed_and_a_millisecond_more_is_not() {
        for (arrival, want) in [(200, false), (199, true)] {
            let mut pace = Pace::default();
            assert!(!pace.is_ahead(0, MonoMs::from_millis(0)));
            assert_eq!(pace.is_ahead(1200, MonoMs::from_millis(arrival)), want);
        }
    }

    /// The second frame comes 0.9 s late, and the others with it: the lead counts from the late one, not from the first.
    #[test]
    fn what_a_late_start_catches_up_is_a_lead() {
        let marked = ahead(10, |k| if k == 0 { 0 } else { 1100 });
        assert_eq!(marked, [7, 8, 9]);
    }

    #[test]
    fn faster_than_filmed_by_more_than_a_quarter_adds_up() {
        assert_eq!(ahead(200, |k| k * 160), [0_u64; 0]);
        let marked = ahead(200, |k| k * 159);
        assert_eq!(marked, (25..200).collect::<Vec<_>>());
    }

    /// One fragment per second: five frames share an arrival.
    #[test]
    fn one_fragment_per_second_is_live() {
        assert_eq!(ahead(1000, |k| k / 5 * 1000), [0_u64; 0]);
    }

    /// Four days with a camera clock that is wrong by 0.05 %, which adds up to three minutes.
    #[test]
    fn a_drifting_clock_is_live_for_days() {
        for (part, whole) in [(1999, 2000), (2001, 2000)] {
            let marked = ahead(4 * 86_400 * 5, |k| k * 200 * part / whole);
            assert_eq!(marked, [0_u64; 0]);
        }
    }

    #[test]
    fn a_restart_measures_from_there() {
        let mut pace = Pace::default();
        assert!(!pace.is_ahead(0, MonoMs::from_millis(0)));
        pace.restart();
        assert!(!pace.is_ahead(5000, MonoMs::from_millis(1)));
    }

    proptest! {
        /// Pictures at 8 to 25 per second, each up to 0.9 s late, in order: never ahead.
        #[test]
        fn jitter_is_not_a_burst(fps in 8_u64..=25, late in prop::collection::vec(0_u64..900, 400)) {
            let gap = 1000 / fps;
            let mut arrivals: Vec<u64> = Vec::new();
            for (i, late) in (0_u64..).zip(late) {
                let before = arrivals.last().copied().unwrap_or(0);
                arrivals.push(before.max(i * gap + late));
            }
            let marked = ahead(399 * gap / 200, |k| {
                arrivals[usize::try_from(k * 200 / gap).unwrap()]
            });
            prop_assert_eq!(marked, [0_u64; 0]);
        }
    }
}
