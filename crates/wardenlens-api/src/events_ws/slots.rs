//! The socket caps (ADR 0007 section 9 "Limits"): a global cap and a per-principal cap, counted
//! together under one lock so the check order (per-principal `429`, then global `503`) is
//! atomic. A [`Slot`] is held by the upgraded socket's task for its whole life; a refusal never
//! holds one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use wardenlens_core::user::UserId;

/// Who holds a socket: the token id for a bearer token, the user id for a session (ADR 0007
/// section 9: authoritative for every WebSocket in the service).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Principal {
    /// An API token, by its id.
    Token(String),
    /// A browser session, by its user.
    User(UserId),
}

/// Why a socket was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum Refusal {
    /// The principal already holds its share: `429`.
    #[error("the principal holds the most event sockets it may")]
    PerPrincipal,
    /// Every socket the service allows is open: `503`.
    #[error("every event socket the service allows is open")]
    Global,
}

#[derive(Debug, Default)]
struct Counts {
    total: usize,
    per: HashMap<Principal, usize>,
}

/// The counters; shared by the hub and every [`Slot`].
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

    /// Sockets open now.
    #[cfg(test)]
    pub(super) fn open(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .total
    }

    /// Distinct principals holding at least one socket.
    #[cfg(test)]
    pub(super) fn principals(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .per
            .len()
    }
}

/// One open socket's share of both caps; released on drop, whichever way the socket ends.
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
