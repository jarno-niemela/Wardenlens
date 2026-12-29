//! Whether the pictures show anything: blind and frozen ones.

use super::super::activity::Report;
use super::constants::{BLIND_FRAMES, BLIND_SPREAD, CLEAR_SPREAD, FROZEN_FRAMES};

/// Judges every frame, whatever its activity: a covered lens is one in a
/// warm-up too.
#[derive(Debug, Clone)]
pub(super) struct Sight {
    /// Blind frames since the last clear one.
    blind_frames: u32,
    is_blind: bool,
    /// Pictures in a row that are equal, the first one included.
    equal: u32,
}

impl Sight {
    /// No frame yet.
    pub(super) const NEW: Self = Self {
        blind_frames: 0,
        is_blind: false,
        equal: 0,
    };

    /// Takes the next frame. `follows`: no frame is missing before it.
    pub(super) fn observe(&mut self, report: &Report<'_>, follows: bool) {
        if report.spread < BLIND_SPREAD {
            self.blind_frames = self.blind_frames.saturating_add(1);
            self.is_blind |= self.blind_frames >= BLIND_FRAMES;
        } else if report.spread >= CLEAR_SPREAD {
            self.blind_frames = 0;
            self.is_blind = false;
        }
        self.equal = if report.is_repeat && follows {
            self.equal.saturating_add(1)
        } else {
            1
        };
    }

    pub(super) const fn is_blind(&self) -> bool {
        self.is_blind
    }

    pub(super) const fn is_frozen(&self) -> bool {
        self.equal >= FROZEN_FRAMES
    }

    /// Whether stillness in the frame just observed means that nothing moved.
    pub(super) const fn can_be_quiet(&self, spread: u16) -> bool {
        let limit = if self.is_blind {
            CLEAR_SPREAD
        } else {
            BLIND_SPREAD
        };
        spread >= limit
    }
}
