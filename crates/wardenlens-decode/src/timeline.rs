//! Which fragment a frame belongs to. ffmpeg gives five frames per second of media time from the first fragment on, with nothing that says when a
//! frame's video arrived or that a frame only repeats the one before. Both follow from the media times of the fragments that were fed.

use std::collections::VecDeque;
use std::time::Duration;

use wardenlens_core::time::MonoMs;

use crate::frame::FRAMES_PER_SECOND;

/// The clock of live fragments (ADR 0008 section 1).
const TICKS_PER_SECOND: u64 = 90_000;
const TICKS_PER_FRAME: u64 = TICKS_PER_SECOND / FRAMES_PER_SECOND;
/// A longer step of media or arrival time is a gap.
const GAP_TICKS: u64 = TICKS_PER_SECOND;
const GAP_MS: u64 = 1000;
/// How far a frame may be ahead of the end of the fed video: the decoder rounds to its five frames per second.
const AHEAD_TICKS: u64 = TICKS_PER_SECOND;
/// Fragments that no frame has reached yet. A stream within the frame deadlines stays far below it; at the limit the oldest is forgotten, and a gap
/// before it is remembered.
const MAX_FRAGMENTS: usize = 4096;

#[derive(Debug, Clone, Copy)]
struct Fed {
    start: u64,
    arrival: MonoMs,
    after_gap: bool,
}

/// What a frame is labelled with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stamp {
    pub(crate) media: Duration,
    pub(crate) arrival: MonoMs,
    pub(crate) after_gap: bool,
}

/// The fragments fed to one child, and how many frames it gave.
#[derive(Debug, Default)]
pub(crate) struct Timeline {
    /// `tfdt` of the first fragment: media time zero.
    zero: Option<u64>,
    /// The newest fragment at or before the last frame, then the later ones.
    fed: VecDeque<Fed>,
    /// The end of the video fed so far, in ticks from `zero`.
    end: u64,
    frames: u64,
    /// A gap lay before a fragment that is forgotten.
    gap: bool,
    /// The arrival of the last frame, and the media time at which a frame had it first.
    standing: Option<(MonoMs, u64)>,
}

impl Timeline {
    /// A fragment is about to be written to the child.
    pub(crate) fn feed(&mut self, tfdt: u64, duration: u32, arrival: MonoMs) {
        let zero = *self.zero.get_or_insert(tfdt);
        let start = tfdt.saturating_sub(zero);
        let after_gap = self.fed.back().is_some_and(|last| {
            // Backwards in either clock is a gap too.
            let media = start.checked_sub(last.start);
            let waited = arrival.as_millis().checked_sub(last.arrival.as_millis());
            tfdt < zero
                || media.is_none_or(|step| step > GAP_TICKS)
                || waited.is_none_or(|step| step > GAP_MS)
        });
        self.end = self.end.max(start.saturating_add(u64::from(duration)));
        self.fed.push_back(Fed {
            start,
            arrival,
            after_gap,
        });
        if self.fed.len() > MAX_FRAGMENTS {
            self.forget_first();
        }
    }

    /// The label of the next frame; `None` if no fragment has reached its media time.
    pub(crate) fn next_frame(&mut self) -> Option<Stamp> {
        let at = self.frames.saturating_mul(TICKS_PER_FRAME);
        if at > self.end.saturating_add(AHEAD_TICKS) {
            return None;
        }
        while self.fed.get(1).is_some_and(|next| next.start <= at) {
            self.forget_first();
        }
        let current = *self.fed.front()?;
        // Between the two sides of a gap the decoder repeats the last picture before it.
        let inside = self.fed.get(1).is_some_and(|next| next.after_gap) && at > current.start;
        let standing = match self.standing {
            Some((arrival, since)) if arrival == current.arrival => since,
            _ => at,
        };
        self.standing = Some((current.arrival, standing));
        let stood_still = at.saturating_sub(standing) > GAP_TICKS;
        self.frames = self.frames.saturating_add(1);
        Some(Stamp {
            media: Duration::from_millis(at / (TICKS_PER_SECOND / 1000)),
            arrival: current.arrival,
            after_gap: std::mem::take(&mut self.gap) || inside || stood_still,
        })
    }

