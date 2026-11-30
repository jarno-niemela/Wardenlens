//! The login throttle policy (ADR 0009 section 5): pure, `now` is an input.
//!
//! The policy is reserve then commit: [`Throttle::try_reserve`] counts an attempt as pending in
//! every scope before any hash is computed, then exactly one of [`Throttle::commit_failure`],
//! [`Throttle::commit_success`] or [`Throttle::release`] resolves it. Pending attempts count
//! toward every limit exactly like failures. The state is in memory and bounded; it is owned by
//! one adapter behind its own lock (#292), which also owns the admission guards of section 5.1
//! and the drop-release of a [`Reservation`]: nothing here is async or shared.
//!
//! | scope | limit per 15 min | kind |
//! |---|---|---|
//! | (username, peer) pair, on the full canonical address | 5 | hard |
//! | username-wide | 20, then a ceiling of 100 | soft, then hard (the ceiling survives a success) |
//! | peer: IPv4 address, IPv6 `/64` (Tailscale addresses: the full address); loopback is one key | 20 | hard (soft for loopback) |
//! | all logins | 60 | soft |
//!
//! A hard scope refuses whenever its count (failures in the window plus attempts in flight) has
//! reached its limit. A soft scope refuses exactly when its count has reached its limit **and**
//! the request's own pair has a failure or a pending attempt; the test is always the pair.

mod counter;
mod keys;

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

use crate::time::Timestamp;
use counter::Counter;
pub use keys::{MAX_NAME_KEY_BYTES, NameKey, Peer, PeerKey};

/// The sliding window, in milliseconds (15 minutes).
pub const WINDOW_MS: i64 = 900_000;
/// Failures per window for one (username, peer address) pair (hard).
pub const PAIR_LIMIT: usize = 5;
/// Failures per window for one username from every address together (soft).
pub const USERNAME_SOFT_LIMIT: usize = 20;
/// Failures per window for one username that no success resets (hard ceiling).
pub const USERNAME_CEILING: usize = 100;
/// Failures per window for one peer key (hard; soft for the loopback key).
pub const PEER_LIMIT: usize = 20;
/// Failures per window over all logins (soft).
pub const GLOBAL_SOFT_LIMIT: usize = 60;
/// A reservation neither committed nor released is dropped after this long (30 s).
pub const RESERVATION_TTL_MS: i64 = 30_000;
/// The most keys in each map. When full, the key evicted is the one with nothing pending whose
/// newest failure is oldest.
pub const MAX_KEYS: usize = 4096;
/// The most reservations in flight at once; the admission slots (8) keep a real server far
/// below it. A further `try_reserve` is refused.
pub const MAX_RESERVATIONS: usize = 1024;
/// The least a `Retry-After` says.
pub const MIN_RETRY_AFTER_SECS: u32 = 1;
/// The most a `Retry-After` says.
pub const MAX_RETRY_AFTER_SECS: u32 = 900;
/// What a pending-only count says: nothing is ageing out, so a short retry.
pub const PENDING_RETRY_AFTER_SECS: u32 = 5;
/// Instants kept per key beyond its limit. Failures past a limit only come from late commits
/// and charges recorded by the admission guard, so this is a memory bound, not a policy.
const MAX_OVERSHOOT: usize = 256;

/// The scope that refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The (username, peer address) pair.
    Pair,
    /// The username-wide hard ceiling.
    UsernameCeiling,
    /// The username-wide soft limit (and the pair is dirty).
    Username,
    /// The peer key (for loopback: soft, and the pair is dirty).
    Peer,
    /// All logins (soft, and the pair is dirty).
    Global,
    /// [`MAX_RESERVATIONS`] attempts are already in flight.
    Capacity,
}

/// A refusal: the login is a `429 too_many_attempts` with this `Retry-After` (a [`Scope::Capacity`]
/// refusal is the adapter's `503`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    /// The refusing scope with the longest wait.
    pub scope: Scope,
    /// Seconds, from [`MIN_RETRY_AFTER_SECS`] to [`MAX_RETRY_AFTER_SECS`]. When several scopes
    /// refuse it is the longest of theirs, since a retry needs all of them to have cleared.
    pub retry_after_secs: u32,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "too many login attempts ({:?}), retry in {} s",
            self.scope, self.retry_after_secs
        )
    }
}

