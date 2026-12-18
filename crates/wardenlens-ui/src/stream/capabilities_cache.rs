//! The page's cache of the live capabilities document, as a pure state machine (ADR 0008 section 8, #570, #717).
//!
//! The page asks the server once and keeps what it said, with two rules about a failure:
//!
//! * a **success** is kept for the life of the page (nothing in the document is per user);
//! * a **failure** is kept only for the session it happened under. It is asked again when the session changes (a sign-in
//!   after a `401`, a new CSRF token), and a **transient** failure (a `5xx`, a timeout, a network error) is also asked again
//!   after [`RETRY_BACKOFF_MS`]. A session gets at most [`MAX_ATTEMPTS_PER_SESSION`] asks, counted per session over the last
//!   [`SESSIONS_KEPT`] distinct keys, so a server that keeps failing is asked a bounded number of times even when another
//!   key (the signed-out `None` of a disposed tile) comes in between. Beyond [`SESSIONS_KEPT`] distinct keys the oldest key
//!   is forgotten and starts again; each new key needs a new CSRF token, so that is a sign-in a page cannot make up.
//!
//! The session key is the CSRF token, so it is held as a [`Secret`]: nothing here can print it (SEC-6).
//!
//! The caller moves time and the network: it calls [`Cache::ask`] when a tile wants the document, does what the
//! [`Step`] says, and reports the end of a fetch with [`Cache::settle`]. Nothing here reads a clock or a browser type.

use super::capabilities::Capabilities;
use crate::api::client::{ApiError, TransportError};
use crate::api::types::Secret;

/// How long a transient failure is kept before the next ask goes to the server again, milliseconds. It is longer than the
/// fetch's own timeout (5 s), and the caller aborts a fetch that times out, so a retry never overlaps the fetch it follows;
/// it is short enough that the next tile the user opens after the server recovered benefits.
pub const RETRY_BACKOFF_MS: u64 = 10_000;

/// How many fetches one session gets: the first and one retry.
pub const MAX_ATTEMPTS_PER_SESSION: u8 = 2;

/// How many sessions the cache counts fetches for. A page sees a handful (signed out, then each sign-in); the oldest is
/// forgotten first, so the memory is fixed.
pub const SESSIONS_KEPT: usize = 4;

/// Why a fetch gave nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    /// The server or the network may answer next time: a `5xx` or `429`, a transport error, a timeout.
    Transient,
    /// Asking again under the same session gives the same answer: a `401`, another status, a body that is not JSON.
    Final,
}

impl Failure {
    /// What a failed call of the capabilities route means.
    #[must_use]
    pub fn of(error: &ApiError) -> Self {
        match error {
            ApiError::Status(429 | 500..=599) | ApiError::Transport(TransportError::Network) => {
                Self::Transient
            }
            _ => Self::Final,
        }
    }
}

/// What the caller does after [`Cache::ask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Use this: the document, or [`Capabilities::NONE`] for a failure that is kept.
    Use(Capabilities),
    /// A fetch is in flight: wait for it, then read [`Cache::known`].
    Wait,
    /// Start a fetch and report its end with [`Cache::settle`] under this ticket.
    Fetch(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Never asked.
    Empty,
    /// A fetch runs: its ticket and the session it was made under.
    InFlight {
        ticket: u32,
        session: Option<Secret>,
    },
    /// The document, for the life of the page.
    Known(Capabilities),
    /// The last fetch failed, under `session`, at `at_ms`.
    Failed {
        session: Option<Secret>,
        failure: Failure,
        at_ms: u64,
    },
}

