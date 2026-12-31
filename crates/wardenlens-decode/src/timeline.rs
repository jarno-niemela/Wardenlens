//! Which fragment a frame belongs to. ffmpeg gives five frames per second of media time from the first fragment on, with nothing that says when a
//! frame's video arrived or that a frame only repeats the one before. Both follow from the media times of the fragments that were fed.

use std::collections::VecDeque;
use std::time::Duration;

use wardenlens_core::time::MonoMs;

use crate::delay::Delay;
use crate::frame::FRAMES_PER_SECOND;
use crate::intake::{Held, MOST_HELD};
use crate::pace::Pace;

/// The clock of live fragments (ADR 0008 section 1).
const TICKS_PER_SECOND: u64 = 90_000;
const TICKS_PER_FRAME: u64 = TICKS_PER_SECOND / FRAMES_PER_SECOND;
/// A longer step of media or arrival time is a gap.
const GAP_TICKS: u64 = TICKS_PER_SECOND;
const GAP_MS: u64 = 1000;
/// How far a frame may be ahead of the end of the fed video: the decoder rounds to its five frames per second.
const AHEAD_TICKS: u64 = TICKS_PER_SECOND;
/// After the decoder complained, frames are damaged up to this long after the newest video fed by then. That covers the pictures the text is about, however
/// late they come out, and bridges the damaged pictures between two complaints that it takes for good.
const DAMAGED_TICKS: u64 = TICKS_PER_SECOND;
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
    pub(crate) damaged: bool,
    /// It is of the last video before a gap or before the end, and nobody can judge it: that video went unseen.
    pub(crate) lost: bool,
}

