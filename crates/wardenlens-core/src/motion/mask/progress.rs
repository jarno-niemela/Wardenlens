//! What a page can say about the learning (ADR 0017 sections 8 and 12).
//!
//! Only counts. How long it still takes is not among them, because that depends on what
//! will move.

use super::super::areas::AreaMark;
use super::super::grid::CellSet;
use super::super::picture::Mode;
use super::MotionMask;

/// Connected cells that are learned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearnedArea {
    /// The cells, without the border that is ignored as well.
    pub cells: CellSet,
    /// Whether one of them makes a part of the picture ignored and no admin has seen it.
    pub is_new: bool,
}

/// How far the learning of a camera is. The times are analysed video, one count for both
/// modes, and not the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LearningProgress {
    /// Whole blocks of 8 hours since the learning began.
    pub blocks: u32,
    /// Whole hours of the running block.
    pub hours: u8,
    /// Whole slots of 5 minutes of the running hour.
    pub slots: u8,
    /// By day.
    pub day: ModeProgress,
    /// In infrared.
    pub infrared: ModeProgress,
}

/// What is learned in one mode, and what may follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeProgress {
    /// The learned cells.
    pub learned_cells: u32,
    /// The cells that are neither learned nor marked as removed, locked or not watched, and had an hour with
    /// motion in the last 42 blocks.
    pub moved_cells: u32,
    /// The most of these hours that one of them had; 0 if there is none.
    pub most_hours: u16,
}

impl MotionMask {
    /// The learned cells of this mode, one entry for each connected area.
    pub fn learned_areas(&self, mode: Mode) -> Vec<LearnedArea> {
        let (mut left, new) = (*self.learned(mode), self.new_cells(mode));
        let areas = core::iter::from_fn(|| left.take_blob());
        let area = |cells: CellSet| LearnedArea {
            cells,
            is_new: cells.intersects(&new),
        };
        areas.map(area).collect()
    }

    /// How far the learning is.
    #[must_use]
    pub fn progress(&self) -> LearningProgress {
        LearningProgress {
            blocks: self.history.block,
            hours: self.history.hour,
            slots: self.history.slot,
            day: self.progress_of(Mode::Day),
            infrared: self.progress_of(Mode::Infrared),
        }
    }

    fn progress_of(&self, mode: Mode) -> ModeProgress {
        let learned = self.learned(mode);
        // Of a removed cell no hour is kept.
        let left_out = learned.union(self.areas.cells(AreaMark::Locked));
        let left_out = left_out.union(self.areas.cells(AreaMark::NotWatched));
        let hours = self.history.mode(mode).hours_of_cells();
        let moved = hours.filter(|(cell, hours)| *hours > 0 && !left_out.contains(*cell));
        let mut progress = ModeProgress {
            learned_cells: learned.len(),
            moved_cells: 0,
            most_hours: 0,
        };
        for (_, hours) in moved {
            progress.moved_cells = progress.moved_cells.saturating_add(1);
            progress.most_hours = progress.most_hours.max(hours);
        }
        progress
    }
}