/// The cache. One per page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    state: State,
    next_ticket: u32,
    /// How many fetches each recent session has had, the most recently asked last (at most [`SESSIONS_KEPT`]).
    tried: Vec<(Option<Secret>, u8)>,
}

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    /// An empty cache.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::Empty,
            next_ticket: 0,
            tried: Vec::new(),
        }
    }

    /// A tile wants the document under `session` (the CSRF token of the signed-in session, `None` when not signed in) at
    /// `now_ms` (a monotonic clock).
    pub fn ask(&mut self, session: Option<&str>, now_ms: u64) -> Step {
        match &self.state {
            State::Known(known) => return Step::Use(*known),
            State::InFlight { .. } => return Step::Wait,
            State::Empty => {}
            State::Failed {
                session: failed_under,
                failure,
                at_ms,
            } => {
                // The failure binds its own session only; under it, a transient one is asked again after the backoff.
                let same = failed_under.as_ref().map(Secret::expose) == session;
                let due = *failure == Failure::Transient
                    && now_ms.saturating_sub(*at_ms) >= RETRY_BACKOFF_MS;
                if same && !due {
                    return Step::Use(Capabilities::NONE);
                }
            }
        }
        if !self.count_attempt(session) {
            return Step::Use(Capabilities::NONE);
        }
        let ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.wrapping_add(1);
        self.state = State::InFlight {
            ticket,
            session: session.map(|token| Secret::new(token.to_owned())),
        };
        Step::Fetch(ticket)
    }

    /// Counts one more fetch for `session`; `false` (nothing counted) when it has had [`MAX_ATTEMPTS_PER_SESSION`].
    fn count_attempt(&mut self, session: Option<&str>) -> bool {
        let at = self
            .tried
            .iter()
            .position(|(key, _)| key.as_ref().map(Secret::expose) == session);
        let (key, had) = match at {
            Some(i) => self.tried.remove(i),
            None => (session.map(|token| Secret::new(token.to_owned())), 0),
        };
        let allowed = had < MAX_ATTEMPTS_PER_SESSION;
        let now_had = if allowed { had.saturating_add(1) } else { had };
        // Most recently asked last; the oldest goes when the list is full.
        if self.tried.len() >= SESSIONS_KEPT {
            self.tried.remove(0);
        }
        self.tried.push((key, now_had));
        allowed
    }

    /// The fetch of `ticket` ended (the answer, or the failure, or its timeout). Only the fetch in flight settles the cache:
    /// a second report of the same ticket (the fetch and its timeout both report) and a report of an older ticket change
    /// nothing. Returns whether this report was the one that counted.
    pub fn settle(
        &mut self,
        ticket: u32,
        outcome: Result<Capabilities, Failure>,
        now_ms: u64,
    ) -> bool {
        let State::InFlight {
            ticket: running,
            session,
        } = &self.state
        else {
            return false;
        };
        if *running != ticket {
            return false;
        }
        self.state = match outcome {
            Ok(known) => State::Known(known),
            Err(failure) => State::Failed {
                session: session.clone(),
                failure,
                at_ms: now_ms,
            },
        };
        true
    }

    /// The document, once known (`None` while it is not: never asked, in flight, or failed).
    #[must_use]
    pub const fn document(&self) -> Option<Capabilities> {
        match &self.state {
            State::Known(known) => Some(*known),
            _ => None,
        }
    }

    /// What the cache knows now: the document, or nothing known.
    #[must_use]
    pub const fn known(&self) -> Capabilities {
        match &self.state {
            State::Known(known) => *known,
            _ => Capabilities::NONE,
        }
    }
}

/// Adds `item` to the end of `list`, first dropping the oldest entries so that at most `max` remain (the page's list of
/// watchers of the document: a page mounted again and again while the server stays down must not grow it without end).
/// With `max` of zero nothing is kept.
#[cfg_attr(
    all(not(test), not(target_arch = "wasm32")),
    expect(
        dead_code,
        reason = "its only non-test caller is `player.rs`, which is built for wasm only"
    )
)]
pub(crate) fn push_bounded<T>(list: &mut Vec<T>, item: T, max: usize) {
    if max == 0 {
        list.clear();
        return;
    }
    let excess = list.len().saturating_sub(max.saturating_sub(1));
    list.drain(..excess);
    list.push(item);
}

#[cfg(test)]
#[path = "capabilities_cache_tests.rs"]
mod tests;
