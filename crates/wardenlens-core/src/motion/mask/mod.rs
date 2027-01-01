//! The learned mask: the places of a picture that keep moving (ADR 0017
//! section 4).
//!
//! [`MotionMask`] watches the reports of one camera and learns, apart by day and
//! in infrared, where cloth and plants move again and again. It learns from the
//! pictures only, never from an event or a verdict, so a wrong decision cannot
//! confirm itself. When in doubt it does not learn: what is not in the mask only
//! stays visible.
//!
//! All times count analysed frames and not the clock. A step of the clock, a
//! camera that is off or a restart therefore neither teaches nor forgets
//! anything, and there is no time to pass in.
//!
//! # What later parts get from here
//!
//! * **Rules (section 5):** [`MotionMask::area`] and
//!   [`MotionMask::usual_size`].
//! * **The page of the camera (section 8):** [`MotionMask::learned_areas`] and
//!   [`MotionMask::progress`].
//! * **Storage:** [`MotionMask::to_bytes`], [`MotionMask::from_bytes`], and
//!   [`SlotEnd::should_save`], which says when.
//! * **User areas ([`UserAreas`]):** they are part of the mask, but stored apart from
//!   what is learned. [`MotionMask::restore_areas`] after [`MotionMask::from_bytes`],
//!   [`MotionMask::edit_areas`] when a user changes them, and
//!   [`SlotEnd::should_save_areas`]. Save the areas **before** what is learned: marks
//!   that are restored are applied again, but a notice of new cells is not repeated.

mod bytes;
mod cause;
mod constants;
mod history;
mod progress;
mod slot;
mod way;

#[cfg(test)]
mod added_age_tests;
#[cfg(test)]
mod adversary_830_r2_tests;
#[cfg(test)]
mod adversary_830_tests;
#[cfg(test)]
mod adversary_917_r2_tests;
#[cfg(test)]
mod adversary_917_tests;
#[cfg(test)]
mod adversary_tests;
#[cfg(test)]
mod areas_tests;
#[cfg(test)]
mod bytes_tests;
#[cfg(test)]
mod cause_oracle_tests;
#[cfg(test)]
mod cause_tests;
#[cfg(test)]
mod not_watched_tests;
#[cfg(test)]
mod people_tests;
#[cfg(test)]
mod plant_tests;
#[cfg(test)]
mod progress_tests;
#[cfg(test)]
pub(super) mod scenes;
#[cfg(test)]
mod slit_tests;
#[cfg(test)]
mod slot_tests;
#[cfg(test)]
mod time_tests;
#[cfg(test)]
mod way_tests;

pub use bytes::{MASK_BYTES, MaskBytesError};
pub use cause::{Blocked, Passing, Untrained};
pub use progress::{LearnedArea, LearningProgress, ModeProgress};

use super::activity::{Activity, Report};
use super::areas::{AddedSizes, AreaMark, AreasEdit, Measured, UserAreas};
use super::grid::{Cell, CellSet};
use super::picture::Mode;
pub(super) use constants::{CENTRE_PARTS, PASSING_WAY};
use constants::{SLOT_FRAMES, WINDOW_FRAMES};
use history::History;
use slot::{Finished, Slot};

/// Learns where the picture of one camera usually moves.
///
/// It needs about 0.7 MB, all allocated when it is made. Stored it is
/// [`MASK_BYTES`] long.
///
/// ```
/// use wardenlens_core::motion::{Mode, MotionMask};
///
/// let mask = MotionMask::new();
/// assert!(mask.area(Mode::Day).is_empty());
/// let restored = MotionMask::from_bytes(&mask.to_bytes())?;
/// assert!(restored.area(Mode::Infrared).is_empty());
/// # Ok::<(), wardenlens_core::motion::MaskBytesError>(())
/// ```
#[derive(Debug, Clone)]
pub struct MotionMask {
    history: History,
    areas: UserAreas,
    added_by_day: AddedSizes,
    added_in_infrared: AddedSizes,
    slot: Slot,
    /// Analysed frames of the running slot.
    frames: u16,
    /// The mode changed in the running slot, so it teaches nothing.
    is_mixed: bool,
    /// The number and the mode of the last report.
    last: Option<(u64, Mode)>,
}

/// What a finished slot of 5 minutes changed. New cells are told only once.
#[must_use = "newly learned cells are not reported again"]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SlotEnd {
    /// The mode of the camera in this slot; at its end, if it changed.
    pub mode: Mode,
    /// The cells that entered the mask of this mode. Often none.
    pub newly_learned: CellSet,
    /// Whether [`MotionMask::to_bytes`] is worth storing: a cell was hit or an
    /// hour ended.
    pub should_save: bool,
    /// Whether [`UserAreas::to_bytes`] is worth storing: cells are new, new ones are
    /// not learned any more, or the time of a removed area is over. **It is told once**,
    /// so remember it until the areas are stored, also when that fails.
    pub should_save_areas: bool,
    /// Whether the slot was the last one of an hour of analysed time.
    pub is_hour_end: bool,
    /// How many cells the slot taught.
    pub hit_cells: u32,
    /// For how many cells it made the hour one with motion (their third slot).
    pub hour_cells: u32,
    /// The cells that moved often enough, but something that passed kept them
    /// from training. A slot can train elsewhere all the same. `None` after a change
    /// of the mode, which kept everything from training.
    pub blocked: Option<Blocked>,
    /// Why the slot taught nothing; `None` when it did.
    pub untrained: Option<Untrained>,
}

