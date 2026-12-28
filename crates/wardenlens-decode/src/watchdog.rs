//! The deadlines of one session (ADR 0017 section 2): 10 s to the first frame, then 5 s between frames while fragments arrive.
//!
//! Only the child's own time counts. A camera that is silent and a consumer that is slow stop the clock.

use std::time::Duration;

use tokio::time::Instant;
use wardenlens_core::live::LiveEndReason;

use crate::end::DecodeEnd;

const FIRST_FRAME: Duration = Duration::from_secs(10);
/// Between two frames, and for a child to finish after its input ended.
pub(crate) const NEXT_FRAME: Duration = Duration::from_secs(5);
/// Without a fragment for this long the camera is silent, and the wait for a frame starts again with the next one.
const SILENT: Duration = Duration::from_millis(2500);
/// The longest time between two looks: a frame or a fragment can start a deadline that is nearer than the one that was running.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// What the watchdog says now.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// Nothing is wrong now.
    LookAgain(Instant),
    /// The session is over.
    Expired(DecodeEnd),
}

/// What happened when, on the runtime's monotonic clock.
#[derive(Debug)]
pub(crate) struct Watchdog {
    started: Instant,
    first_frame: Option<Instant>,
    last_frame: Option<Instant>,
    /// Since when fragments arrive (or one waits to be written) without a frame coming out.
    waiting: Option<Instant>,
    /// When the last fragment was written.
    fed: Option<Instant>,
    writing: bool,
    /// The frame that was read last still waits for room in the queue.
    consumer_busy: bool,
    input_ended: Option<(LiveEndReason, Instant)>,
}

impl Watchdog {
    pub(crate) const fn new(now: Instant) -> Self {
        Self {
            started: now,
            first_frame: None,
            last_frame: None,
            waiting: None,
            fed: None,
            writing: false,
            consumer_busy: false,
            input_ended: None,
        }
    }

    pub(crate) fn write_started(&mut self, now: Instant) {
        self.writing = true;
        if self.waiting.is_none() || self.is_silent(now) {
            self.waiting = Some(now);
        }
    }

    pub(crate) const fn write_done(&mut self, now: Instant) {
        self.writing = false;
        self.fed = Some(now);
    }

    pub(crate) const fn input_ended(&mut self, reason: LiveEndReason, now: Instant) {
        self.input_ended = Some((reason, now));
    }

    /// The reason, once the input has ended.
    pub(crate) fn end_of_input(&self) -> Option<LiveEndReason> {
        self.input_ended.map(|(reason, _)| reason)
    }

    pub(crate) const fn frame_read(&mut self) {
        self.consumer_busy = true;
    }

    pub(crate) fn frame_queued(&mut self, now: Instant) {
        self.consumer_busy = false;
        self.first_frame.get_or_insert(now);
        self.last_frame = Some(now);
        self.waiting = self.writing.then_some(now);
    }

    /// How long frames came.
    pub(crate) fn frames_for(&self) -> Duration {
        self.first_frame
            .zip(self.last_frame)
            .map_or(Duration::ZERO, |(first, last)| {
                last.saturating_duration_since(first)
            })
    }

    fn is_silent(&self, now: Instant) -> bool {
        self.fed
            .is_none_or(|fed| now.saturating_duration_since(fed) > SILENT)
    }

