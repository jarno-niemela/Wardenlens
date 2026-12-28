//! The state from frame to frame: warm-up, light steps and mode changes.

use super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::background::Background;
use super::constants::{
    LIGHT_STEP_CELLS, SETTLING_FRAMES, SETTLING_RATE, STEADY_RATE, WARM_UP_FRAMES,
};
use super::frame::{Frame, FrameTime};
use super::picture::{Mode, is_plain};
use super::track::Tracker;

/// How well the background is known, with the frames until the next phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WarmUp(u8),
    Settling(u8),
    Steady,
}

/// Finds what moves in the pictures of one camera (ADR 0017 section 3).
///
/// It needs about 1.3 MB, all allocated by [`new`](Self::new).
///
/// ```
/// use wardenlens_core::motion::{Activity, FRAME_BYTES, Frame, FrameTime, MotionAnalyser};
/// use wardenlens_core::time::{DurationMs, MonoMs};
///
/// let mut analyser = MotionAnalyser::new();
/// let grey = vec![128; FRAME_BYTES];
/// let frame = Frame::try_from(grey.as_slice())?;
/// let time = FrameTime {
///     media: DurationMs::from_millis(0),
///     arrival: MonoMs::from_millis(0),
/// };
/// assert_eq!(analyser.push(frame, time).activity, Activity::WarmingUp);
/// # Ok::<(), wardenlens_core::motion::FrameSizeError>(())
/// ```
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub struct MotionAnalyser {
    background: Background,
    tracker: Tracker,
    phase: Phase,
    mode: Option<Mode>,
    /// The time of the last frame; `None` when the next one starts anew.
    last: Option<FrameTime>,
    next_frame: u64,
}

impl Default for MotionAnalyser {
    fn default() -> Self {
        Self::new()
    }
}

impl MotionAnalyser {
    /// An analyser that starts with a warm-up.
    pub fn new() -> Self {
        Self {
            background: Background::new(),
            tracker: Tracker::new(),
            phase: Phase::WarmUp(WARM_UP_FRAMES),
            mode: None,
            last: None,
            next_frame: 0,
        }
    }

    /// The next frame starts a new warm-up. Call it for a new stream, a new
    /// picture size before scaling, or when pictures are known to be repeats
    /// over a gap. A gap in the frame times is found without it.
    pub fn restart(&mut self) {
        self.last = None;
    }

    /// Analyses the next frame.
    ///
    /// A `time` that is over 1 s after that of the frame before, or before it,
    /// in media or arrival time, starts a new warm-up with this frame.
    pub fn push(&mut self, frame: Frame<'_>, time: FrameTime) -> Report<'_> {
        let number = self.next_frame;
        self.next_frame = number.saturating_add(1);
        let is_continuous = self.last.is_some_and(|last| time.continues(last));
        self.last = Some(time);
        if !is_continuous {
            self.background.clear();
            self.phase = Phase::WarmUp(WARM_UP_FRAMES);
        }

        // Between the limits the last mode stays. A first frame there counts as
        // day, because only infrared lets a streak be filtered (fail open).
        let mode = Mode::of(frame).or(self.mode).unwrap_or(Mode::Day);
        let is_mode_change = self.mode.is_some_and(|last| last != mode);
        self.mode = Some(mode);

        let rate = match self.phase {
            Phase::WarmUp(_) | Phase::Settling(_) => SETTLING_RATE,
            Phase::Steady => STEADY_RATE,
        };
        let cells = self.background.update(frame.luma(), rate);
        let cause = if is_mode_change {
            Some(StepCause::ModeChange)
        } else {
            (cells.len() > LIGHT_STEP_CELLS).then_some(StepCause::Brightness)
        };
        if cause.is_some() {
            self.background.replace();
        }

        let phase = self.phase;
        self.phase = phase.after(cause.is_some());
        let activity = match (phase, cause) {
            (Phase::WarmUp(_), _) => {
                self.tracker.end_all();
                Activity::WarmingUp
            }
            (_, Some(cause)) => {
                self.tracker.end_all();
                Activity::LightStep(LightStep {
                    cause,
                    changed: cells,
                })
            }
            (_, None) => {
                self.tracker.observe(number, &cells);
                Activity::Valid(ValidFrame {
                    cells,
                    is_settling: phase != Phase::Steady,
                    blobs: self.tracker.blobs(),
                    joined: self.tracker.joined(),
                })
            }
        };
        Report {
            frame: number,
            mode,
            is_plain: is_plain(frame),
            ended: self.tracker.ended(),
            activity,
        }
    }
}

impl Phase {
    /// The phase of the frame after one in this phase.
    ///
    /// A light step does not shorten a warm-up: its frames stay without a
    /// result, and at least the frames that settle the new background follow.
    fn after(self, is_step: bool) -> Self {
        let left = |frames: u8| frames.saturating_sub(1);
        match self {
            Self::WarmUp(frames) if is_step => Self::WarmUp(left(frames).max(SETTLING_FRAMES)),
            Self::WarmUp(frames) if left(frames) > 0 => Self::WarmUp(left(frames)),
            Self::Settling(_) | Self::Steady if is_step => Self::Settling(SETTLING_FRAMES),
            Self::Settling(frames) if left(frames) > 0 => Self::Settling(left(frames)),
            Self::WarmUp(_) | Self::Settling(_) | Self::Steady => Self::Steady,
        }
    }
}
