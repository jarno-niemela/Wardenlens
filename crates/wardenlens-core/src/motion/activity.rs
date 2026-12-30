//! What the analyser says about one frame.

use super::grid::CellSet;
use super::picture::Mode;
use super::track::{Blob, EndedTrack, JoinedTracks, is_wide_change};

/// The result for one frame. It borrows the analyser until the next frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report<'a> {
    /// The number of the frame, counted from 0 and never reset. Every pushed
    /// frame has one, whatever its [`Activity`].
    pub frame: u64,
    /// Day or infrared.
    ///
    /// Compare it with the report before to find every change. One in a warm-up
    /// or over a gap shows only here, because such a frame is
    /// [`Activity::WarmingUp`] and not a [`LightStep`].
    pub mode: Mode,
    /// Whether the picture is nearly uniform or dark, as from a covered lens.
    pub is_plain: bool,
    /// How far the brightness of the 768 cells spreads, in hundredths of a grey
    /// level: 500 is 5 levels, and 25,500 the most.
    ///
    /// The mean of the 730th cell less that of the 39th, in rising order. These
    /// are the 95th and the 5th percentile by nearest rank, without
    /// interpolation: 38 cells at each end do not count, so a clock text in a
    /// dark picture does not. Every frame has it, whatever its [`Activity`].
    pub spread: u16,
    /// Whether the frame is a [`LightStep`] and the picture still settled from
    /// another one, because it is one of the 15 frames after that. Both can
    /// have either [`StepCause`]. Never in a warm-up.
    pub is_step_while_settling: bool,
    /// Whether the brightness of every pixel is that of the frame before, over
    /// a gap too. Noise and the encoder change some pixels all the time, so
    /// many repeats in a row are a stream that is stuck, not a calm view.
    pub is_repeat: bool,
    /// The tracks that end here. After a light step, gap or restart these are
    /// all that were left.
    pub ended: &'a [EndedTrack],
    /// What moved, if that can be told.
    pub activity: Activity<'a>,
}

/// Whether and how a frame can be judged.
///
/// Only [`WarmingUp`](Self::WarmingUp) is missing evidence. A
/// [`LightStep`](Self::LightStep) was seen: it is no gap in the frames, although
/// it has no cells to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity<'a> {
    /// The background is not known yet, after a start or a gap. Nothing can be
    /// said about movement, so the frame is missing evidence, not calm.
    WarmingUp,
    /// The light changed. The frame became the new background; no movement can
    /// be told from the change.
    LightStep(LightStep),
    /// The frame was compared with the background.
    Valid(ValidFrame<'a>),
}

/// A change of the whole picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightStep {
    /// What changed.
    pub cause: StepCause,
    /// The cells that differ from the old background. They show how much
    /// changed, not what moved.
    pub changed: CellSet,
}

/// Why a frame is a [`LightStep`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StepCause {
    /// More than half of the picture changed at once.
    Brightness,
    /// The camera changed between day and infrared, with or without a change of
    /// brightness. Not every change is reported so: see [`Report::mode`].
    ModeChange,
}

/// The cells of a frame that can be judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidFrame<'a> {
    pub(super) cells: CellSet,
    pub(super) is_settling: bool,
    pub(super) blobs: &'a [Blob],
    pub(super) joined: &'a [JoinedTracks],
}

impl<'a> ValidFrame<'a> {
    /// The active cells. [`CellSet::share`] is the share of the picture that
    /// changed.
    pub const fn cells(&self) -> &CellSet {
        &self.cells
    }

    /// Whether this is one of the 15 frames after a light step. Such a frame is
    /// watched, but it must not train a mask.
    pub const fn is_settling(&self) -> bool {
        self.is_settling
    }

    /// Whether more than 115 cells are active. Such a frame has no blobs.
    pub fn is_wide_change(&self) -> bool {
        is_wide_change(&self.cells)
    }

    /// The blobs with their tracks. Together they are the active cells, except
    /// in a wide change.
    pub const fn blobs(&self) -> &'a [Blob] {
        self.blobs
    }

    /// The tracks this frame joined, to be applied in this order. The blobs of
    /// this frame already carry the id that stays.
    pub const fn joined(&self) -> &'a [JoinedTracks] {
        self.joined
    }
}

/// A [`Report`] that can be kept or sent to another task.
///
/// Its size is bounded like that of the report: at most about 32 KB, with the
/// most blobs and tracks there can be, and a few hundred bytes for a usual one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptReport {
    frame: u64,
    mode: Mode,
    is_plain: bool,
    spread: u16,
    is_step_while_settling: bool,
    is_repeat: bool,
    ended: Box<[EndedTrack]>,
    activity: KeptActivity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum KeptActivity {
    WarmingUp,
    LightStep(LightStep),
    Valid {
        cells: CellSet,
        is_settling: bool,
        blobs: Box<[Blob]>,
        joined: Box<[JoinedTracks]>,
    },
}

impl From<Report<'_>> for KeptReport {
    fn from(report: Report<'_>) -> Self {
        Self {
            frame: report.frame,
            mode: report.mode,
            is_plain: report.is_plain,
            spread: report.spread,
            is_step_while_settling: report.is_step_while_settling,
            is_repeat: report.is_repeat,
            ended: report.ended.into(),
            activity: match report.activity {
                Activity::WarmingUp => KeptActivity::WarmingUp,
                Activity::LightStep(step) => KeptActivity::LightStep(step),
                Activity::Valid(valid) => KeptActivity::Valid {
                    cells: valid.cells,
                    is_settling: valid.is_settling,
                    blobs: valid.blobs.into(),
                    joined: valid.joined.into(),
                },
            },
        }
    }
}

impl KeptReport {
    /// The report as the analyser gave it.
    #[must_use]
    pub fn report(&self) -> Report<'_> {
        Report {
            frame: self.frame,
            mode: self.mode,
            is_plain: self.is_plain,
            spread: self.spread,
            is_step_while_settling: self.is_step_while_settling,
            is_repeat: self.is_repeat,
            ended: &self.ended,
            activity: match &self.activity {
                KeptActivity::WarmingUp => Activity::WarmingUp,
                KeptActivity::LightStep(step) => Activity::LightStep(*step),
                KeptActivity::Valid {
                    cells,
                    is_settling,
                    blobs,
                    joined,
                } => Activity::Valid(ValidFrame {
                    cells: *cells,
                    is_settling: *is_settling,
                    blobs,
                    joined,
                }),
            },
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
impl<'a> ValidFrame<'a> {
    /// A frame for tests of what judges or learns from frames. It is not
    /// checked that the blobs make up the cells.
    #[must_use]
    pub const fn for_test(
        cells: CellSet,
        is_settling: bool,
        blobs: &'a [Blob],
        joined: &'a [JoinedTracks],
    ) -> Self {
        Self {
            cells,
            is_settling,
            blobs,
            joined,
        }
    }
}
