//! How far the centre of a track moved lately, in fixed memory.

use super::super::mask::PASSING_WAY;
use super::constants::{WAY_PART_FRAMES, WAY_PARTS};

/// The lowest and the highest place of a centre along one axis, in parts of a cell.
#[derive(Debug, Clone, Copy)]
struct Range(u32, u32);

impl Range {
    const EMPTY: Self = Self(u32::MAX, 0);

    fn with(self, other: Self) -> Self {
        Self(self.0.min(other.0), self.1.max(other.1))
    }

    fn is_long(self) -> bool {
        self.1.saturating_sub(self.0) >= u32::from(PASSING_WAY)
    }
}

/// Where the centre has been, across and down, in the last [`WAY_PARTS`] parts of
/// [`WAY_PART_FRAMES`] frames.
///
/// It forgets, because somebody who goes through a cloth that never rests is one
/// track with it from then on, and that track may last for hours.
#[derive(Debug, Clone, Copy)]
pub(super) struct Way {
    /// The number of the newest part. Parts begin at the same frames for all
    /// tracks, so that two ways can be joined.
    newest: u64,
    /// Newest first.
    parts: [[Range; 2]; WAY_PARTS],
}

/// The part that frame number `frame` is in.
pub(super) fn part_of(frame: u64) -> u64 {
    frame.checked_div(WAY_PART_FRAMES).unwrap_or(0)
}

/// The last frame in which the way of frame number `frame` still counts.
pub(super) fn counts_until(frame: u64) -> u64 {
    let parts = u64::try_from(WAY_PARTS).unwrap_or(u64::MAX);
    let end = part_of(frame).saturating_add(parts);
    end.saturating_mul(WAY_PART_FRAMES).saturating_sub(1)
}

impl Way {
    pub(super) const NONE: Self = Self {
        newest: 0,
        parts: [[Range::EMPTY; 2]; WAY_PARTS],
    };

    /// Forgets what is too old in part `part`.
    fn advance(&mut self, part: u64) {
        let passed = part.saturating_sub(self.newest);
        let passed = usize::try_from(passed).map_or(WAY_PARTS, |n| n.min(WAY_PARTS));
        self.parts.rotate_right(passed);
        for old in self.parts.iter_mut().take(passed) {
            *old = [Range::EMPTY; 2];
        }
        self.newest = self.newest.max(part);
    }

    fn widen(part: &mut [Range; 2], other: [Range; 2]) {
        for (range, other) in part.iter_mut().zip(other) {
            *range = range.with(other);
        }
    }

    /// The centre is at `centre` in frame `frame`, which is not older than any
    /// before.
    pub(super) fn add(&mut self, frame: u64, centre: [u32; 2]) {
        self.advance(part_of(frame));
        for newest in self.parts.iter_mut().take(1) {
            Self::widen(newest, centre.map(|at| Range(at, at)));
        }
    }

    /// Adds the way of a track that turned out to be the same one.
    pub(super) fn join(&mut self, mut other: Self) {
        self.advance(other.newest);
        other.advance(self.newest);
        for (part, other) in self.parts.iter_mut().zip(other.parts) {
            Self::widen(part, other);
        }
    }

    /// Whether the centre moved as far as that of a track that never teaches the
    /// mask.
    pub(super) fn is_long(&self) -> bool {
        let mut all = [Range::EMPTY; 2];
        for part in self.parts {
            Self::widen(&mut all, part);
        }
        all.into_iter().any(Range::is_long)
    }
}

#[cfg(test)]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small bounded values"
)]
mod tests {
    use super::*;

    const HERE: [u32; 2] = [2000, 2000];
    const FAR: [u32; 2] = [2000, 2000 + 1024]; // 4 cells

    fn seen(part: u64, centre: [u32; 2]) -> Way {
        let mut way = Way::NONE;
        way.add(part * WAY_PART_FRAMES, centre);
        way
    }

    #[test]
    fn a_part_is_forgotten_after_two_more_however_many_are_skipped() {
        for skipped in 0..9 {
            let mut way = seen(7, FAR);
            way.add((7 + skipped) * WAY_PART_FRAMES, HERE);
            assert_eq!(way.is_long(), skipped <= 2, "{skipped}");
            let last = counts_until(7 * WAY_PART_FRAMES + skipped);
            assert_eq!(last, 10 * WAY_PART_FRAMES - 1);
        }
    }

    /// Two tracks can join when a new part has begun for one of them only.
    #[test]
    fn a_join_keeps_the_age_of_every_part() {
        for (far, here) in (5..9).flat_map(|far| (5..9).map(move |here| (far, here))) {
            for now in far.max(here)..12 {
                let ways = [seen(far, FAR), seen(here, HERE)];
                for [mut into, from] in [ways, [ways[1], ways[0]]] {
                    into.join(from);
                    into.add(now * WAY_PART_FRAMES, HERE);
                    assert_eq!(into.is_long(), now - far <= 2, "{far} {here} {now}");
                }
            }
        }
    }
}