/// How long a fragment lasts.
pub(crate) fn length(ticks: u32) -> Duration {
    Duration::from_millis(u64::from(ticks) / (TICKS_PER_SECOND / 1000))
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
    pace: Pace,
    delay: Delay,
    /// Frames up to this media time are damaged.
    damaged_to: Option<u64>,
    input_ended: bool,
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

    pub(crate) const fn input_ended(&mut self) {
        self.input_ended = true;
    }

    /// The label of the next frame; `None` if no fragment has reached its media time. `complained`: the decoder wrote an error since the last frame.
    pub(crate) fn next_frame(&mut self, complained: bool) -> Option<Stamp> {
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
        let passed_gap = std::mem::take(&mut self.gap);
        if passed_gap {
            self.pace.restart();
            self.delay.restart();
        }
        let media_ms = at / (TICKS_PER_SECOND / 1000);
        let ahead = self.pace.is_ahead(media_ms, current.arrival);
        let newest = self.fed.back()?.start;
        let fed_ms = newest / (TICKS_PER_SECOND / 1000);
        let late = self.delay.is_late(fed_ms.saturating_sub(media_ms));
        if complained {
            self.damaged_to = Some(newest.max(at).saturating_add(DAMAGED_TICKS));
        }
        let damaged = self.damaged_to.is_some_and(|to| at <= to);
        self.frames = self.frames.saturating_add(1);
        let after_gap = passed_gap || inside || ahead || late || damaged;
        // The first frame at or after a picture shows it, and the others are copies.
        let is_copy = inside && at >= current.start.saturating_add(TICKS_PER_FRAME);
        let is_last = self.input_ended || self.fed.iter().skip(1).any(|fed| fed.after_gap);
        Some(Stamp {
            media: Duration::from_millis(media_ms),
            arrival: current.arrival,
            after_gap,
            damaged,
            lost: after_gap && is_last && !is_copy,
        })
    }

    /// The video whose frames are still to come, and how much of that the decoder normally holds.
    pub(crate) fn held(&self) -> Held {
        let next = self.frames.saturating_mul(TICKS_PER_FRAME);
        let newest = self.fed.back().map_or(0, |fed| fed.start);
        let ms = newest.saturating_sub(next) / (TICKS_PER_SECOND / 1000);
        let longest = self.delay.longest().map(Duration::from_millis);
        Held {
            now: Duration::from_millis(ms),
            normal: longest.map_or(MOST_HELD, |delay| delay.min(MOST_HELD)),
        }
    }

    /// Whether the decoder gave all that ffmpeg gives when its input ends well: the frames before the end of the video, rounded to the nearest one.
    /// So it leaves up to 0.2 s of video out by itself, which cannot be told from here.
    pub(crate) const fn is_empty(&self) -> bool {
        self.frames >= self.end.saturating_add(TICKS_PER_FRAME / 2) / TICKS_PER_FRAME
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

    /// Fragments as (start in ms, arrival in ms), each up to the next one; then `frames` labels as (arrival, gap). Each frame comes out as soon
    /// as a later fragment is fed.
    fn labels(fed: &[(u64, u64)], frames: usize) -> Vec<(u64, bool)> {
        let mut line = Timeline::default();
        let mut waiting = fed.iter().enumerate();
        let mut newest = None;
        (0..frames)
            .map(|k| {
                let at = 200 * k as u64;
                while newest.is_none_or(|start: u64| start <= at)
                    && let Some((i, &(start, arrival))) = waiting.next()
                {
                    let next = fed.get(i + 1).map_or(start + 40, |f| f.0);
                    let duration = u32::try_from(next.saturating_sub(start) * 90).unwrap();
                    // Media time zero is the first fragment, whatever its tfdt.
                    line.feed(
                        7_000_000 + start * 90,
                        duration,
                        MonoMs::from_millis(arrival),
                    );
                    newest = Some(start);
                }
                let stamp = line.next_frame(false).unwrap();
                assert_eq!(stamp.media, Duration::from_millis(at));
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

    /// The longest delay of the last frames is normal, and never more than 1.8 s.
    #[test]
    fn what_the_decoder_normally_holds_follows_from_its_last_frames() {
        let ms = Duration::from_millis;
        for (delay, normal) in [(400, 400), (1800, 1800), (2400, 1800)] {
            let mut line = Timeline::default();
            line.feed(0, 9000, MonoMs::from_millis(0));
            assert_eq!(line.held().normal, MOST_HELD, "nothing is known yet");
            for at in (100..=delay).step_by(100) {
                line.feed(at * 90, 9000, MonoMs::from_millis(at));
            }
            assert_eq!(line.held().now, ms(delay));
            line.next_frame(false).unwrap();
            let held = line.held();
            assert_eq!((held.now, held.normal), (ms(delay - 200), ms(normal)));
        }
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
        // Frame 5 itself comes out when the video after the jump was fed, which looks late.
        assert_eq!(gaps(&fed, 36), (5..=30).collect::<Vec<_>>());
    }

    #[test]
    fn a_step_of_one_second_is_no_gap_and_one_tick_more_is() {
        let mut line = Timeline::default();
        line.feed(0, 90_000, MonoMs::from_millis(0));
        line.feed(90_000, 90_001, MonoMs::from_millis(1000));
        line.feed(180_001, 0, MonoMs::from_millis(1500));
        let gaps: Vec<bool> = (0..12)
            .map(|_| line.next_frame(false).unwrap().after_gap)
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

    /// The camera is silent for 3 s after 2.0 s of video, of which the decoder holds 0.6 s back. The video after the silence pushes that out, too
    /// late to be judged. The copies that fill the gap show nothing new, so nothing of them is lost.
    #[test]
    fn video_that_is_held_back_over_a_gap_is_lost_and_the_copies_of_it_are_not() {
        for silence in [0, 3000] {
            let mut line = Timeline::default();
            let mut lost = Vec::new();
            let mut frames = 0;
            for i in 0..20_u64 {
                let start = i * 200 + if i < 10 { 0 } else { silence };
                line.feed(start * 90, 18_000, MonoMs::from_millis(start));
                while frames * 200 + 600 <= start {
                    let stamp = line.next_frame(false).unwrap();
                    assert!(stamp.after_gap || !stamp.lost);
                    lost.extend(stamp.lost.then_some(frames));
                    frames += 1;
                }
            }
            let expected = if silence == 0 { vec![] } else { vec![7, 8, 9] };
            assert_eq!(lost, expected, "{silence}");
        }
    }

    /// The last picture before the gap is at 0.3 s, and the frame of 0.4 s is the first that shows it.
    #[test]
    fn the_first_frame_after_the_last_picture_is_no_copy() {
        let mut line = Timeline::default();
        for start in [0, 100, 200, 300, 3300] {
            line.feed(start * 90, 9000, MonoMs::from_millis(start));
            if start == 300 {
                (0..2).for_each(|_| assert!(!line.next_frame(false).unwrap().after_gap));
            }
        }
        let frames = [400, 600].map(|_| line.next_frame(false).unwrap());
        assert_eq!(
            frames.map(|f| (f.after_gap, f.lost)),
            [(true, true), (true, false)]
        );
    }

    #[test]
    fn damaged_video_is_lost_only_before_a_gap_or_the_end() {
        for ends in [false, true] {
            let mut line = Timeline::default();
            for i in 0..5 {
                line.feed(i * 18_000, 18_000, MonoMs::from_millis(i * 200));
            }
            if ends {
                line.input_ended();
            }
            assert!(!line.next_frame(false).unwrap().lost);
            let stamp = line.next_frame(true).unwrap();
            assert_eq!((stamp.damaged, stamp.lost), (true, ends));
        }
    }

    /// Measured with ffmpeg 8.0.1 in `tests/intake.rs`: a video of 4.29 s gives 21 frames, not 22.
    #[test]
    fn nothing_is_left_when_every_frame_before_the_end_came_out() {
        for (end, frames) in [(200, 1), (299, 1), (300, 2), (400, 2), (4286, 21)] {
            let mut line = Timeline::default();
            assert!(line.is_empty(), "nothing was fed");
            let last = end - 100;
            line.feed(0, 9000, MonoMs::from_millis(0));
            line.feed(last * 90, 9000, MonoMs::from_millis(last));
            for n in 0..frames {
                assert!(!line.is_empty(), "{end}: after {n} frames");
                line.next_frame(false).unwrap();
            }
            assert!(line.is_empty(), "{end}");
        }
    }

    #[test]
    fn a_step_backwards_of_either_clock_is_a_gap() {
        let media = [(0, 0), (500, 500), (300, 600), (700, 700)];
        assert_eq!(gaps(&media, 5), [3]);
        let before_zero = {
            let mut line = Timeline::default();
            line.feed(9000, 9000, MonoMs::from_millis(0));
            line.feed(0, 9000, MonoMs::from_millis(100));
            line.next_frame(false).unwrap().after_gap
        };
        assert!(before_zero);
        let arrival = [(0, 1000), (200, 900), (400, 1000)];
        assert_eq!(gaps(&arrival, 3), [1]);
    }

    #[test]
    fn a_burst_is_marked_from_its_second_second_until_the_video_is_live_for_one() {
        // Fragments that arrived within 20 ms, then some on time.
        let burst = (0..2000).step_by(100).map(|t| (t, 5000 + t / 100));
        let fed: Vec<_> = burst.chain(steady(2000, 4000, 3100)).collect();
        assert_eq!(gaps(&fed, 20), (6..14).collect::<Vec<_>>());
        // After a gap in the arrival time the same, but the gap itself is marked too.
        let stalled = (1000..3000).step_by(100).map(|t| (t, 3000 + t / 100));
        let fed: Vec<_> = steady(0, 1000, 0).chain(stalled).collect();
        assert_eq!(gaps(&fed, 15), [5, 11, 12, 13, 14]);
    }

    /// 15 pictures per second on time. The decoder gives nothing from 2 s to 5 s, and then all that is due.
    #[test]
    fn frames_withheld_for_3_s_say_so_though_no_clock_makes_a_step() {
        let mut line = Timeline::default();
        let mut marked = Vec::new();
        for i in 0..120 {
            line.feed(i * 6000, 6000, MonoMs::from_millis(i * 1000 / 15));
            if (30..75).contains(&i) {
                continue;
            }
            // The normal delay is six pictures.
            while marked.len() as u64 * 18_000 + 36_000 <= i * 6000 {
                marked.push(line.next_frame(false).unwrap().after_gap);
            }
        }
        // Frames up to 1.4 s were out before; up to 4.4 s the others come at once, and all but the last second or less say so.
        let late: Vec<_> = (0..marked.len()).filter(|&k| marked[k]).collect();
        assert_eq!(late, (8..=20).collect::<Vec<_>>());
    }

    /// Before the gap a frame comes with 0.2 s of video after it, afterwards with 2 s: the first frame after the gap is the new measure.
    #[test]
    fn the_delay_is_measured_anew_after_a_gap() {
        // The video goes from 1.0 s to 3.0 s.
        let starts = (0..=1000).step_by(200).chain((3000..12_000).step_by(200));
        let mut starts = starts.peekable();
        let mut line = Timeline::default();
        let mut calm = Vec::new();
        for k in 0..40_u64 {
            let ahead = if k < 5 { 200 } else { 2000 };
            while let Some(ms) = starts.next_if(|&ms| ms <= k * 200 + ahead) {
                line.feed(ms * 90, 18_000, MonoMs::from_millis(ms));
            }
            if !line.next_frame(false).unwrap().after_gap {
                calm.push(k);
            }
        }
        // Frame 5 shows 1.0 s and frame 15 is the first one after the gap.
        assert_eq!(calm, (0..5).chain(16..40).collect::<Vec<_>>());
    }

    /// The decoder complains while pictures up to 2.0 s are fed and frame 7 (1.4 s) comes out.
    #[test]
    fn frames_are_damaged_until_a_second_after_the_newest_video_at_the_complaint() {
        let mut line = Timeline::default();
        let mut damaged = Vec::new();
        for k in 0..60_u64 {
            line.feed(k * 18_000, 18_000, MonoMs::from_millis(k * 200));
            if let Some(frame) = k.checked_sub(3) {
                let stamp = line.next_frame([7, 9, 40].contains(&frame)).unwrap();
                assert_eq!(stamp.after_gap, stamp.damaged);
                if stamp.damaged {
                    damaged.push(frame);
                }
            }
        }
        // Frame 9 comes with 2.4 s fed and frame 40 with 8.6 s: up to 3.4 s and 9.6 s.
        assert_eq!(damaged, (7..=17).chain(40..=48).collect::<Vec<_>>());
    }

    /// One picture lasts 5 s and frames from the middle of it come out: the second counts from the frame then.
    #[test]
    fn a_complaint_in_a_long_fragment_lasts_a_second_too() {
        let mut line = Timeline::default();
        line.feed(0, 450_000, MonoMs::from_millis(0));
        let damaged: Vec<_> = (0..25_u64)
            .filter(|&k| line.next_frame(k == 10).unwrap().damaged)
            .collect();
        assert_eq!(damaged, (10..=15).collect::<Vec<_>>());
    }

    /// The delay measured with ffmpeg 8 at one picture per second: with the picture of second `n` come the frames up to second `n - 1`.
    #[test]
    fn one_picture_per_second_is_live() {
        let mut line = Timeline::default();
        for second in 0..20_u64 {
            line.feed(second * 90_000, 90_000, MonoMs::from_millis(second * 1000));
            for _ in 0..if second < 2 { second } else { 5 } {
                assert!(
                    !line.next_frame(false).unwrap().after_gap,
                    "second {second}"
                );
            }
        }
    }

    #[test]
    fn a_frame_too_far_ahead_of_the_video_has_no_label() {
        assert_eq!(Timeline::default().next_frame(false), None);
        let mut line = Timeline::default();
        line.feed(0, 18_000, MonoMs::from_millis(0));
        // The video ends at 0.2 s; one second more is allowed.
        let given = std::iter::from_fn(|| line.next_frame(false))
            .take(100)
            .count();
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
        assert!(line.next_frame(false).unwrap().after_gap);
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
            // How late a frame's video came, at most so far.
            let mut highest = 0;
            for (k, (arrival, gap)) in labels(&fed, frames).into_iter().enumerate() {
                let at = 200 * k as u64;
                let want = fed.iter().rfind(|f| f.0 <= at).unwrap().1;
                prop_assert_eq!(arrival, want);
                // No step is over a second, so only video that gained a second can be marked.
                highest = highest.max(want + 1_000_000 - at);
                prop_assert!(!gap || highest - (want + 1_000_000 - at) > 1000);
            }
        }
    }
}
