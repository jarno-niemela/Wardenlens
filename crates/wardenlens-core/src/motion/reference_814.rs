//! The analyser of #814 before it was split into the shared half and a method
//! (#846), word for word, to compare the two. Only for tests.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use core::fmt;

use super::activity::{Activity, LightStep, Report, StepCause, ValidFrame};
use super::constants::{
    CELL_PIXELS, CELLS, FRAME_WIDTH, LIGHT_STEP_CELLS, NEGLIGIBLE_LEVEL, PIXEL_CHANGE, PIXELS,
    PLAIN_DEVIATION, PLAIN_MEAN, SETTLING_FRAMES, SETTLING_RATE, STEADY_RATE, WARM_UP_FRAMES,
};
use super::frame::{Frame, FrameTime};
use super::grid::{CellSet, per_cell};
use super::picture::Mode;
use super::track::Tracker;

/// How well the background is known, with the frames until the next phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    WarmUp(u8),
    Settling(u8),
    Steady,
}

/// `MotionAnalyser` as #814 left it.
#[derive(Debug, Clone)]
pub(super) struct OldAnalyser {
    background: Background,
    tracker: Tracker,
    phase: Phase,
    mode: Option<Mode>,
    /// The time of the last frame; `None` when the next one starts anew.
    last: Option<FrameTime>,
    next_frame: u64,
    /// Not from #814: the brightness of the last frame, for `is_repeat`.
    luma: Vec<u8>,
}

impl OldAnalyser {
    /// An analyser that starts with a warm-up.
    pub(super) fn new() -> Self {
        Self {
            background: Background::new(),
            tracker: Tracker::new(),
            phase: Phase::WarmUp(WARM_UP_FRAMES),
            mode: None,
            last: None,
            next_frame: 0,
            luma: Vec::new(),
        }
    }

    /// The next frame starts a new warm-up. Call it for a new stream, a new
    /// picture size before scaling, or when pictures are known to be repeats
    /// over a gap. A gap in the frame times is found without it.
    pub(super) fn restart(&mut self) {
        self.last = None;
    }