impl Default for MotionMask {
    fn default() -> Self {
        Self::new()
    }
}

impl MotionMask {
    /// A mask that has learned nothing.
    pub fn new() -> Self {
        Self::with_history(History::new())
    }

    fn with_history(history: History) -> Self {
        Self {
            history,
            areas: UserAreas::default(),
            added_by_day: AddedSizes::new(),
            added_in_infrared: AddedSizes::new(),
            slot: Slot::new(),
            frames: 0,
            is_mixed: false,
            last: None,
        }
    }

    /// Learns from the next report. Give it every report of the analyser, also
    /// those of a warm-up; after a missing one or with a new analyser the
    /// running slot starts again.
    ///
    /// Returns what changed when the report completes a slot.
    #[must_use = "newly learned cells are not reported again"]
    pub fn observe(&mut self, report: &Report<'_>) -> Option<SlotEnd> {
        if let Some((number, mode)) = self.last {
            if number.checked_add(1) != Some(report.frame) {
                self.slot.clear();
                self.frames = 0;
                self.is_mixed = false;
            }
            self.is_mixed |= mode != report.mode;
        }
        self.last = Some((report.frame, report.mode));

        let frame = match report.activity {
            Activity::Valid(frame) => Some(frame),
            Activity::WarmingUp | Activity::LightStep(_) => None,
        };
        if let Some(frame) = &frame {
            let window = self.frames / WINDOW_FRAMES;
            let not_watched = self.areas.cells(AreaMark::NotWatched);
            self.slot.observe(report.frame, frame, window, not_watched);
            self.frames = self.frames.saturating_add(1);
        }
        self.slot.end_tracks(report.ended, report.frame);
        (self.frames >= SLOT_FRAMES).then(|| self.finish_slot(report.mode))
    }

    fn finish_slot(&mut self, mode: Mode) -> SlotEnd {
        self.frames = 0;
        let is_mixed = core::mem::take(&mut self.is_mixed);
        let finished = self.slot.finish();
        self.learn(mode, &finished, is_mixed)
    }

    fn learn(&mut self, mode: Mode, finished: &Finished, is_mixed: bool) -> SlotEnd {
        let Finished {
            mut hits,
            is_crowded,
            blocked,
        } = *finished;
        let removed = self.areas.cells(AreaMark::Removed);
        let not_watched = self.areas.cells(AreaMark::NotWatched);
        let mut is_removed = false;
        for (cell, peak) in Cell::all().zip(hits.as_flattened_mut()) {
            if removed.contains(cell) {
                is_removed |= core::mem::take(peak) > 0;
            } else if not_watched.contains(cell) {
                *peak = 0; // from before the user said so in this slot
            }
        }
        let hits_seen = hits.as_flattened().iter().filter(|&&peak| peak > 0);
        let hit_cells = if is_mixed {
            0
        } else {
            u32::try_from(hits_seen.count()).unwrap_or(u32::MAX)
        };
        let has_hits = hit_cells > 0;
        let (newly_learned, hour_cells) = if has_hits {
            let learned = self.history.train(mode, &hits);
            (learned, self.history.new_hours(mode, &hits))
        } else {
            (CellSet::EMPTY, 0)
        };
        let untrained = if has_hits {
            None
        } else if is_mixed {
            Some(Untrained::ModeChange)
        } else if is_crowded {
            Some(Untrained::TooManyTracks)
        } else if is_removed {
            Some(Untrained::Removed)
        } else {
            Some(blocked.map_or(Untrained::TooLittleMotion, |b| Untrained::Passing(b.by)))
        };
        let is_hour_end = self.history.next_slot(self.areas.cells(AreaMark::Added));
        let areas = self.areas.clone();
        self.areas.add_new(mode, &newly_learned);
        self.settle_areas();
        SlotEnd {
            mode,
            newly_learned,
            should_save: has_hits || is_hour_end,
            should_save_areas: self.areas != areas,
            is_hour_end,
            hit_cells,
            hour_cells,
            blocked: blocked.filter(|_| !is_mixed),
            untrained,
        }
    }

    /// What a user has said about the mask.
    pub const fn areas(&self) -> &UserAreas {
        &self.areas
    }

    /// The areas as [`edit_areas`](Self::edit_areas) would make them now. Nothing changes.
    #[must_use]
    pub fn edited_areas(&self, edit: &AreasEdit) -> UserAreas {
        let mut areas = self.areas.clone();
        areas.edit(edit, self.history.block);
        for mode in [Mode::Day, Mode::Infrared] {
            let learned = self.learned(mode);
            areas.keep_new(mode, &learned.difference(areas.cells(AreaMark::Removed)));
        }
        areas
    }

