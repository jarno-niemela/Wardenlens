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
//! * **Storage:** [`MotionMask::to_bytes`], [`MotionMask::from_bytes`], and
//!   [`SlotEnd::should_save`], which says when.
//! * **User areas:** they are combined with [`MotionMask::learned`] before the
//!   cells are grown. Which cells are new since somebody looked is kept with
//!   them, from [`SlotEnd::newly_learned`].

mod bytes;
mod cause;
mod constants;
mod history;
mod slot;
mod way;

#[cfg(test)]
mod adversary_tests;
#[cfg(test)]
mod bytes_tests;
#[cfg(test)]
mod cause_oracle_tests;
#[cfg(test)]
mod cause_tests;
#[cfg(test)]
mod people_tests;
#[cfg(test)]
mod plant_tests;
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

use super::activity::{Activity, Report};
use super::constants::COLUMNS;
use super::grid::{Cell, CellSet};
use super::picture::Mode;
pub(super) use constants::{CENTRE_PARTS, PASSING_WAY};
use constants::{SLOT_FRAMES, WINDOW_FRAMES};
use history::{History, SIZE_PARTS};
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
            self.slot.observe(report.frame, frame, window);
            self.frames = self.frames.saturating_add(1);
        }
        self.slot.end_tracks(report.ended, report.frame);
        (self.frames >= SLOT_FRAMES).then(|| self.finish_slot(report.mode))
    }

    fn finish_slot(&mut self, mode: Mode) -> SlotEnd {
        self.frames = 0;
        let Finished {
            hits,
            is_crowded,
            blocked,
        } = self.slot.finish();
        let is_mixed = core::mem::take(&mut self.is_mixed);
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
        } else {
            Some(blocked.map_or(Untrained::TooLittleMotion, |b| Untrained::Passing(b.by)))
        };
        let is_hour_end = self.history.next_slot();
        SlotEnd {
            mode,
            newly_learned,
            should_save: has_hits || is_hour_end,
            is_hour_end,
            hit_cells,
            hour_cells,
            blocked: blocked.filter(|_| !is_mixed),
            untrained,
        }
    }

    /// The cells that are learned in this mode, without the border of
    /// [`area`](Self::area).
    pub const fn learned(&self, mode: Mode) -> &CellSet {
        &self.history.mode(mode).learned
    }

    /// The cells in which usual motion is expected in this mode: the learned
    /// ones and their neighbours.
    pub fn area(&self, mode: Mode) -> CellSet {
        self.learned(mode).grown()
    }

    /// How large the blobs that move on a learned cell usually are, in cells.
    /// `None` for a cell that is not learned.
    pub fn usual_size(&self, mode: Mode, cell: Cell) -> Option<f32> {
        let mode = self.history.mode(mode);
        let before = usize::from(cell.row()).saturating_mul(COLUMNS);
        let history = mode
            .cells
            .get(before.saturating_add(usize::from(cell.column())))?;
        let size = f32::from(history.size) / f32::from(SIZE_PARTS);
        mode.learned.contains(cell).then_some(size)
    }

    /// The stored form. The running slot is not in it.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        bytes::to_bytes(&self.history)
    }

    /// Reads the stored form. Whatever the bytes are, nothing larger than a mask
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
