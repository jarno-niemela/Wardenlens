//! What one report means for the rules, and how sensitive they are.

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::grid::CellSet;

/// How large something must be to count as movement (ADR 0019 section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Sensitivity {
    /// 4 cells.
    Low,
    /// 2 cells.
    #[default]
    Medium,
    /// 1 cell.
    High,
}

impl Sensitivity {
    /// The least cells of a blob that moves.
    pub(in crate::motion) const fn cells(self) -> u32 {
        match self {
            Self::Low => 4,
            Self::Medium => 2,
            Self::High => 1,
        }
    }
}

/// The blobs that are large enough to count as movement. None in a wide change,
/// which is movement as well.
///
/// Cells with at most one empty cell between them are one blob here. The
/// analyser makes two of them ([`Blob`](super::super::Blob)), but a coat like
/// the wall shows only as spots, and a start that is missed cannot be repaired.
pub(in crate::motion) fn moving_blobs(
    frame: &ValidFrame<'_>,
    sensitivity: Sensitivity,
) -> impl Iterator<Item = CellSet> {
    let cells = if frame.is_wide_change() {
        CellSet::default()
    } else {
        *frame.cells()
    };
    large_blobs(cells, sensitivity)
}

fn large_blobs(mut left: CellSet, sensitivity: Sensitivity) -> impl Iterator<Item = CellSet> {
    core::iter::from_fn(move || left.take_loose_blob())
        .filter(move |blob| blob.len() >= sensitivity.cells())
}

/// The cells of all blobs that are large enough, in a wide change too.
pub(in crate::motion) fn moving_cells(frame: &ValidFrame<'_>, sensitivity: Sensitivity) -> CellSet {
    large_blobs(*frame.cells(), sensitivity).fold(CellSet::EMPTY, |all, blob| all.union(&blob))
}

/// Whether the frame is a further light step: one while the picture still
/// settled from another.
///
/// A mode change counts like a change of brightness, on both sides. A hand or a
/// coat at the lens takes the colour out of the picture, and the analyser then
/// reports infrared. That cannot be told from the camera switching over, so it is
/// movement, and an event that is always shown.
pub(in crate::motion) const fn is_further_step(report: &Report<'_>) -> bool {
    matches!(report.activity, Activity::LightStep(_)) && report.is_step_while_settling
}

/// What a frame says about movement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Seen {
    /// A warm-up: nothing can be said.
    Nothing,
    /// The first light step.
    LightStep,
    /// A further one. It is movement.
    FurtherStep,
    /// A valid frame.
    Valid { is_moving: bool },
}

impl Seen {
    pub(super) fn of(report: &Report<'_>, sensitivity: Sensitivity) -> Self {
        match report.activity {
            Activity::WarmingUp => Self::Nothing,
            Activity::LightStep(_) if is_further_step(report) => Self::FurtherStep,
            Activity::LightStep(_) => Self::LightStep,
            Activity::Valid(frame) => Self::Valid {
                is_moving: frame.is_wide_change()
                    || moving_blobs(&frame, sensitivity).next().is_some(),
            },
        }
    }
}
