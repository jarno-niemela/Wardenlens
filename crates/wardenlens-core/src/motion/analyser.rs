//! What all methods share: warm-up, light steps, mode changes and tracks; and
//! the analyser together with a method that runs in place.

use super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::average::Average;
use super::constants::{LIGHT_STEP_CELLS, SETTLING_FRAMES, WARM_UP_FRAMES};
use super::frame::{Frame, FrameTime};
use super::grid::CellSet;
use super::method::{Method, Order};
use super::picture::{CellSums, Mode};
use super::smooth::Smooth;
use super::track::Tracker;

/// How well the background is known, with the frames until the next phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WarmUp(u8),
    Settling(u8),
    Steady,
}

/// The last frame that has a report.
#[derive(Debug, Clone, Copy)]
struct Last {
    time: FrameTime,
    /// It was a light step, so it is the new background.
    is_step: bool,
}

/// The half of a [`Detector`] that all methods share (ADR 0019 section 1). Use
/// it for a method that runs elsewhere, as on a GPU.
///
/// Each frame takes two calls. Between them the method finds the active cells
/// with what [`Pending`] carries. The analyser is borrowed meanwhile, so the
/// frames of a camera cannot get out of order. It needs about 0.7 MB, all
/// allocated by [`new`](Self::new).
///
/// ```
/// use wardenlens_core::motion::{
///     Activity, Analyser, Average, FRAME_BYTES, Frame, FrameTime, Method,
/// };
/// use wardenlens_core::time::{DurationMs, MonoMs};
///
/// let (mut analyser, mut method) = (Analyser::new(), Average::default());
/// let grey = vec![128; FRAME_BYTES];
/// let frame = Frame::try_from(grey.as_slice())?;
/// let time = FrameTime {
///     media: DurationMs::from_millis(0),
///     arrival: MonoMs::from_millis(0),
/// };
/// let pending = analyser.begin(frame, time);
/// let cells = method.step(pending.picture(), pending.order());
/// assert_eq!(pending.finish(cells).activity, Activity::WarmingUp);
/// # Ok::<(), wardenlens_core::motion::FrameSizeError>(())
/// ```
#[derive(Debug)]
#[cfg_attr(test, derive(Clone))]
pub struct Analyser {
    smooth: Smooth,
    tracker: Tracker,
    phase: Phase,
    mode: Option<Mode>,
    /// `None` when the next frame starts anew: at first, after a restart, and
    /// from `begin` to `finish`. So a frame that is never finished, for
    /// whatever reason, needs no clean-up to be followed by a warm-up.
    last: Option<Last>,
    next_frame: u64,
}

impl Default for Analyser {
    fn default() -> Self {
        Self::new()
    }
}

