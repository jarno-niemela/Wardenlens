//! The latest few frames in which something was seen.

/// The numbers of the latest `N` different frames that were added, newest first.
///
/// "At least `N` frames since frame `f`" is then `oldest() >= Some(f)`, for every
/// `f` at once and however long ago it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Latest<const N: usize>([Option<u64>; N]);

impl<const N: usize> Latest<N> {
    pub(super) const NONE: Self = Self([None; N]);

    /// Adds a frame, in any order. One that is known is not counted twice.
    pub(super) fn add(&mut self, frame: u64) {
        let mut next = Some(frame);
        for known in &mut self.0 {
            if *known == next {
                return;
            }
            if *known < next {
                core::mem::swap(known, &mut next);
            }
        }
    }

    /// Adds the frames of `other`.
    pub(super) fn add_all(&mut self, other: &Self) {
        for frame in other.iter() {
            self.add(frame);
        }
    }

    /// The oldest of the `N` frames, once there are so many.
    pub(super) fn oldest(&self) -> Option<u64> {
        self.0.last().copied().flatten()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.iter().flatten().copied()
    }

    pub(super) fn contains(&self, frame: u64) -> bool {
        self.0.contains(&Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_different_frames_are_kept_in_whatever_order_they_come() {
        for order in [[3, 5, 7, 9], [9, 7, 5, 3], [7, 3, 9, 5]] {
            let mut latest = Latest::<3>::NONE;
            for (count, frame) in order.into_iter().enumerate() {
                assert_eq!(latest.oldest().is_some(), count >= 3, "{order:?}");
                latest.add(frame);
                latest.add(frame);
            }
            assert_eq!(latest.iter().collect::<Vec<_>>(), [9, 7, 5], "{order:?}");
            assert_eq!(latest.oldest(), Some(5));
        }
    }

    #[test]
    fn a_union_counts_common_frames_once() {
        let (mut a, mut b) = (Latest::<3>::NONE, Latest::<3>::NONE);
        a.add(4);
        a.add(6);
        b.add(6);
        a.add_all(&b);
        assert_eq!(a.oldest(), None);
        b.add(5);
        a.add_all(&b);
        assert_eq!(a.iter().collect::<Vec<_>>(), [6, 5, 4]);
        assert!(a.contains(5) && !a.contains(7));
    }
}
