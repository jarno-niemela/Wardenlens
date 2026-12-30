//! The three-frame difference as a method (ADR 0019 section 2).

use core::fmt;

use super::constants::{PIXEL_CHANGE, PIXELS};
use super::grid::{CellSet, per_cell};
use super::median::median;
use super::method::{Method, Order};
use super::smooth::Smooth;

/// Compares each frame with the two before it. What moves differs from both; the
/// place it just left looks like the older one again and does not count.
///
/// It learns nothing, so it forgets at once too: whoever stands still is gone in
/// the next frame. **It does not see slow movement.** An edge that is `c` grey
/// levels strong changes a pixel by about `c * v / 3` levels per frame if it
/// moves by `v` pixels, and that must be over 10. So somebody 45 levels darker
/// than the wall is lost below about 0.7 pixels per frame, where crossing the
/// picture takes a minute and a half; with 90 levels it is half of that speed. In
/// a coat only 15 levels from the wall it takes about 3 pixels per frame, which
/// crosses the picture in 20 seconds. The [`Average`](super::Average) sees them.
///
/// It needs about 0.6 MB, all allocated when it is made, and about 0.4 ms per
/// frame, because it takes two medians. The average takes 0.25 ms on the same CPU.
#[cfg_attr(test, derive(Clone))]
pub struct Difference {
    /// The frame before [`Smooth::before`].
    pub(super) earlier: Box<[f32]>,
    /// Work space: a value for each pixel of the current frame.
    pub(super) change: Box<[f32]>,
}

/// Shows no levels: they are the picture of somebody's home.
impl fmt::Debug for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Difference").finish_non_exhaustive()
    }
}

impl Default for Difference {
    fn default() -> Self {
        let plane = || vec![0.0; PIXELS].into_boxed_slice();
        Self {
            earlier: plane(),
            change: plane(),
        }
    }
}

impl Difference {
    /// The change that most of the picture made from `before` to `now`.
    fn even_change(change: &mut [f32], now: &[f32], before: &[f32]) -> f32 {
        for (change, (now, before)) in change.iter_mut().zip(now.iter().zip(before)) {
            *change = now - before;
        }
        median(change)
    }
}

impl Method for Difference {
    fn step(&mut self, picture: &Smooth, order: Order) -> CellSet {
        let (now, last) = (picture.levels(), picture.before());
        match order {
            Order::Start => {
                // The next frame has only this one to be compared with.
                self.earlier.copy_from_slice(now);
                return CellSet::EMPTY;
            }
            Order::Reseed => self.earlier.copy_from_slice(last),
            // Nothing is learned, so nothing can be learned faster.
            Order::Settle | Order::Steady => {}
        }
        let from_last = Self::even_change(&mut self.change, now, last);
        let from_earlier = Self::even_change(&mut self.change, now, &self.earlier);
        let before = last.iter().zip(&self.earlier);
        for (change, (now, (last, earlier))) in self.change.iter_mut().zip(now.iter().zip(before)) {
            // Both must be over the limit, so the smaller one decides.
            let one = (now - last - from_last).abs();
            *change = one.min((now - earlier - from_earlier).abs());
        }
        self.earlier.copy_from_slice(last);
        CellSet::active(&per_cell(&self.change, 0, |count: u8, change| {
            count.saturating_add(u8::from(change > PIXEL_CHANGE))
        }))
    }
}