impl Analyser {
    /// An analyser that starts with a warm-up.
    pub fn new() -> Self {
        Self {
            smooth: Smooth::new(),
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

    /// The memory held for tracks, in elements per list.
    #[cfg(test)]
    pub(super) fn capacities(&self) -> Vec<usize> {
        self.tracker.capacities()
    }

    /// Takes the next frame and says what the method has to do with it.
    ///
    /// A `time` that is over 1 s after that of the last frame, or before it,
    /// in media or arrival time, starts a new warm-up with this frame. So does
    /// a frame before this one that was not [finished](Pending::finish).
    ///
    /// A second frame cannot begin while the first is pending:
    ///
    /// ```compile_fail,E0499
    /// # use wardenlens_core::motion::{Analyser, CellSet, Frame, FrameTime};
    /// fn two(analyser: &mut Analyser, frame: Frame<'_>, time: FrameTime) {
    ///     let first = analyser.begin(frame, time);
    ///     let second = analyser.begin(frame, time);
    ///     first.finish(CellSet::default());
    /// }
    /// ```
    pub fn begin(&mut self, frame: Frame<'_>, time: FrameTime) -> Pending<'_> {
        let number = self.next_frame;
        self.next_frame = number.saturating_add(1);
        let last = self.last.take().filter(|last| time.continues(last.time));
        if last.is_none() {
            self.phase = Phase::WarmUp(WARM_UP_FRAMES);
        }
        let order = match (last, self.phase) {
            (None, _) => Order::Start,
            (Some(Last { is_step: true, .. }), _) => Order::Reseed,
            (Some(_), Phase::WarmUp(_) | Phase::Settling(_)) => Order::Settle,
            (Some(_), Phase::Steady) => Order::Steady,
        };

        // Between the limits the last mode stays. A first frame there counts as
        // day, because only infrared lets a streak be filtered (fail open).
        let mode = Mode::of(frame).or(self.mode).unwrap_or(Mode::Day);
        let is_mode_change = self.mode.is_some_and(|last| last != mode);
        self.mode = Some(mode);

        self.smooth.advance(frame.luma());
        let sums = CellSums::of(frame);
        let is_repeat = self.smooth.is_repeat();
        Pending {
            analyser: self,
            time,
            order,
            number,
            mode,
            is_mode_change,
            is_plain: sums.is_plain(),
            spread: sums.spread(),
            // Before the first frame there is nothing to repeat.
            is_repeat: number > 0 && is_repeat,
        }
    }
}

/// A frame that waits for its active cells.
///
/// If it is dropped, because the method failed or took too long, the frame has
/// no report and its number is left out. The next frame then starts a warm-up:
/// a frame nobody looked at is missing evidence, never one in which nothing
/// moved.
#[derive(Debug)]
#[must_use = "a frame that is not finished makes the next one start a warm-up"]
pub struct Pending<'a> {
    analyser: &'a mut Analyser,
    time: FrameTime,
    order: Order,
    number: u64,
    mode: Mode,
    is_mode_change: bool,
    is_plain: bool,
    spread: u16,
    is_repeat: bool,
}

impl<'a> Pending<'a> {
    /// The picture for [`Method::step`].
    pub fn picture(&self) -> &Smooth {
        &self.analyser.smooth
    }

    /// The order for [`Method::step`].
    pub fn order(&self) -> Order {
        self.order
    }

    /// Says what the active `cells` of the frame mean.
    ///
    /// No set can cause a panic. If the method failed, drop the `Pending`:
    /// never finish with an empty set or with the cells of another frame,
    /// because that would read as "nothing moved" or as a false movement.
    pub fn finish(self, cells: CellSet) -> Report<'a> {
        let Self {
            analyser, number, ..
        } = self;
        let cause = if self.is_mode_change {
            Some(StepCause::ModeChange)
        } else {
            (cells.len() > LIGHT_STEP_CELLS).then_some(StepCause::Brightness)
        };
        let phase = analyser.phase;
        analyser.phase = phase.after(cause.is_some());
        analyser.last = Some(Last {
            time: self.time,
            is_step: cause.is_some(),
        });

        let tracker = &mut analyser.tracker;
        let activity = match (phase, cause) {
            (Phase::WarmUp(_), _) => {
                tracker.end_all();
                Activity::WarmingUp
            }
            (_, Some(cause)) => {
                tracker.end_all();
                Activity::LightStep(LightStep {
                    cause,
                    changed: cells,
                })
            }
            (_, None) => {
                tracker.observe(number, &cells);
                Activity::Valid(ValidFrame {
                    cells,
                    is_settling: phase != Phase::Steady,
                    blobs: tracker.blobs(),
                    joined: tracker.joined(),
                })
            }
        };
        Report {
            frame: number,
            mode: self.mode,
            is_plain: self.is_plain,
            spread: self.spread,
            is_step_while_settling: cause.is_some() && matches!(phase, Phase::Settling(_)),
            is_repeat: self.is_repeat,
            ended: tracker.ended(),
            activity,
        }
    }
}

/// Finds what moves in the pictures of one camera with the method `M`
/// (ADR 0019 section 1).
///
/// All its memory is allocated by [`new`](Self::new): about 0.7 MB and that of
/// the method.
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
#[derive(Debug, Default)]
#[cfg_attr(test, derive(Clone))]
pub struct Detector<M> {
    analyser: Analyser,
    method: M,
}

/// The detector with the running average, which also judges the events
/// (ADR 0017 section 3).
pub type MotionAnalyser = Detector<Average>;

impl<M: Method + Default> Detector<M> {
    /// A detector that starts with a warm-up.
    pub fn new() -> Self {
        Self::default()
    }
}

impl<M: Method> Detector<M> {
    /// The next frame starts a new warm-up: see [`Analyser::restart`].
    pub fn restart(&mut self) {
        self.analyser.restart();
    }

    /// Analyses the next frame.
    ///
    /// A `time` that is over 1 s after that of the frame before, or before it,
    /// in media or arrival time, starts a new warm-up with this frame.
    pub fn push(&mut self, frame: Frame<'_>, time: FrameTime) -> Report<'_> {
        let pending = self.analyser.begin(frame, time);
        let cells = self.method.step(pending.picture(), pending.order());
        pending.finish(cells)
    }

    /// The shared half, for tests of frames that are never finished.
    #[cfg(test)]
    pub(super) fn analyser_mut(&mut self) -> &mut Analyser {
        &mut self.analyser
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