    /// The next fragment becomes the current one, and its gap the next frame's.
    fn forget_first(&mut self) {
        self.fed.pop_front();
        self.gap |= self.fed.front().is_some_and(|f| f.after_gap);
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::arithmetic_side_effects,
        clippy::as_conversions,
        reason = "test helpers on small numbers"
    )]

    use proptest::prelude::*;

    use super::*;

    /// Fragments as (start in ms, arrival in ms), each up to the next one, fed at once; then `frames` labels as (arrival, gap).
    fn labels(fed: &[(u64, u64)], frames: usize) -> Vec<(u64, bool)> {
        let mut line = Timeline::default();
        for (i, &(start, arrival)) in fed.iter().enumerate() {
            let next = fed.get(i + 1).map_or(start + 40, |f| f.0);
            let duration = u32::try_from(next.saturating_sub(start) * 90).unwrap();
            // Media time zero is the first fragment, whatever its tfdt.
            line.feed(
                7_000_000 + start * 90,
                duration,
                MonoMs::from_millis(arrival),
            );
        }
        (0..frames)
            .map(|k| {
                let stamp = line.next_frame().unwrap();
                assert_eq!(stamp.media, Duration::from_millis(200 * k as u64));
                (stamp.arrival.as_millis(), stamp.after_gap)
            })
            .collect()
    }

    /// The frames that say "gap".
    fn gaps(fed: &[(u64, u64)], frames: usize) -> Vec<usize> {
        let all = labels(fed, frames);
        (0..frames).filter(|&k| all[k].1).collect()
    }

    /// One fragment every 100 ms of media time from `from` to before `to`, arriving `late` after their media time.
    fn steady(from: u64, to: u64, late: u64) -> impl Iterator<Item = (u64, u64)> {
        (from..to).step_by(100).map(move |t| (t, t + late))
    }

    #[test]
    fn a_frame_has_the_arrival_of_the_newest_fragment_at_or_before_it() {
        let fed = [(0, 50), (199, 60), (200, 70), (201, 80), (399, 90)];
        assert_eq!(labels(&fed, 3), [(50, false), (70, false), (90, false)]);
    }

    #[test]
    fn steady_video_has_no_gap() {
        let fed: Vec<_> = steady(0, 5000, 30).collect();
        assert_eq!(gaps(&fed, 25), [0_usize; 0]);
        // One frame per second is slow, not a gap.
        let slow: Vec<_> = (0..6).map(|s| (s * 1000, s * 1000)).collect();
        assert_eq!(gaps(&slow, 26), [0_usize; 0]);
    }

    /// The case of the review of #814: media time jumps by 5 s, the arrival time does not, and the decoder repeats one picture 25 times.
    #[test]
    fn every_repeat_over_a_media_jump_says_so_though_the_arrival_goes_on() {
        let jump = (6000..8000).step_by(100).map(|t| (t, t - 4900));
        let fed: Vec<_> = steady(0, 1100, 0).chain(jump).collect();
        // The last fragment before the jump starts at 1.0 s, which frame 5 shows; frame 30 is the first picture after it.
        assert_eq!(gaps(&fed, 36), (6..=30).collect::<Vec<_>>());
    }

    #[test]
    fn a_step_of_one_second_is_no_gap_and_one_tick_more_is() {
        let mut line = Timeline::default();
        line.feed(0, 90_000, MonoMs::from_millis(0));
        line.feed(90_000, 90_001, MonoMs::from_millis(1000));
        line.feed(180_001, 0, MonoMs::from_millis(1500));
        let gaps: Vec<bool> = (0..12)
            .map(|_| line.next_frame().unwrap().after_gap)
            .collect();
        let want: Vec<bool> = (0..12).map(|k| k > 5).collect();
        assert_eq!(gaps, want);
    }

    #[test]
    fn a_step_of_the_arrival_time_is_a_gap_though_the_media_time_goes_on() {
        let late = steady(1000, 2000, 1001);
        let fed: Vec<_> = steady(0, 1000, 0).chain(late).collect();
        // From 0.9 s (arrived 900) to 1.0 s (arrived 2001).
        assert_eq!(gaps(&fed, 10), [5]);
        let on_time = steady(1000, 2000, 900);
        let fed: Vec<_> = steady(0, 1000, 0).chain(on_time).collect();
        assert_eq!(gaps(&fed, 10), [0_usize; 0]);
    }

    #[test]
    fn a_step_backwards_of_either_clock_is_a_gap() {
        let media = [(0, 0), (500, 500), (300, 600), (700, 700)];
        assert_eq!(gaps(&media, 5), [3]);
        let before_zero = {
            let mut line = Timeline::default();
            line.feed(9000, 9000, MonoMs::from_millis(0));
            line.feed(0, 9000, MonoMs::from_millis(100));
            line.next_frame().unwrap().after_gap
        };
        assert!(before_zero);
        let arrival = [(0, 1000), (200, 900), (400, 1000)];
        assert_eq!(gaps(&arrival, 3), [1]);
    }

    #[test]
    fn frames_that_come_while_the_arrival_stands_still_say_so_after_a_second() {
        // Fragments that all arrived at once, then some on time.
        let burst = (0..2000).step_by(100).map(|t| (t, 5000));
        let fed: Vec<_> = burst.chain(steady(2000, 3000, 3100)).collect();
        assert_eq!(gaps(&fed, 14), [6, 7, 8, 9]);
    }

    #[test]
    fn a_frame_too_far_ahead_of_the_video_has_no_label() {
        assert_eq!(Timeline::default().next_frame(), None);
        let mut line = Timeline::default();
        line.feed(0, 18_000, MonoMs::from_millis(0));
        // The video ends at 0.2 s; one second more is allowed.
        let given = std::iter::from_fn(|| line.next_frame()).take(100).count();
        assert_eq!(given, 7);
    }

    #[test]
    fn fragments_that_no_frame_reaches_are_bounded_and_their_gap_is_kept() {
        let mut line = Timeline::default();
        line.feed(0, 1, MonoMs::from_millis(0));
        line.feed(200_000, 1, MonoMs::from_millis(0));
        for i in 0..10_000 {
            line.feed(200_001 + i, 1, MonoMs::from_millis(0));
            assert!(line.fed.len() <= MAX_FRAGMENTS);
        }
        assert!(line.next_frame().unwrap().after_gap);
    }

    proptest! {
        /// Whatever the fragments, the arrival is that of the newest one at or before the frame, found here by looking at all of them.
        #[test]
        fn arrivals_agree_with_a_plain_search(steps in prop::collection::vec((1_u64..700, 0_u64..700), 1..60)) {
            let mut fed = vec![(0, 0)];
            for (media, arrival) in steps {
                let last = fed[fed.len() - 1];
                fed.push((last.0 + media, last.1 + arrival));
            }
            let frames = usize::try_from(fed[fed.len() - 1].0 / 200).unwrap() + 1;
            for (k, (arrival, gap)) in labels(&fed, frames).into_iter().enumerate() {
                let at = 200 * k as u64;
                let want = fed.iter().rfind(|f| f.0 <= at).unwrap().1;
                prop_assert_eq!(arrival, want);
                // No step is over a second, so only a still arrival can be a gap.
                let since = fed.iter().find(|f| f.1 == want).unwrap().0;
                prop_assert!(!gap || at - since > 1000);
            }
        }
    }
}
