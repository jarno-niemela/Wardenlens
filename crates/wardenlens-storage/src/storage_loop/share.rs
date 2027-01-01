//! Who may use the actions of a tick, for both disks (ADR 0005 section 6, "Who may use the actions
//! of a tick").

use crate::stuck::Tries;

/// What is known of the video of the main disk when a tick begins.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotVideo {
    /// There is none.
    #[default]
    None,
    /// In the last tick that tried to delete or move any, nothing left the disk.
    Refuses,
    /// Nothing speaks against it.
    Goes,
}

/// Files that may refuse and every deletion that did refuse share a part of a tick's actions. The
/// rest is for the moves and deletions of video that nothing speaks against. Once the share is
/// spent, nothing that may refuse is tried: quarantined files, files that refused before, and the
/// video of an archive that was given up.
///
/// The share is half of the actions, rounded up. While the video of the main disk refuses it is all
/// but one, which finds out whether the video goes again. Without video it is everything.
#[derive(Debug, Default)]
pub(super) struct Share {
    size: usize,
    /// Actions that went to a deletion that refused.
    spent: usize,
    /// One action cannot be shared: the tick after such a deletion is for the video.
    rests: bool,
    video: HotVideo,
}

impl Share {
    /// A tick of `actions` begins.
    pub(super) const fn begin(&mut self, actions: usize, video: HotVideo) {
        *self = Self {
            size: match video {
                HotVideo::None => actions,
                HotVideo::Refuses if actions > 1 => actions.saturating_sub(1),
                HotVideo::Refuses | HotVideo::Goes => actions.div_ceil(2),
            },
            spent: 0,
            // What refuses in a tick of rest was not known to: it does not make the next one rest.
            rests: actions == 1
                && !matches!(video, HotVideo::None)
                && self.spent > 0
                && !self.rests,
            video,
        };
    }

    pub(super) const fn spend(&mut self) {
        self.spent = self.spent.saturating_add(1);
    }

    /// Whether a file that may refuse can be tried now.
    pub(super) const fn open(&self) -> bool {
        !self.rests && self.spent < self.size
    }

    /// Which files of the archive can be tried now.
    pub(super) const fn archive(&self) -> Tries {
        if self.open() {
            Tries::Retry
        } else {
            Tries::Sure
        }
    }

    /// Which video of the main disk can be tried now. What refused is only kept back for the sake of
    /// video that goes.
    pub(super) const fn hot_video(&self) -> Tries {
        if matches!(self.video, HotVideo::Goes) {
            self.archive()
        } else {
            Tries::Retry
        }
    }

    /// Which quarantined files of the main disk can be tried now. When no video goes, only they can
    /// free the disk.
    pub(super) const fn hot_quarantine(&self) -> Tries {
        if matches!(self.video, HotVideo::Goes) {
            self.archive()
        } else {
            Tries::LastResort
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_share_is_half_or_all_but_one_or_everything() {
        for (actions, [goes, refuses]) in [
            (1, [1, 1]),
            (2, [1, 1]),
            (3, [2, 2]),
            (8, [4, 7]),
            (64, [32, 63]),
        ] {
            let mut s = Share::default();
            for (video, size) in [
                (HotVideo::Goes, goes),
                (HotVideo::None, actions),
                (HotVideo::None, actions),
                (HotVideo::Refuses, refuses),
            ] {
                s.begin(actions, HotVideo::None);
                s.begin(actions, video);
                for _ in 0..size {
                    assert_eq!((s.open(), s.archive()), (true, Tries::Retry), "{actions}");
                    s.spend();
                }
                assert_eq!((s.open(), s.archive()), (false, Tries::Sure), "{actions}");
            }
        }
    }

    #[test]
    fn with_one_action_every_second_tick_is_open_whatever_refuses_between() {
        let every_second = [true, false, true, false];
        for (actions, video, open) in [
            (1, HotVideo::Goes, every_second),
            (1, HotVideo::Refuses, every_second),
            (1, HotVideo::None, [true; 4]),
            (2, HotVideo::Goes, [true; 4]),
        ] {
            let mut s = Share::default();
            for open in open {
                s.begin(actions, video);
                assert_eq!(s.open(), open, "{actions} {video:?}");
                // In the tick of rest this is video that nothing spoke against.
                s.spend();
            }
            s.begin(actions, video);
            s.begin(actions, video);
            assert!(s.open(), "nothing refused in the tick before");
        }
    }

    #[test]
    fn what_waits_for_the_video_does_so_only_when_that_goes() {
        let mut s = Share::default();
        for (video, spent, tries) in [
            (HotVideo::Goes, false, [Tries::Retry, Tries::Retry]),
            (HotVideo::Goes, true, [Tries::Sure, Tries::Sure]),
            (HotVideo::Refuses, true, [Tries::Retry, Tries::LastResort]),
            (HotVideo::None, true, [Tries::Retry, Tries::LastResort]),
        ] {
            s.begin(8, video);
            (0..8).filter(|_| spent).for_each(|_| s.spend());
            assert_eq!([s.hot_video(), s.hot_quarantine()], tries, "{video:?}");
        }
    }
}
