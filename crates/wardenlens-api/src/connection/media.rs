//! The per-connection media-stream budget and the live sub-cap (ADR 0008 section 4, amended by
//! #393; ticket #500).
//!
//! One HTTP/2 connection is shared by every tab of a browser, so the server counts the **media
//! streams** (live streams, clip responses, recaps and recording downloads) **per connection**
//! with two limits: the **budget** counts all of them and the **live sub-cap** counts only the
//! live ones, so at least two slots of the budget are always left for clips, recaps and
//! downloads. Admission is decided on **one atomic word** holding both counts and changed by a
//! single `fetch_update`, so concurrent requests cannot overshoot either limit and the two
//! checks cannot disagree: a live request is admitted only if `live < sub_cap` **and**
//! `total < budget`; any other only if `total < budget`. A refused request takes nothing.
//!
//! The [`MediaGuard`] is a field of the response **body** and is released when hyper drops the
//! body, never when the handler returns (the request is gone by then). It is a counter slot, not
//! an owner of the stream.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const LIVE_SHIFT: u32 = 32;
const TOTAL_MASK: u64 = 0xFFFF_FFFF;

/// Why a media stream was refused: the fixed code of the `503` (ADR 0008 section 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum MediaRefusal {
    /// A live request over the live sub-cap or the budget: `503 use_ws`.
    #[error("the connection holds the most live streams it may")]
    UseWs,
    /// A clip, recap or download over the budget: `503 connection_busy`.
    #[error("the connection holds the most media streams it may")]
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "constructed by clips, recaps and downloads (#308, #395)"
        )
    )]
    ConnectionBusy,
}

impl MediaRefusal {
    /// The fixed error code of the answer.
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::UseWs => "use_ws",
            Self::ConnectionBusy => "connection_busy",
        }
    }
}

/// The two counts of one connection, `live` in the high half and `total` in the low half.
#[derive(Debug, Clone, Default)]
pub(crate) struct MediaBudget {
    word: Arc<AtomicU64>,
}

const fn live_of(word: u64) -> u64 {
    word >> LIVE_SHIFT
}

const fn total_of(word: u64) -> u64 {
    word & TOTAL_MASK
}

impl MediaBudget {
    /// Admits a live stream when `live < sub_cap` and `total < budget`.
    pub(crate) fn try_live(&self, budget: u32, sub_cap: u32) -> Result<MediaGuard, MediaRefusal> {
        self.admit(true, budget, sub_cap)
            .map_err(|()| MediaRefusal::UseWs)
    }

    /// Admits a clip, recap or download when `total < budget`.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used by clips, recaps and downloads (#308, #395)")
    )]
    pub(crate) fn try_other(&self, budget: u32) -> Result<MediaGuard, MediaRefusal> {
        self.admit(false, budget, u32::MAX)
            .map_err(|()| MediaRefusal::ConnectionBusy)
    }

    fn admit(&self, live: bool, budget: u32, sub_cap: u32) -> Result<MediaGuard, ()> {
        self.word
            .try_update(Ordering::AcqRel, Ordering::Acquire, |w| {
                if total_of(w) >= u64::from(budget) {
                    return None;
                }
                if live {
                    if live_of(w) >= u64::from(sub_cap) {
                        return None;
                    }
                    // Both halves are far below their limits here (`budget` is a `u32` and the
                    // check above passed), so the sums cannot carry into the other half.
                    return w.checked_add(1 << LIVE_SHIFT)?.checked_add(1);
                }
                w.checked_add(1)
            })
            .map(|_| MediaGuard {
                word: Arc::clone(&self.word),
                live,
            })
            .map_err(|_| ())
    }

    /// The streams counted now, as `(live, total)`.
    #[cfg(test)]
    pub(crate) fn counts(&self) -> (u64, u64) {
        let w = self.word.load(Ordering::Acquire);
        (live_of(w), total_of(w))
    }
}

/// One media stream's share of the connection's budget; released on drop.
#[derive(Debug)]
pub(crate) struct MediaGuard {
    word: Arc<AtomicU64>,
    live: bool,
}

impl Drop for MediaGuard {
    fn drop(&mut self) {
        let sub = if self.live {
            (1u64 << LIVE_SHIFT) + 1
        } else {
            1
        };
        // The count this guard added is still in the word, so the subtraction cannot borrow; a
        // failed update (it cannot) leaves the word as it was.
        let _ = self
            .word
            .try_update(Ordering::AcqRel, Ordering::Acquire, |w| w.checked_sub(sub));
    }
}

#[cfg(test)]
#[expect(clippy::arithmetic_side_effects, reason = "test code")]
mod tests {
    use super::*;

    /// Every `(budget, sub_cap)` of the ADR's ranges: budget 3-12, sub-cap 1 to `min(10,
    /// budget - 2)`.
    fn ranges() -> impl Iterator<Item = (u32, u32)> {
        (3..=12u32).flat_map(|b| (1..=10u32.min(b - 2)).map(move |s| (b, s)))
    }