    /// Replaces the marks and the switch of the user, from the next frame on. What was
    /// learned in a removed area is forgotten now and does not come back.
    ///
    /// # When the edit has to be stored first
    ///
    /// 1. Store [`edited_areas`](Self::edited_areas). If that fails, nothing has changed.
    /// 2. Call this with the same edit. Then store what is learned as well: restored marks
    ///    are applied again, but the old cells would be back after a crash if the mark was
    ///    taken away and nothing was saved in between.
    /// 3. If [`areas`](Self::areas) are not what was stored, store them again. That
    ///    happens when a slot ended in between: a cell became new, or a block ended and the
    ///    removal is dated one later. After a crash before that, the new cell is not
    ///    announced, or the mark ends one block earlier.
    ///
    /// Take no other edit in between: each one raises the revision.
    pub fn edit_areas(&mut self, edit: &AreasEdit) {
        self.areas = self.edited_areas(edit);
        self.settle_areas();
    }

    /// Takes the areas as they were stored, before the first report: the measured sizes of
    /// added cells are forgotten at the end of a block in which they are not added. Give
    /// them to a mask that was just read, or to a new one if there was none. Returns whether
    /// they are worth storing again: they are when they had been stored with another mask
    /// than this one.
    #[must_use = "they may have to be stored"]
    pub fn restore_areas(&mut self, areas: UserAreas) -> bool {
        let stored = areas.clone();
        self.areas = areas;
        self.settle_areas();
        self.areas != stored
    }

    /// The same for a mask that goes on, when it was not known any more what is stored: a cell
    /// that has become new since the last time is still new.
    #[must_use = "they may have to be stored"]
    pub fn reread_areas(&mut self, mut areas: UserAreas) -> bool {
        let stored = areas.clone();
        areas.keep_new_of(&self.areas);
        let _ = self.restore_areas(areas);
        self.areas != stored
    }

    /// Makes the marks and what is learned agree.
    fn settle_areas(&mut self) {
        self.areas.pass_to(self.history.block);
        self.history.forget(self.areas.cells(AreaMark::Removed));
        for mode in [Mode::Day, Mode::Infrared] {
            self.areas.keep_new(mode, &self.history.mode(mode).learned);
        }
        let (added, history) = (self.areas.cells(AreaMark::Added), &self.history);
        self.added_by_day
            .update(added, |cell| history.day.measured(cell));
        self.added_in_infrared
            .update(added, |cell| history.infrared.measured(cell));
    }

    /// The learned cells of this mode that no admin has seen yet, without those around
    /// which everything is locked. For the notice of ADR 0017 section 7.
    pub fn new_cells(&self, mode: Mode) -> CellSet {
        self.areas.new_cells(mode)
    }

    /// An admin has seen these cells, so they are not new any more. Returns whether the
    /// areas have changed and have to be stored.
    #[must_use = "the areas may have to be stored"]
    pub fn see(&mut self, mode: Mode, cells: &CellSet) -> bool {
        let areas = self.areas.clone();
        self.areas.see(mode, cells);
        self.areas != areas
    }

    /// The cells that are learned in this mode, whatever a user says about them and
    /// without the border of [`area`](Self::area).
    pub const fn learned(&self, mode: Mode) -> &CellSet {
        &self.history.mode(mode).learned
    }

    /// The effective mask, the cells in which usual motion is ignored in this mode: the
    /// learned and the added ones and their neighbours, but none that is removed, locked or
    /// not watched.
    pub fn area(&self, mode: Mode) -> CellSet {
        self.areas.effective(self.learned(mode))
    }

    /// How large the blobs that move on a learned cell usually are, in cells.
    /// `None` for a cell that is neither learned nor added, and for one that is locked or not
    /// watched. In an
    /// added cell in which nothing moved yet it is half of the connected added area, at
    /// least 3, and no more than the largest size measured in that area, if there is one.
    /// What was measured there counts for 90 whole blocks after the last hit of at least half
    /// that size; from then on it can only lower the size the cell would have without it.
    pub fn usual_size(&self, mode: Mode, cell: Cell) -> Option<f32> {
        let excuses_nobody = |mark| self.areas.cells(mark).contains(cell);
        if excuses_nobody(AreaMark::Locked) || excuses_nobody(AreaMark::NotWatched) {
            return None; // else it would excuse somebody large beside it
        }
        let history = self.history.mode(mode);
        if history.learned.contains(cell) {
            return match history.measured(cell) {
                Measured::Never => None,
                Measured::Lately(size) | Measured::LongAgo(size) => Some(size),
            };
        }
        match mode {
            Mode::Day => self.added_by_day.of(cell),
            Mode::Infrared => self.added_in_infrared.of(cell),
        }
    }

    /// The stored form of what is learned. The running slot and the areas are not in it.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        bytes::to_bytes(&self.history)
    }

    /// Reads the stored form, without areas. Whatever the bytes are, nothing larger than a mask
    /// is allocated.
    ///
    /// # Errors
    ///
    /// [`MaskBytesError`] when the bytes are damaged, of another version or no
    /// stored mask at all.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, MaskBytesError> {
        bytes::from_bytes(bytes).map(Self::with_history)
    }
}
