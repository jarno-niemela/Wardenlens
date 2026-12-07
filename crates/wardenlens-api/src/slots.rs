//! The one slot counter of the API (ADR 0008 section 7, ADR 0007 section 9; ticket #500, SEC-10):
//! a global cap and a per-principal cap, counted under one lock so the check order
//! (per-principal `429`, then global `503`) is atomic.
//!
//! One implementation serves every long-lived stream class: the HTTP live route and the
//! live WebSocket of #304 share **one** [`Slots`] (the live caps count every transport together,
//! ADR 0008 section 7), and the event socket (`events_ws`) has its own instance with its own caps.
//! A [`Slot`] is moved into the task that owns the stream (the live pump, the socket task) and
//! released when that task drops it; a refusal never holds one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::auth::Principal;

/// Why a stream or socket was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum Refusal {
    /// The principal already holds its share: `429`.
    #[error("the principal holds the most slots it may")]
    PerPrincipal,
    /// Every live stream the service allows is open: `503`.
    #[error("every slot the service allows is taken")]
    Global,
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    per: HashMap<Principal, usize>,
}

/// The counters, shared by the owner (the live settings, the event hub) and every [`Slot`].
#[derive(Debug, Default)]
pub(super) struct Slots {
    counts: Mutex<Counts>,
}

impl Slots {
    /// Takes a slot for `who`, or says why not. The per-principal cap is checked first.
    pub(super) fn try_acquire(
        self: &Arc<Self>,
        who: Principal,
        max_total: usize,
        max_per_principal: usize,
    ) -> Result<Slot, Refusal> {
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let held = counts.per.get(&who).copied().unwrap_or(0);
        if held >= max_per_principal {
            return Err(Refusal::PerPrincipal);
        }
        if counts.total >= max_total {
            return Err(Refusal::Global);
        }
        counts.total = counts.total.saturating_add(1);
        counts.per.insert(who.clone(), held.saturating_add(1));
        Ok(Slot {
            slots: Arc::clone(self),
            who,
        })
    }

    /// What [`Slots::try_acquire`] would answer now, taking nothing: the same order (per-principal
    /// first, then global). A caller that must answer for several counters at once peeks them all,
    /// so that its answer follows the order of the ADR and a refusal never held a slot.
    pub(super) fn check(
        &self,
        who: &Principal,
        max_total: usize,
        max_per_principal: usize,
    ) -> Result<(), Refusal> {
        let counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.per.get(who).copied().unwrap_or(0) >= max_per_principal {
            return Err(Refusal::PerPrincipal);
        }
        if counts.total >= max_total {
            return Err(Refusal::Global);
        }
        Ok(())
    }

    /// Principals holding at least one slot.
    #[cfg(test)]
    pub(super) fn principals(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .per
            .len()
    }

    /// Streams holding a slot now.
    #[cfg(test)]
    pub(super) fn open(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total
    }
}

/// One stream's or socket's share of both caps; released on drop, whichever way the stream ends.
#[derive(Debug)]
pub(super) struct Slot {
    slots: Arc<Slots>,
    who: Principal,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut counts = self
            .slots
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        counts.total = counts.total.saturating_sub(1);
        if let Some(held) = counts.per.get_mut(&self.who) {
            *held = held.saturating_sub(1);
            if *held == 0 {
                counts.per.remove(&self.who);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_slot_leaves_no_principal_entry() {
        let slots = Arc::new(Slots::default());
        let who = Principal::Token("t".into());
        let a = slots.try_acquire(who.clone(), 4, 2).unwrap();
        let b = slots.try_acquire(who, 4, 2).unwrap();
        assert_eq!((slots.open(), slots.principals()), (2, 1));
        drop(a);
        assert_eq!((slots.open(), slots.principals()), (1, 1));
        drop(b);
        assert_eq!((slots.open(), slots.principals()), (0, 0));
    }
}

#[cfg(test)]
mod shared_tests {
    use super::*;

    fn who(n: u8) -> Principal {
        Principal::Token(format!("t{n}"))
    }

    /// One counter, whatever transport takes from it: the HTTP live route and the live WebSocket
    /// hold slots of the same `Slots`, and the global cap counts both.
    #[test]
    fn two_takers_of_one_counter_share_its_global_cap() {
        let slots = Arc::new(Slots::default());
        let http = Arc::clone(&slots);
        let ws = Arc::clone(&slots);
        let a = http.try_acquire(who(1), 2, 2).unwrap();
        let b = ws.try_acquire(who(2), 2, 2).unwrap();
        assert_eq!(http.try_acquire(who(3), 2, 2).unwrap_err(), Refusal::Global);
        assert_eq!(ws.try_acquire(who(4), 2, 2).unwrap_err(), Refusal::Global);
        drop(a);
        assert_eq!(slots.open(), 1);
        let _c = ws.try_acquire(who(3), 2, 2).unwrap();
        drop(b);
    }

    /// The check order over every cap pair: per-principal first, then global, and a refusal takes
    /// nothing.
    #[test]
    fn the_order_and_the_cost_of_a_refusal_hold_for_every_cap_pair() {
        for max_total in 0..=3usize {
            for max_per in 0..=3usize {
                let slots = Arc::new(Slots::default());
                let mut held = Vec::new();
                for _ in 0..max_per.min(max_total) {
                    held.push(slots.try_acquire(who(1), max_total, max_per).unwrap());
                }
                let want = if held.len() >= max_per {
                    Refusal::PerPrincipal
                } else {
                    Refusal::Global
                };
                let got = slots.try_acquire(who(1), max_total, max_per).unwrap_err();
                assert_eq!(got, want, "total {max_total}, per {max_per}");
                assert_eq!(slots.open(), held.len(), "a refusal took a slot");
                // Another principal is only bound by the global cap.
                let other = slots.try_acquire(who(2), max_total, max_per);
                let room = max_per > 0 && held.len() < max_total;
                assert_eq!(other.is_ok(), room, "total {max_total}, per {max_per}");
            }
        }
    }
}
