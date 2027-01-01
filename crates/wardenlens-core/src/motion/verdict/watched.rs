//! What the rules see of a report: only the cells that are watched (ADR 0017 section 4, "not
//! watched").

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::grid::CellSet;
use super::super::rules::{Sensitivity, moving_cells};
use super::super::track::Tracker;
use super::constants::WAY_PARTS;
use super::way::part_of;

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
    trail: Trail,
    /// That of both methods together.
    detector_trail: Trail,
}

/// Where the things lately were that came from the cells that are not watched, for as long as the
/// judge remembers a [`Way`](super::way::Way).
///
/// One frame is not enough: somebody can be over the border between two frames, in two pieces, or
/// stand still at it until nothing of him moves. So what moves beside such a place came from there.
#[derive(Debug, Clone)]
struct Trail {
    /// The number of the newest part.
    newest: u64,
    /// Newest first.
    parts: [CellSet; WAY_PARTS],
}

impl Trail {
    const NONE: Self = Self {
        newest: 0,
        parts: [CellSet::EMPTY; WAY_PARTS],
    };

    /// Forgets what is too old in part `part`.
    fn advance(&mut self, part: u64) {
        let passed = part.saturating_sub(self.newest);
        let passed = usize::try_from(passed).map_or(WAY_PARTS, |n| n.min(WAY_PARTS));
        self.parts.rotate_right(passed);
        for old in self.parts.iter_mut().take(passed) {
            *old = CellSet::EMPTY;
        }
        self.newest = self.newest.max(part);
    }

    /// Adds the cells that move in frame `frame`, and returns whether one of their blobs comes
    /// from `outside` and has a cell in `area`.
    ///
    /// The blobs are made here, because a wide change has none, and after the cut it is often no
    /// wide change any more. One that has reached the area leaves no trail: it is part of what moves
    /// there from then on, which may never rest.
    fn enters(&mut self, frame: u64, cells: CellSet, outside: &CellSet, area: &CellSet) -> bool {
        self.advance(part_of(frame));
        let all = self.parts.iter();
        let trail = all.fold(CellSet::EMPTY, |all, part| all.union(part));
        let from = trail.grown().union(outside);
        let mut is_in = false;
        let mut left = cells;
        while let Some(blob) = left.take_blob() {
            if !blob.intersects(&from) {
                continue;
            }
            if blob.intersects(area) {
                is_in = true;
            } else if let Some(newest) = self.parts.first_mut() {
                *newest = newest.union(&blob);
            }
        }
        is_in
    }
}

impl Watched {
    /// Every cell is watched.
    pub(super) fn new() -> Self {
        Self {
            excluded: CellSet::EMPTY,
            tracker: Tracker::new(),
            next: 0,
            trail: Trail::NONE,
            detector_trail: Trail::NONE,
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

    /// Whether something in frame number `frame` of the uncut reports comes from the cells that are
    /// not watched and reaches into `area`. After the cut nothing would show that. The light is doubt
    /// as it is.
    pub(super) fn is_crossed(
        &mut self,
        frame: u64,
        report: &Report<'_>,
        area: impl FnOnce() -> CellSet,
    ) -> bool {
        match report.activity {
            Activity::Valid(seen) if !self.excluded.is_empty() => {
                self.trail
                    .enters(frame, *seen.cells(), &self.excluded, &area())
            }
            Activity::Valid(_) | Activity::WarmingUp | Activity::LightStep(_) => false,
        }
    }

    /// The same for what the running average (`report`) or the method that raises the events
    /// (`detector`) sees: somebody can be seen by the one on this side and by the other on that.
    pub(super) fn is_crossed_for_detector(
        &mut self,
        frame: u64,
        report: &Report<'_>,
        (detector, sensitivity): (&Report<'_>, Sensitivity),
        area: impl FnOnce() -> CellSet,
    ) -> bool {
        let Activity::Valid(seen) = detector.activity else {
            return false;
        };
        if self.excluded.is_empty() {
            return false;
        }
        let mut cells = moving_cells(&seen, sensitivity);
        if let Activity::Valid(seen) = report.activity {
            cells = cells.union(seen.cells());
        }
        self.detector_trail
            .enters(frame, cells, &self.excluded, &area())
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