impl std::error::Error for Refused {}

/// Whether a resolution arrived before the reservation's expiry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Commit {
    /// The reservation was still held; its pending count was removed.
    InTime,
    /// The reservation had expired (its pending count was removed at the expiry). A late
    /// failure is still recorded; the adapter logs it.
    Late,
}

/// An attempt counted as pending in every scope. Resolve it exactly once with
/// [`Throttle::commit_failure`], [`Throttle::commit_success`] or [`Throttle::release`]; a
/// reservation that is never resolved expires after [`RESERVATION_TTL_MS`]. It is neither `Clone`
/// nor `Copy`, and belongs to the [`Throttle`] that issued it.
#[derive(Debug)]
pub struct Reservation {
    id: u64,
    name: NameKey,
    addr: IpAddr,
    peer: PeerKey,
}

#[derive(Debug)]
struct Live {
    name: NameKey,
    addr: IpAddr,
    peer: PeerKey,
    at: i64,
}

/// The login throttle state.
#[derive(Debug, Default)]
pub struct Throttle {
    pair: BTreeMap<(NameKey, IpAddr), Counter>,
    username: BTreeMap<NameKey, Counter>,
    ceiling: BTreeMap<NameKey, Counter>,
    peer: BTreeMap<PeerKey, Counter>,
    global: Counter,
    live: BTreeMap<u64, Live>,
    next_id: u64,
    expired: u64,
}

/// The refusal being built: the scope with the longest wait wins (the first on a tie).
struct Verdict(Option<Refused>);

impl Verdict {
    fn add(&mut self, scope: Scope, retry_after_secs: u32) {
        if self.0.is_none_or(|r| retry_after_secs > r.retry_after_secs) {
            self.0 = Some(Refused {
                scope,
                retry_after_secs,
            });
        }
    }
}

/// The counter of `key`, made if absent. A full map first evicts one key: among those with
/// nothing pending the one whose newest failure is oldest (the smallest key on a tie); if every
/// key has something pending (not reachable while [`MAX_RESERVATIONS`] is below [`MAX_KEYS`])
/// the same rule over all keys, so the function stays total.
fn slot<'a, K: Ord + Clone>(map: &'a mut BTreeMap<K, Counter>, key: &K) -> &'a mut Counter {
    if !map.contains_key(key) && map.len() >= MAX_KEYS {
        let victim = map
            .iter()
            .filter(|(_, c)| c.pending == 0)
            .min_by_key(|(_, c)| c.newest())
            .or_else(|| map.iter().min_by_key(|(_, c)| c.newest()))
            .map(|(k, _)| k.clone());
        if let Some(v) = victim {
            map.remove(&v);
        }
    }
    map.entry(key.clone()).or_default()
}

fn drop_pending<K: Ord>(map: &mut BTreeMap<K, Counter>, key: &K, now: i64) {
    if let Some(c) = map.get_mut(key) {
        c.pending = c.pending.saturating_sub(1);
        c.prune(now);
        if c.is_empty() {
            map.remove(key);
        }
    }
}

fn clear_failures<K: Ord>(map: &mut BTreeMap<K, Counter>, key: &K) {
    if let Some(c) = map.get_mut(key) {
        c.clear_failures();
        if c.is_empty() {
            map.remove(key);
        }
    }
}

impl Throttle {
    /// An empty throttle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reservations dropped by the 30 s expiry since the start. A bug is the only way to reach
    /// it, so the adapter logs a warning when this grows.
    #[must_use]
    pub fn expired_reservations(&self) -> u64 {
        self.expired
    }

    /// Reservations in flight now.
    #[must_use]
    pub fn reservations_in_flight(&self) -> usize {
        self.live.len()
    }