    /// With only live streams the sub-cap is what refuses: exactly `sub_cap` are admitted, the
    /// next is `UseWs`, and the budget is never reached (there are always 2 places left).
    #[test]
    fn live_alone_is_refused_at_the_sub_cap_and_leaves_two_places() {
        for (budget, sub_cap) in ranges() {
            let m = MediaBudget::default();
            let mut held = Vec::new();
            for _ in 0..sub_cap {
                held.push(m.try_live(budget, sub_cap).unwrap());
            }
            assert_eq!(m.counts(), (u64::from(sub_cap), u64::from(sub_cap)));
            assert_eq!(
                m.try_live(budget, sub_cap).unwrap_err(),
                MediaRefusal::UseWs
            );
            // The two places a clip, recap or download still has.
            let a = m.try_other(budget).unwrap();
            let b = m.try_other(budget).unwrap();
            drop((a, b, held));
            assert_eq!(m.counts(), (0, 0), "{budget}/{sub_cap}");
        }
    }

    /// The budget refuses a live request as well, even under the sub-cap, and the answer to a
    /// clip, recap or download at the budget is `ConnectionBusy`.
    #[test]
    fn the_budget_counts_other_media_and_refuses_both_kinds() {
        for (budget, sub_cap) in ranges() {
            let m = MediaBudget::default();
            // Fill the budget with other media: no live stream fits.
            let others: Vec<_> = (0..budget).map(|_| m.try_other(budget).unwrap()).collect();
            assert_eq!(
                m.try_live(budget, sub_cap).unwrap_err(),
                MediaRefusal::UseWs
            );
            assert_eq!(
                m.try_other(budget).unwrap_err(),
                MediaRefusal::ConnectionBusy
            );
            assert_eq!(m.counts(), (0, u64::from(budget)), "a refusal took a place");
            // One place freed: a live stream fits again (the sub-cap is not reached).
            let mut others = others;
            drop(others.pop());
            let live = m.try_live(budget, sub_cap).unwrap();
            assert_eq!(m.counts(), (1, u64::from(budget)));
            assert_eq!(
                m.try_live(budget, sub_cap).unwrap_err(),
                MediaRefusal::UseWs
            );
            drop((live, others));
            assert_eq!(m.counts(), (0, 0));
        }
    }

    /// Live and other media together: `total < budget` and `live < sub_cap` are both needed.
    #[test]
    fn a_live_request_needs_both_counts_below_their_limits() {
        // budget 6, sub-cap 4: three other streams leave room for three live ones only.
        let m = MediaBudget::default();
        let _others: Vec<_> = (0..3).map(|_| m.try_other(6).unwrap()).collect();
        let _live: Vec<_> = (0..3).map(|_| m.try_live(6, 4).unwrap()).collect();
        assert_eq!(m.counts(), (3, 6));
        assert!(m.try_live(6, 4).is_err());
        assert!(m.try_other(6).is_err());
    }

    /// Releasing a guard gives back exactly what it took, whatever its kind, in any order.
    #[test]
    fn a_guard_gives_back_exactly_its_own_kind() {
        let m = MediaBudget::default();
        let live = m.try_live(12, 10).unwrap();
        let other = m.try_other(12).unwrap();
        assert_eq!(m.counts(), (1, 2));
        drop(live);
        assert_eq!(m.counts(), (0, 1));
        drop(other);
        assert_eq!(m.counts(), (0, 0));
    }

    /// Every clone of the budget (one per request on the connection) counts into the same word.
    #[test]
    fn clones_share_one_word() {
        let a = MediaBudget::default();
        let b = a.clone();
        let _g = a.try_live(3, 1).unwrap();
        assert_eq!(b.try_live(3, 1).unwrap_err(), MediaRefusal::UseWs);
        assert_eq!(b.counts(), (1, 1));
    }

    /// Hostile limits never overflow: a zero budget or sub-cap refuses everything, and `u32::MAX`
    /// limits still admit without carrying out of the low half.
    #[test]
    fn extreme_limits_neither_overflow_nor_admit_past_zero() {
        let m = MediaBudget::default();
        assert!(m.try_live(0, 5).is_err());
        assert!(m.try_live(5, 0).is_err());
        assert!(m.try_other(0).is_err());
        let g = m.try_live(u32::MAX, u32::MAX).unwrap();
        assert_eq!(m.counts(), (1, 1));
        drop(g);
        assert_eq!(m.counts(), (0, 0));
    }

    #[test]
    fn each_refusal_has_its_fixed_code() {
        assert_eq!(MediaRefusal::UseWs.code(), "use_ws");
        assert_eq!(MediaRefusal::ConnectionBusy.code(), "connection_busy");
    }

    /// Threads hammer a budget of 6 with live streams (sub-cap 4) and other media: no thread ever
    /// sees a count past a limit while holding its guard, and the word returns to zero.
    #[test]
    fn concurrent_admission_never_overshoots_either_limit() {
        let m = MediaBudget::default();
        let threads: Vec<_> = (0..8u32)
            .map(|t| {
                let m = m.clone();
                std::thread::spawn(move || {
                    for i in 0..2000u32 {
                        let guard = if (t + i) % 2 == 0 {
                            m.try_live(6, 4)
                        } else {
                            m.try_other(6)
                        };
                        if let Ok(g) = guard {
                            let (live, total) = m.counts();
                            assert!(live <= 4 && total <= 6, "({live}, {total})");
                            drop(g);
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(m.counts(), (0, 0));
    }
}
