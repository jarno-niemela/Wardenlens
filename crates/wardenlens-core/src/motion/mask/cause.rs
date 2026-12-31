//! Why a slot taught nothing. It explains what the other files decided and decides
//! nothing itself, so that the rules can be measured on real video.

use super::super::constants::{COLUMNS, ROWS};
use super::super::grid::{Cell, CellSet, PerCell};
use super::constants::HIT_WINDOWS;
use super::slot::Hits;

/// By what a track never teaches the mask (ADR 0017 section 4, "Passing track" and
/// "Chain").
///
/// A track has the first of these that is true, in this order. What is told as
/// [`Size`](Self::Size) can have moved or swelled as well, so a place need not be
/// learned when only the rule that is told is relaxed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Passing {
    /// One of its blobs had more than 24 cells.
    Size,
    /// Its centre moved at least 4 cells.
    Movement,
    /// Its size at the end was another one than at the start.
    Swelling,
    /// Its chain moved at least 4 cells; the track alone did not.
    Chain,
}

/// Why a slot taught nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Untrained {
    /// No cell was active in 4 windows of 10 s.
    TooLittleMotion,
    /// The camera changed between day and infrared.
    ModeChange,
    /// There were more than 128 tracks at a time.
    TooManyTracks,
    /// Cells moved often enough, but something passed there.
    Passing(Passing),
    /// Cells were hit, all of them in an area that a user removed.
    Removed,
}

/// The cells that something kept from training.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Blocked {
    /// What kept most of them.
    pub by: Passing,
    /// All of them, whatever kept them.
    pub cells: u32,
}

#[derive(Debug, Clone)]
struct Blocker {
    by: Passing,
    /// When the cells were active that did not train. Bit `n` is window `n`.
    windows: PerCell<u32>,
    crossed: CellSet,
}

/// What passed in a slot.
#[derive(Debug, Clone)]
pub(super) struct Blockers([Blocker; 4]);

impl Blockers {
    pub(super) const NONE: Self = Self([
        Blocker::none(Passing::Size),
        Blocker::none(Passing::Movement),
        Blocker::none(Passing::Swelling),
        Blocker::none(Passing::Chain),
    ]);

    /// A track with these cells does not train because of `by`. `windows` are its
    /// marks, if it was long enough to hit.
    pub(super) fn add(&mut self, by: Passing, windows: Option<&PerCell<u32>>, cells: &CellSet) {
        for blocker in self.0.iter_mut().filter(|blocker| blocker.by == by) {
            let own = blocker.windows.as_flattened_mut().iter_mut();
            let new = windows.into_iter().flat_map(|w| w.as_flattened());
            for (own, new) in own.zip(new) {
                *own |= new;
            }
            blocker.crossed.add(cells);
        }
    }

    /// The cells that would have been hit if nothing had passed. `windows` are those
    /// of the tracks that do train.
    pub(super) fn blocked(&self, windows: &PerCell<u32>, hits: &Hits) -> Option<Blocked> {
        let mut kept = self.0.each_ref().map(|blocker| (blocker.by, 0_u32));
        let grown = self.0.each_ref().map(|blocker| blocker.crossed.grown());
        let trained = windows.as_flattened().iter().zip(hits.as_flattened());
        let mut cells = 0_u32;
        for (at, (cell, (&windows, &hit))) in Cell::all().zip(trained).enumerate() {
            let own = |blocker: &Blocker| blocker.windows.as_flattened().get(at).copied();
            let own = self.0.each_ref().map(|blocker| own(blocker).unwrap_or(0));
            let all = own.iter().fold(windows, |all, windows| all | windows);
            if hit > 0 || all.count_ones() < HIT_WINDOWS {
                continue;
            }
            cells = cells.saturating_add(1);
            // Whoever was active here himself, else whoever only came by.
            let weights = own.iter().zip(&grown).map(|(windows, crossed)| {
                let came_by = u32::from(crossed.contains(cell));
                windows.count_ones().saturating_mul(2).max(came_by)
            });
            let most = weights.clone().max();
            let first = kept.iter_mut().zip(weights);
            for ((_, count), _) in first.filter(|(_, w)| Some(*w) == most).take(1) {
                *count = count.saturating_add(1);
            }
        }
        let most = kept.iter().map(|(_, count)| *count).max()?;
        let (by, _) = kept.iter().find(|(_, count)| *count == most)?;
        (cells > 0).then_some(Blocked { by: *by, cells })
    }
}

impl Blocker {
    const fn none(by: Passing) -> Self {
        Self {
            by,
            windows: [[0; COLUMNS]; ROWS],
            crossed: CellSet::EMPTY,
        }
    }
}
