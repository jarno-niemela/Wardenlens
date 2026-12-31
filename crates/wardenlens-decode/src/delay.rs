//! Whether a frame comes out much later than the frames before it did.
//!
//! When the decoder cannot decode a stretch of video it says nothing, and then fills the stretch with copies of the last picture. Media and arrival
//! time make no step there. What shows is the delay: more video than before was fed when such a frame comes out.
//!
//! ffmpeg has a delay of its own: 0.3 to 1.0 s of video at 5 to 25 pictures per second and up to 1.8 s at one, in a steady state that differs from
//! start to start (measured with ffmpeg 8.0.1). So a frame is compared with those before it, and only a very long delay counts by itself.

use std::collections::VecDeque;

/// More than this above the least delay of the last [`WINDOW`] frames is late.
const LATE_MS: u64 = 1000;
/// Late frames follow each other until the delay is back to this above the least one, so that nearly all copies are caught.
const BACK_MS: u64 = 400;
/// Any frame with a longer delay is late: the decoder, the host or the consumer cannot keep up, or the first pictures of the session were lost and the
/// frames have wrong times.
const TOO_LONG_MS: u64 = 3000;
/// Five seconds of frames. A longer stretch without a frame ends the session.
const WINDOW: usize = 25;

#[derive(Debug, Default)]
pub(crate) struct Delay {
    recent: VecDeque<u64>,
    late: bool,
}

impl Delay {
    /// The longest delay of the last [`WINDOW`] frames; `None` before the first one.
    pub(crate) fn longest(&self) -> Option<u64> {
        self.recent.iter().max().copied()
    }

    /// Forgets everything: a gap was reported, and the first frame after it is the new measure.
    pub(crate) fn restart(&mut self) {
        *self = Self::default();
    }

    /// True if a frame with this delay (the start of the newest fragment fed, less the frame's media time) is late.
    pub(crate) fn is_late(&mut self, delay_ms: u64) -> bool {
        let least = self.recent.iter().min().copied().unwrap_or(delay_ms);
        let above = delay_ms.saturating_sub(least);
        self.late = above > if self.late { BACK_MS } else { LATE_MS };
        self.recent.push_back(delay_ms);
        if self.recent.len() > WINDOW {
            self.recent.pop_front();
        }
        self.late || delay_ms > TOO_LONG_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn late(delays: impl IntoIterator<Item = u64>) -> Vec<usize> {
        let mut delay = Delay::default();
        let marked = delays.into_iter().map(|d| delay.is_late(d));
        marked
            .enumerate()
            .filter_map(|(k, late)| late.then_some(k))
            .collect()
    }

    /// The delays of ffmpeg 8.0.1 around 3 s of damaged video at 5 pictures per second.
    #[test]
    fn copies_over_a_damaged_stretch_are_late() {
        let hole = (0..15).map(|k| 3400 - k * 200);
        let delays = [600; 10].into_iter().chain(hole).chain([600; 10]);
        // Frame 10 is the first copy; those before the delay is normal again are not caught: two here, up to 7 with ffmpeg.
        assert_eq!(late(delays), (10..22).collect::<Vec<_>>());
    }

    #[test]
    fn a_second_above_the_least_delay_is_allowed_and_a_millisecond_more_is_not() {
        assert_eq!(late([500, 1500]), [0_usize; 0]);
        assert_eq!(late([500, 1501]), [1]);
        assert_eq!(late([500, 1501, 901, 900, 1500]), [1, 2]);
    }

    /// A slower host or consumer: late while it gets slower, normal again after five seconds.
    #[test]
    fn a_new_steady_delay_becomes_normal() {
        let delays = [500; 10].into_iter().chain([2500; 40]);
        assert_eq!(late(delays), (10..35).collect::<Vec<_>>());
    }

    #[test]
    fn a_restart_measures_from_there() {
        let mut delay = Delay::default();
        assert!(!delay.is_late(500) && delay.is_late(2000));
        delay.restart();
        assert!(!delay.is_late(2000) && !delay.is_late(2000));
    }

    #[test]
    fn over_three_seconds_is_late_for_ever() {
        assert_eq!(late([3000; 50]), [0_usize; 0]);
        assert_eq!(late([3001; 50]).len(), 50);
    }

    #[test]
    fn the_saw_tooth_of_one_picture_per_second_is_normal() {
        let delays = (0..50).map(|k| 1800 - k % 5 * 200);
        assert_eq!(late(delays), [0_usize; 0]);
    }
}
