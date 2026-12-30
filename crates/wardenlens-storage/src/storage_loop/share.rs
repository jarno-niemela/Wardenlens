//! Who may use the actions of a tick, for both disks (ADR 0005 section 6, "Who may use the actions
//! of a tick").

use crate::stuck::Tries;

/// Files that may refuse and every deletion that did refuse share one half of a tick's actions,
/// rounded up. The other half is for the moves and deletions of video that nothing speaks against.
/// Once the share is spent, nothing that may refuse is tried: quarantined files, files that refused
/// before, and the video of an archive that was given up.
#[derive(Debug, Default)]
pub(super) struct Share {
    actions: usize,
    /// Actions that went to a deletion that did not work.
    spent: usize,
    /// One action has no half: the tick after such a deletion is for the others.
    rests: bool,
    /// The main disk has video that can move or be deleted. Without it nothing needs the other half.
    video: bool,
}

impl Share {
    /// A tick of `actions` begins.
    pub(super) const fn begin(&mut self, actions: usize, video: bool) {
        *self = Self {
            actions,
            spent: 0,
            // What refuses in a tick of rest was not known to: it does not make the next one rest.
            rests: actions == 1 && self.spent > 0 && !self.rests,
            video,
        };
    }

    pub(super) const fn spend(&mut self) {
        self.spent = self.spent.saturating_add(1);
    }

    /// Whether a file that may refuse can be tried now.
    pub(super) const fn open(&self) -> bool {
        !self.video || (!self.rests && self.spent < self.actions.div_ceil(2))
    }

    /// Which files of a kind can be tried now.
    pub(super) const fn tries(&self) -> Tries {
        if self.open() {
            Tries::Retry
        } else {
            Tries::Sure
        }
    }

    /// As [`tries`](Self::tries), for the quarantine of the main disk, which is `low` below its
    /// emergency reserve: when no video can free it, only these files can.
    pub(super) const fn hot_quarantine(&self, low: bool) -> Tries {
        if low && !self.video {
            Tries::LastResort
        } else {
            self.tries()
        }
    }
}
