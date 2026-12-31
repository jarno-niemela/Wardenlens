//! What is learned over days: the hours with motion of each cell, and the cells
//! that are learned from them (ADR 0017 section 4).

use super::super::areas::Measured;
use super::super::constants::{COLUMNS, ROWS};
use super::super::grid::{Cell, CellSet};
use super::super::picture::Mode;
use super::constants::{
    BLOCK_HOURS, FORGET_BLOCKS, HOUR_SLOTS, KEPT_BLOCKS, LEARN_APART, LEARN_HOURS, MOTION_SLOTS,
};
use super::slot::Hits;

/// Parts of a cell in which a usual size is kept.
pub(super) const SIZE_PARTS: u16 = 256;

/// What is remembered of one cell in one mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct CellHistory {
    /// Hours with motion in the running block and those before it.
    pub(super) hours: [u8; KEPT_BLOCKS],
    /// The usual size of what moves here.
    pub(super) size: u16,
    /// Blocks since the last one with motion, at most [`Self::LONG_AGO`].
    pub(super) idle: u8,
    /// Slots of the running hour that hit the cell.
    pub(super) slots: u8,
    /// Blocks since the last slot that hit the cell, at most [`Self::LONG_AGO`]. One slot
    /// is no hour with motion, so this is never more than `idle`.
    pub(super) since_hit: u8,
}

impl CellHistory {
    /// More blocks than a cell stays learned, and also "never".
    pub(super) const LONG_AGO: u8 = FORGET_BLOCKS.saturating_add(1);

    pub(super) const EMPTY: Self = Self {
        hours: [0; KEPT_BLOCKS],
        size: 0,
        idle: Self::LONG_AGO,
        slots: 0,
        since_hit: Self::LONG_AGO,
    };

    /// Counts a slot that hit the cell with a blob of `peak` cells. Returns
    /// whether the cell has now moved often enough to be learned.
    fn hit(&mut self, peak: u8) -> bool {
        let peak = u16::from(peak).saturating_mul(SIZE_PARTS);
        let usual = u32::from(self.size)
            .saturating_mul(9)
            .saturating_add(u32::from(peak));
        self.size = u16::try_from(usual / 10).unwrap_or(u16::MAX).max(peak);

        self.since_hit = 0;
        self.slots = self.slots.saturating_add(1);
        if self.slots != MOTION_SLOTS {
            return false;
        }
        let [running, ..] = &mut self.hours;
        *running = running.saturating_add(1);
        self.idle = 0;
        let sum = self
            .hours
            .iter()
            .fold(0_u8, |sum, h| sum.saturating_add(*h));
        let first = self.hours.iter().rposition(|&hours| hours > 0);
        sum >= LEARN_HOURS && first >= Some(LEARN_APART)
    }

    /// Begins another block. A cell that was idle for too long starts anew. If a user
    /// added it, the usual size and its age stay: it is used although the cell is not
    /// learned.
    fn next_block(&mut self, is_added: bool) {
        self.hours.rotate_right(1);
        let [running, ..] = &mut self.hours;
        *running = 0;
        self.idle = self.idle.saturating_add(1);
        self.since_hit = self.since_hit.saturating_add(1).min(Self::LONG_AGO);
        if self.idle > FORGET_BLOCKS {
            let before = *self;
            *self = Self::EMPTY;
            if is_added {
                (self.size, self.since_hit) = (before.size, before.since_hit);
            }
        }
    }
}

/// What is learned in one mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ModeHistory {
    /// All cells in reading order.
    pub(super) cells: Vec<CellHistory>,
    pub(super) learned: CellSet,
}

impl ModeHistory {
    pub(super) fn new() -> Self {
        Self {
            cells: vec![CellHistory::EMPTY; COLUMNS.saturating_mul(ROWS)],
            learned: CellSet::EMPTY,
        }
    }

