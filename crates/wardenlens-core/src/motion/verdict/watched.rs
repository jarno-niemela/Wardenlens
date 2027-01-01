//! What the rules see of a report: only the cells that are watched (ADR 0017 section 4, "not
//! watched").

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::grid::CellSet;
use super::super::track::Tracker;

/// Cuts the cells that are not watched out of every report, as if they had never moved. What
/// is left of a blob is looked at anew: it can be two blobs, and its tracks are others than those
/// of the analyser. Without such cells the reports stay as they are.
#[derive(Debug, Clone)]
pub(super) struct Watched {
    /// The cells that are not watched.
    excluded: CellSet,
    /// The tracks of what is left. Not used while every cell is watched.
    tracker: Tracker,
    /// The number of the next frame for `tracker`.
    next: u64,
}

impl Watched {
    /// Every cell is watched.
    pub(super) fn new() -> Self {
        Self {
            excluded: CellSet::EMPTY,
            tracker: Tracker::new(),
            next: 0,
        }
    }

    /// From now on these cells are not watched. Returns whether that is new: no track goes on
    /// then.
    pub(super) fn set(&mut self, not_watched: &CellSet) -> bool {
        let is_new = self.excluded != *not_watched;
        if is_new {
            self.excluded = *not_watched;
            self.tracker.end_all();
        }
        is_new
    }

    /// The report without these cells.
    pub(super) fn cut<'a>(&'a mut self, report: &Report<'a>) -> Report<'a> {
        if self.excluded.is_empty() {
            return *report;
        }
        let activity = match report.activity {
            Activity::Valid(frame) => {
                let cells = frame.cells().difference(&self.excluded);
                self.tracker.observe(self.next, &cells);
                self.next = self.next.saturating_add(1);
                Activity::Valid(ValidFrame {
                    cells,
                    is_settling: frame.is_settling(),
                    blobs: self.tracker.blobs(),
                    joined: self.tracker.joined(),
                })
            }
            other @ (Activity::WarmingUp | Activity::LightStep(_)) => {
                self.tracker.end_all();
                other
            }
        };
        Report {
            ended: self.tracker.ended(),
            activity,
            ..*report
        }
    }

    /// The same for the report of the method that raises the events. Its blobs are not needed.
    pub(super) fn cut_detector<'a>(&self, report: &Report<'a>) -> Report<'a> {
        let activity = match report.activity {
            Activity::Valid(frame) => Activity::Valid(ValidFrame {
                cells: frame.cells().difference(&self.excluded),
                ..frame
            }),
            other @ (Activity::WarmingUp | Activity::LightStep(_)) => other,
        };
        Report {
            activity,
            ..*report
        }
    }

    /// Whether one blob of the whole picture reaches from the cells that are not watched into
    /// `area`. After the cut nothing would show that somebody in there came from outside. The
    /// light is doubt as it is.
    pub(super) fn is_crossed(&self, report: &Report<'_>, area: impl FnOnce() -> CellSet) -> bool {
        let Activity::Valid(frame) = report.activity else {
            return false;
        };
        if self.excluded.is_empty() {
            return false;
        }
        let area = area();
        let mut blobs = frame.blobs().iter();
        blobs.any(|blob| {
            let cells = blob.cells();
            cells.count_in(&self.excluded) > 0 && cells.count_in(&area) > 0
        })
    }

    /// How many cells moved that are not watched. None in a frame that shows a change of the
    /// light: what moved is not known then.
    pub(super) fn moved(&self, report: &Report<'_>) -> u32 {
        match report.activity {
            Activity::Valid(frame) if !frame.is_settling() => {
                frame.cells().count_in(&self.excluded)
            }
            Activity::Valid(_) | Activity::WarmingUp | Activity::LightStep(_) => 0,
        }
    }
}
