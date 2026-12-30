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
    /// The main disk has video that did not refuse. Without it nothing needs the other half.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_of_the_actions_rounded_up_can_be_lost_while_there_is_video() {
        for (actions, half) in [(1, 1), (2, 1), (3, 2), (8, 4), (64, 32)] {
            let mut s = Share::default();
            for video in [true, false] {
                s.begin(actions, video);
                for _ in 0..half {
                    assert_eq!((s.open(), s.tries()), (true, Tries::Retry), "{actions}");
                    s.spend();
                }
                let after = if video { Tries::Sure } else { Tries::Retry };
                assert_eq!((s.open(), s.tries()), (!video, after), "{actions}");
            }
        }
    }

    #[test]
    fn with_one_action_every_second_tick_is_open_whatever_refuses_between() {
        for (actions, open) in [(1, [true, false, true, false]), (2, [true; 4])] {
            let mut s = Share::default();
            for open in open {
                s.begin(actions, true);
                assert_eq!(s.open(), open, "{actions}");
                // In the tick of rest this is video that nothing spoke against.
                s.spend();
            }
            s.begin(actions, true);
            s.begin(actions, true);
            assert!(s.open(), "nothing refused in the tick before");
        }
    }

    #[test]
    fn only_a_low_disk_without_video_needs_its_quarantine_at_once() {
        let mut s = Share::default();
        for (video, low, tries) in [
            (false, true, Tries::LastResort),
            (false, false, Tries::Retry),
            (true, true, Tries::Retry),
        ] {
            s.begin(8, video);
            assert_eq!(s.hot_quarantine(low), tries);
        }
    }
}