    /// Counts an attempt as pending in every scope, or refuses it.
    ///
    /// # Errors
    /// [`Refused`] with the scope and `Retry-After` when a hard scope is at its limit, a soft
    /// scope is at its limit and the pair is dirty, or [`MAX_RESERVATIONS`] are in flight.
    pub fn try_reserve(
        &mut self,
        now: Timestamp,
        name: &NameKey,
        peer: &Peer,
    ) -> Result<Reservation, Refused> {
        let now = now.as_unix_millis();
        self.expire(now);
        if self.live.len() >= MAX_RESERVATIONS {
            return Err(Refused {
                scope: Scope::Capacity,
                retry_after_secs: PENDING_RETRY_AFTER_SECS,
            });
        }
        self.assess(now, name, peer)?;
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let (addr, key) = (peer.addr(), peer.key());
        for c in [
            slot(&mut self.pair, &(name.clone(), addr)),
            slot(&mut self.username, name),
            slot(&mut self.ceiling, name),
            slot(&mut self.peer, &key),
        ] {
            c.pending = c.pending.saturating_add(1);
        }
        self.global.pending = self.global.pending.saturating_add(1);
        self.live.insert(
            id,
            Live {
                name: name.clone(),
                addr,
                peer: key,
                at: now,
            },
        );
        Ok(Reservation {
            id,
            name: name.clone(),
            addr,
            peer: key,
        })
    }

    /// The pending attempt becomes a failure in every scope, at `now`. A reservation that
    /// already expired still records its failure ([`Commit::Late`]).
    pub fn commit_failure(&mut self, r: Reservation, now: Timestamp) -> Commit {
        let now = now.as_unix_millis();
        self.expire(now);
        let Reservation {
            id,
            name,
            addr,
            peer,
        } = r;
        let outcome = self.resolve(id, &name, addr, peer, now);
        slot(&mut self.pair, &(name.clone(), addr)).push_failure(now, PAIR_LIMIT);
        slot(&mut self.username, &name).push_failure(now, USERNAME_SOFT_LIMIT);
        slot(&mut self.ceiling, &name).push_failure(now, USERNAME_CEILING);
        slot(&mut self.peer, &peer).push_failure(now, PEER_LIMIT);
        self.global.push_failure(now, GLOBAL_SOFT_LIMIT);
        outcome
    }

    /// A correct password: clears the failures of this (name, address) pair and of the
    /// username-wide soft counter. It does **not** reduce the hard ceiling count, the peer scope or the
    /// global bucket.
    pub fn commit_success(&mut self, r: Reservation, now: Timestamp) -> Commit {
        let now = now.as_unix_millis();
        self.expire(now);
        let Reservation {
            id,
            name,
            addr,
            peer,
        } = r;
        let outcome = self.resolve(id, &name, addr, peer, now);
        clear_failures(&mut self.pair, &(name.clone(), addr));
        clear_failures(&mut self.username, &name);
        outcome
    }

    /// Verification never started (queue full, wait timed out, client gone while waiting) or the
    /// server failed after a correct password: removes the pending count and records nothing.
    pub fn release(&mut self, r: Reservation, now: Timestamp) -> Commit {
        let now = now.as_unix_millis();
        self.expire(now);
        let Reservation {
            id,
            name,
            addr,
            peer,
        } = r;
        self.resolve(id, &name, addr, peer, now)
    }

    /// The unverified-login charge (section 5.1): one failure in the peer scope **only** (not
    /// the pair, the username or the global bucket), for the loopback key too.
    pub fn record_peer_failure(&mut self, now: Timestamp, key: PeerKey) {
        let now = now.as_unix_millis();
        self.expire(now);
        slot(&mut self.peer, &key).push_failure(now, PEER_LIMIT);
    }

    /// The admission peek: reserves and records nothing. Refuses when a non-loopback peer key is
    /// already at its hard limit; the loopback key is soft and is never refused here. It runs the
    /// reservation expiry first (hence `&mut self`), so it counts exactly what `try_reserve` would.
    ///
    /// # Errors
    /// [`Refused`] for [`Scope::Peer`] with the time the oldest counted failure leaves.
    pub fn peek_peer(&mut self, now: Timestamp, key: PeerKey) -> Result<(), Refused> {
        let now = now.as_unix_millis();
        self.expire(now);
        if key == PeerKey::Loopback {
            return Ok(());
        }
        match self.peer.get(&key) {
            Some(c) if c.count(now) >= PEER_LIMIT => Err(Refused {
                scope: Scope::Peer,
                retry_after_secs: c.secs_until_below(now, PEER_LIMIT),
            }),
            _ => Ok(()),
        }
    }