    /// Counts the hits of a slot and returns the cells that were learned by it.
    fn train(&mut self, hits: &Hits) -> CellSet {
        let hits = hits.as_flattened().iter();
        let cells = Cell::all().zip(&mut self.cells).zip(hits);
        let learned = cells.filter_map(|((cell, history), &peak)| {
            (peak > 0 && history.hit(peak) && !self.learned.contains(cell)).then_some(cell)
        });
        let learned = learned.collect();
        self.learned.add(&learned);
        learned
    }

    /// The usual size of what moves on a cell, and whether that is long ago.
    pub(super) fn measured(&self, cell: Cell) -> Measured {
        let before = usize::from(cell.row()).saturating_mul(COLUMNS);
        let history = self
            .cells
            .get(before.saturating_add(usize::from(cell.column())));
        let Some(history) = history.filter(|history| history.size > 0) else {
            return Measured::Never;
        };
        let size = f32::from(history.size) / f32::from(SIZE_PARTS);
        if history.since_hit > FORGET_BLOCKS {
            Measured::LongAgo(size)
        } else {
            Measured::Lately(size)
        }
    }

    fn next_block(&mut self, added: &CellSet) {
        for (cell, history) in Cell::all().zip(&mut self.cells) {
            history.next_block(added.contains(cell));
        }
        let cells = Cell::all().zip(&self.cells);
        self.learned = cells
            .filter(|(cell, history)| history.idle <= FORGET_BLOCKS && self.learned.contains(*cell))
            .map(|(cell, _)| cell)
            .collect();
    }
}

/// Everything that is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct History {
    pub(super) day: ModeHistory,
    pub(super) infrared: ModeHistory,
    /// Whole blocks since the learning began. The cells do not need it; it
    /// dates what a user removes.
    pub(super) block: u32,
    /// Whole hours of the running block.
    pub(super) hour: u8,
    /// Whole slots of the running hour.
    pub(super) slot: u8,
}

impl History {
    pub(super) fn new() -> Self {
        Self {
            day: ModeHistory::new(),
            infrared: ModeHistory::new(),
            block: 0,
            hour: 0,
            slot: 0,
        }
    }

    pub(super) const fn mode(&self, mode: Mode) -> &ModeHistory {
        match mode {
            Mode::Day => &self.day,
            Mode::Infrared => &self.infrared,
        }
    }

    /// Forgets everything about these cells, in both modes.
    pub(super) fn forget(&mut self, cells: &CellSet) {
        for mode in [&mut self.day, &mut self.infrared] {
            for (cell, history) in Cell::all().zip(&mut mode.cells) {
                if cells.contains(cell) {
                    *history = CellHistory::EMPTY;
                }
            }
            mode.learned = mode.learned.difference(cells);
        }
    }

    /// Counts a slot in which the camera was in `mode`. Returns the cells that
    /// were learned by it.
    pub(super) fn train(&mut self, mode: Mode, hits: &Hits) -> CellSet {
        match mode {
            Mode::Day => self.day.train(hits),
            Mode::Infrared => self.infrared.train(hits),
        }
    }

    /// For how many cells the last slot, with these hits, made the hour one with
    /// motion.
    pub(super) fn new_hours(&self, mode: Mode, hits: &Hits) -> u32 {
        let cells = self.mode(mode).cells.iter().zip(hits.as_flattened());
        let new = cells.filter(|(cell, peak)| **peak > 0 && cell.slots == MOTION_SLOTS);
        u32::try_from(new.count()).unwrap_or(u32::MAX)
    }

    /// Passes the time of one slot, for both modes. Returns whether an hour
    /// ended. The usual size of `added` cells is kept with its age.
    pub(super) fn next_slot(&mut self, added: &CellSet) -> bool {
        self.slot = self.slot.saturating_add(1);
        if self.slot < HOUR_SLOTS {
            return false;
        }
        self.slot = 0;
        let modes = [&mut self.day, &mut self.infrared];
        for history in modes.into_iter().flat_map(|mode| &mut mode.cells) {
            history.slots = 0;
        }
        self.hour = self.hour.saturating_add(1);
        if self.hour >= BLOCK_HOURS {
            self.hour = 0;
            self.block = self.block.saturating_add(1);
            self.day.next_block(added);
            self.infrared.next_block(added);
        }
        true
    }
}