    pub(crate) fn verdict(&self, now: Instant) -> Verdict {
        let next_look = now.checked_add(LOOK_EVERY).unwrap_or(now);
        let (since, limit, end) = if self.consumer_busy {
            return Verdict::LookAgain(next_look);
        } else if let Some((reason, at)) = self.input_ended {
            let since = self.last_frame.map_or(at, |frame| frame.max(at));
            (since, NEXT_FRAME, DecodeEnd::InputEnded(reason))
        } else if self.first_frame.is_none() {
            let silent = !self.writing && self.is_silent(now);
            let end = if silent {
                DecodeEnd::SilentVideo
            } else {
                DecodeEnd::NoFirstFrame
            };
            (self.started, FIRST_FRAME, end)
        } else if let Some(waiting) = self.waiting
            && (self.writing || !self.is_silent(now))
        {
            (waiting, NEXT_FRAME, DecodeEnd::Stalled)
        } else {
            return Verdict::LookAgain(next_look);
        };
        match since.checked_add(limit) {
            Some(deadline) if now < deadline => Verdict::LookAgain(deadline.min(next_look)),
            _ => Verdict::Expired(end),
        }
    }
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::arithmetic_side_effects,
        reason = "test helpers on small numbers"
    )]

    use super::*;

    struct Run {
        dog: Watchdog,
        zero: Instant,
    }

    impl Run {
        fn new() -> Self {
            let zero = Instant::now();
            let dog = Watchdog::new(zero);
            Self { dog, zero }
        }
        fn at(&self, ms: u64) -> Instant {
            self.zero + Duration::from_millis(ms)
        }
        fn fragment(&mut self, ms: u64) {
            self.dog.write_started(self.at(ms));
            self.dog.write_done(self.at(ms));
        }
        fn frame(&mut self, ms: u64) {
            self.dog.frame_read();
            self.dog.frame_queued(self.at(ms));
        }
        fn end(&self, ms: u64) -> Option<String> {
            match self.dog.verdict(self.at(ms)) {
                Verdict::Expired(end) => Some(format!("{end:?}")),
                Verdict::LookAgain(at) => {
                    assert!(at > self.at(ms), "the watchdog would spin");
                    assert!(at <= self.at(ms + 1000), "a new deadline would be missed");
                    None
                }
            }
        }
    }

    #[test]
    fn the_first_frame_has_10_s() {
        let mut run = Run::new();
        run.fragment(7_500);
        assert_eq!(run.end(9_999), None);
        assert_eq!(run.end(10_000).unwrap(), "NoFirstFrame");
        // A write that never ends is not a silent camera.
        let mut run = Run::new();
        run.dog.write_started(run.at(0));
        assert_eq!(run.end(10_000).unwrap(), "NoFirstFrame");
    }

    #[test]
    fn a_camera_that_goes_silent_before_the_first_frame_is_its_own_cause() {
        let mut run = Run::new();
        // The init segment, and nothing else.
        run.fragment(0);
        assert_eq!(run.end(9_999), None);
        assert_eq!(run.end(10_000).unwrap(), "SilentVideo");
        run.fragment(7_499);
        assert_eq!(run.end(10_000).unwrap(), "SilentVideo");
    }

    #[test]
    fn the_next_frame_has_5_s_while_fragments_arrive() {
        let mut run = Run::new();
        run.frame(1_000);
        for ms in (1_100..=6_100).step_by(100) {
            assert_eq!(run.end(ms - 1), None);
            run.fragment(ms);
        }
        assert_eq!(run.end(6_100).unwrap(), "Stalled");
        run.frame(6_100);
        assert_eq!(run.end(6_100), None);
    }

    #[test]
    fn a_silent_camera_is_not_the_decoders_fault() {
        let mut run = Run::new();
        run.frame(0);
        run.fragment(1_000);
        assert_eq!(run.end(60_000), None);
        // The wait starts with the video.
        run.fragment(60_000);
        assert_eq!(run.end(62_000), None);
        for ms in (62_000..65_000).step_by(1_000) {
            run.fragment(ms);
        }
        assert_eq!(run.end(64_999), None);
        assert_eq!(run.end(65_000).unwrap(), "Stalled");
    }

    #[test]
    fn a_fragment_that_is_never_read_is_a_stall() {
        let mut run = Run::new();
        run.frame(0);
        run.dog.write_started(run.at(1_000));
        assert_eq!(run.end(5_999), None);
        assert_eq!(run.end(6_000).unwrap(), "Stalled");
        // A frame shows that the child lives, though the write still waits.
        run.frame(6_000);
        assert_eq!(run.end(10_999), None);
        assert_eq!(run.end(11_000).unwrap(), "Stalled");
    }

    #[test]
    fn a_slow_consumer_stops_the_clock() {
        let mut run = Run::new();
        run.frame(0);
        run.dog.write_started(run.at(100));
        run.dog.frame_read();
        assert_eq!(run.end(600_000), None);
        run.dog.frame_queued(run.at(600_000));
        assert_eq!(run.end(604_999), None);
        assert_eq!(run.end(605_000).unwrap(), "Stalled");
    }

    #[test]
    fn after_the_input_the_child_has_5_s_from_its_last_frame() {
        let mut run = Run::new();
        run.fragment(0);
        run.dog.input_ended(LiveEndReason::Lagged, run.at(1_000));
        assert_eq!(run.end(5_999), None);
        assert_eq!(run.end(6_000).unwrap(), "InputEnded(Lagged)");
        run.frame(3_000);
        assert_eq!(run.end(7_999), None);
        assert_eq!(run.end(8_000).unwrap(), "InputEnded(Lagged)");
        assert_eq!(run.dog.end_of_input(), Some(LiveEndReason::Lagged));
    }

    #[test]
    fn frames_for_is_from_the_first_to_the_last_frame() {
        let mut run = Run::new();
        assert_eq!(run.dog.frames_for(), Duration::ZERO);
        run.frame(2_000);
        run.frame(3_000);
        run.frame(62_000);
        assert_eq!(run.dog.frames_for(), Duration::from_secs(60));
    }
}