    /// A change of the user's row (`password_changed_at`, `disabled` or `role`): removes the
    /// failures of this name's pairs, username-wide counter and ceiling, and keeps the pending
    /// counts of attempts in flight. Peer and global counters are untouched.
    pub fn clear_name(&mut self, now: Timestamp, name: &NameKey) {
        let now = now.as_unix_millis();
        self.expire(now);
        let pairs: Vec<(NameKey, IpAddr)> = self
            .pair
            .keys()
            .filter(|(n, _)| n == name)
            .cloned()
            .collect();
        for k in &pairs {
            clear_failures(&mut self.pair, k);
        }
        clear_failures(&mut self.username, name);
        clear_failures(&mut self.ceiling, name);
    }

    fn assess(&self, now: i64, name: &NameKey, peer: &Peer) -> Result<(), Refused> {
        let pair = self.pair.get(&(name.clone(), peer.addr()));
        let dirty = pair.is_some_and(|c| c.count(now) > 0);
        let mut verdict = Verdict(None);
        // A soft scope's wait: the sooner of the pair turning clean and the scope dropping.
        let soft = |c: &Counter, limit: usize| {
            let clean = pair.map_or(MIN_RETRY_AFTER_SECS, |p| p.secs_until_clean(now));
            c.secs_until_below(now, limit).min(clean)
        };
        if let Some(c) = pair.filter(|c| c.count(now) >= PAIR_LIMIT) {
            verdict.add(Scope::Pair, c.secs_until_below(now, PAIR_LIMIT));
        }
        if let Some(c) = self
            .ceiling
            .get(name)
            .filter(|c| c.count(now) >= USERNAME_CEILING)
        {
            verdict.add(
                Scope::UsernameCeiling,
                c.secs_until_below(now, USERNAME_CEILING),
            );
        }
        if let Some(c) = self
            .peer
            .get(&peer.key())
            .filter(|c| c.count(now) >= PEER_LIMIT)
        {
            if peer.key() != PeerKey::Loopback {
                verdict.add(Scope::Peer, c.secs_until_below(now, PEER_LIMIT));
            } else if dirty {
                verdict.add(Scope::Peer, soft(c, PEER_LIMIT));
            }
        }
        if dirty {
            if let Some(c) = self
                .username
                .get(name)
                .filter(|c| c.count(now) >= USERNAME_SOFT_LIMIT)
            {
                verdict.add(Scope::Username, soft(c, USERNAME_SOFT_LIMIT));
            }
            if self.global.count(now) >= GLOBAL_SOFT_LIMIT {
                verdict.add(Scope::Global, soft(&self.global, GLOBAL_SOFT_LIMIT));
            }
        }
        verdict.0.map_or(Ok(()), Err)
    }

    /// Drops every reservation held for [`RESERVATION_TTL_MS`] or more, removing its pending
    /// count (the reservation may still be resolved later: [`Commit::Late`]).
    fn expire(&mut self, now: i64) {
        let due: Vec<u64> = self
            .live
            .iter()
            .filter(|(_, l)| now.saturating_sub(l.at) >= RESERVATION_TTL_MS)
            .map(|(id, _)| *id)
            .collect();
        for id in due {
            if let Some(l) = self.live.remove(&id) {
                self.unpend(&l.name, l.addr, l.peer, now);
                self.expired = self.expired.saturating_add(1);
            }
        }
    }

    /// Removes the reservation's pending count if it is still held. The count removed is the one
    /// the stored entry added, never the passed fields: a reservation of another throttle (same
    /// id, other keys) matches nothing, is `Late`, and removes nothing.
    fn resolve(
        &mut self,
        id: u64,
        name: &NameKey,
        addr: IpAddr,
        peer: PeerKey,
        now: i64,
    ) -> Commit {
        let ours = self
            .live
            .get(&id)
            .is_some_and(|l| l.name == *name && l.addr == addr && l.peer == peer);
        if !ours {
            return Commit::Late;
        }
        match self.live.remove(&id) {
            Some(l) => {
                self.unpend(&l.name, l.addr, l.peer, now);
                Commit::InTime
            }
            None => Commit::Late,
        }
    }

    fn unpend(&mut self, name: &NameKey, addr: IpAddr, peer: PeerKey, now: i64) {
        drop_pending(&mut self.pair, &(name.clone(), addr), now);
        drop_pending(&mut self.username, name, now);
        drop_pending(&mut self.ceiling, name, now);
        drop_pending(&mut self.peer, &peer, now);
        self.global.pending = self.global.pending.saturating_sub(1);
        self.global.prune(now);
    }
}

#[cfg(test)]
mod tests;