    /// Analyses the next frame.
    ///
    /// A `time` that is over 1 s after that of the frame before, or before it,
    /// in media or arrival time, starts a new warm-up with this frame.
    pub(super) fn push(&mut self, frame: Frame<'_>, time: FrameTime) -> Report<'_> {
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

        let is_repeat = self.luma == frame.luma();
        self.luma = frame.luma().to_vec();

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
            // These three are not from #814.
            spread: spread(frame),
            is_step_while_settling: cause.is_some() && matches!(phase, Phase::Settling(_)),
            is_repeat,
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

/// The running average of the pictures of one camera.
///
/// The values are averages of bytes, so they stay between 0 and 255 and are
/// never NaN or infinite.
#[derive(Clone)]
struct Background {
    /// Whether `average` holds pictures of the running stream.
    is_filled: bool,
    /// The current frame after the 3x3 mean.
    smooth: Box<[f32]>,
    average: Box<[f32]>,
    difference: Box<[f32]>,
    /// A copy of `difference` that finding the median may reorder.
    ordered: Box<[f32]>,
}

/// Shows no levels: they are the picture of somebody's home.
impl fmt::Debug for Background {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Background")
            .field("is_filled", &self.is_filled)
            .finish_non_exhaustive()
    }
}

impl Background {
    /// A background that the first frame will fill.
    fn new() -> Self {
        let plane = || vec![0.0; PIXELS].into_boxed_slice();
        Self {
            is_filled: false,
            smooth: plane(),
            average: plane(),
            difference: plane(),
            ordered: plane(),
        }
    }

    /// Forgets everything: the next frame becomes the background.
    fn clear(&mut self) {
        self.is_filled = false;
    }

    /// The last frame becomes the background.
    fn replace(&mut self) {
        self.average.copy_from_slice(&self.smooth);
        self.is_filled = true;
    }

    /// Compares a frame with the background, then moves the background by the
    /// share `rate` towards it. Returns the active cells.
    fn update(&mut self, luma: &[u8], rate: f32) -> CellSet {
        smooth(luma, &mut self.smooth);
        if !self.is_filled {
            self.replace();
        }
        let pixels = self.average.iter_mut().zip(&self.smooth);
        for (difference, (average, now)) in self.difference.iter_mut().zip(pixels) {
            *difference = now - *average;
            let level = *average + rate * *difference;
            *average = if level < NEGLIGIBLE_LEVEL { 0.0 } else { level };
        }
        self.ordered.copy_from_slice(&self.difference);
        let (_, &mut median, _) = self
            .ordered
            .select_nth_unstable_by(PIXELS / 2, f32::total_cmp);
        // An even change of brightness is no movement: it moves the median too.
        let is_changed = |value: f32| (value - median).abs() > PIXEL_CHANGE;
        CellSet::active(&per_cell(&self.difference, 0, |count: u8, value| {
            count.saturating_add(u8::from(is_changed(value)))
        }))
    }
}

/// The mean of each pixel and its neighbours inside the picture.
fn smooth(luma: &[u8], out: &mut [f32]) {
    let (luma, _) = luma.as_chunks::<FRAME_WIDTH>();
    let (out, _) = out.as_chunks_mut::<FRAME_WIDTH>();
    for (y, out) in out.iter_mut().enumerate() {
        // Sums of up to 3 pixels above each other, with a 0 on both sides.
        let mut columns = [0_u16; FRAME_WIDTH + 2];
        let mut lines = 0_u16;
        let near = [y.checked_sub(1), Some(y), y.checked_add(1)];
        for line in near.into_iter().filter_map(|y| luma.get(y?)) {
            lines = lines.saturating_add(1);
            for (column, &value) in columns.iter_mut().skip(1).zip(line) {
                *column = column.saturating_add(u16::from(value));
            }
        }
        for (x, (out, sums)) in out.iter_mut().zip(columns.windows(3)).enumerate() {
            let across = if x == 0 || x == FRAME_WIDTH - 1 { 2 } else { 3 };
            let sum: u16 = sums.iter().sum();
            *out = f32::from(sum) / f32::from(lines.saturating_mul(across));
        }
    }
}

/// Whether `frame` is nearly one grey or nearly black, as from a covered lens.
fn is_plain(frame: Frame<'_>) -> bool {
    let sums = per_cell(frame.luma(), 0, |sum: u64, value| {
        sum.saturating_add(u64::from(value))
    });
    let sums = sums.as_flattened();
    let total: u64 = sums.iter().sum();
    let squares: u64 = sums.iter().map(|sum| sum.saturating_mul(*sum)).sum();
    // In whole numbers, so exact. With n cells of p pixels: mean = total / np,
    // and deviation^2 = (n * squares - total^2) / (np)^2.
    let cells = u64::from(CELLS);
    let pixels = cells.saturating_mul(CELL_PIXELS);
    let spread = cells
        .saturating_mul(squares)
        .saturating_sub(total.saturating_mul(total));
    total < pixels.saturating_mul(PLAIN_MEAN)
        || spread < pixels.saturating_mul(PLAIN_DEVIATION).saturating_pow(2)
}

/// The 39th and the 730th of the 768 cell sums, as in the prototype behind
/// ADR 0019 (`spikes/software-motion/motion.rs`).
fn spread(frame: Frame<'_>) -> u16 {
    let mut sums: Vec<u16> = (0..768)
        .map(|cell| {
            let (left, top) = (cell % 32 * 10, cell / 32 * 10);
            (0..100)
                .map(|at| u16::from(frame.luma()[(top + at / 10) * 320 + left + at % 10]))
                .sum()
        })
        .collect();
    sums.sort_unstable();
    sums[729] - sums[38]
}
