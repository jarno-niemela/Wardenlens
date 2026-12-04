//! The live stream caps (ADR 0008 section 7): a global cap and a per-principal cap, counted
//! under one lock so the check order (per-principal `429`, then global `503`) is atomic. A
//! [`Slot`] is moved into the pump and released when the pump drops it; a refusal never holds one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::auth::Principal;

/// Why a stream was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum Refusal {
    /// The principal already holds its share: `429`.
    #[error("the principal holds the most live streams it may")]
    PerPrincipal,
    /// Every live stream the service allows is open: `503`.
    #[error("every live stream the service allows is open")]
    Global,
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    per: HashMap<Principal, usize>,
}

/// The counters, shared by the settings and every [`Slot`].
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

/// One stream's share of both caps; released on drop, whichever way the stream ends.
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
