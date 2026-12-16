//! The page's cache of the live capabilities document, as a pure state machine (ADR 0008 section 8, #570, #717).
//!
//! The page asks the server once and keeps what it said, with two rules about a failure:
//!
//! * a **success** is kept for the life of the page (nothing in the document is per user);
//! * a **failure** is kept only for the session it happened under. It is asked again when the session changes (a sign-in
//!   after a `401`, a new CSRF token), and a **transient** failure (a `5xx`, a timeout, a network error) is also asked again
//!   after [`RETRY_BACKOFF_MS`]. A session gets at most [`MAX_ATTEMPTS_PER_SESSION`] asks, so a server that keeps failing
//!   is asked a bounded number of times and a tile never waits on it more than once per open.
//!
//! The caller moves time and the network: it calls [`Cache::ask`] when a tile wants the document, does what the
//! [`Step`] says, and reports the end of a fetch with [`Cache::settle`]. Nothing here reads a clock or a browser type.

use super::capabilities::Capabilities;
use crate::api::client::{ApiError, TransportError};

/// How long a transient failure is kept before the next ask goes to the server again, milliseconds. It is longer than the
/// fetch's own timeout (5 s), so a retry never overlaps the fetch it follows, and short enough that the next tile the user
/// opens after the server recovered benefits.
pub const RETRY_BACKOFF_MS: u64 = 10_000;

/// How many fetches one session gets: the first and one retry.
pub const MAX_ATTEMPTS_PER_SESSION: u8 = 2;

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
    /// A fetch runs: its ticket, the session it was made under and how many fetches this session has had (this one included).
    InFlight {
        ticket: u32,
        session: Option<String>,
        attempts: u8,
    },
    /// The document, for the life of the page.
    Known(Capabilities),
    /// The last fetch failed, under `session`, at `at_ms`; the session has had `attempts` fetches.
    Failed {
        session: Option<String>,
        attempts: u8,
        failure: Failure,
        at_ms: u64,
    },
}

/// The cache. One per page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    state: State,
    next_ticket: u32,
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
        }
    }

    /// A tile wants the document under `session` (the CSRF token of the signed-in session, `None` when not signed in) at
    /// `now_ms` (a monotonic clock).
    pub fn ask(&mut self, session: Option<&str>, now_ms: u64) -> Step {
        let attempts = match &self.state {
            State::Known(known) => return Step::Use(*known),
            State::InFlight { .. } => return Step::Wait,
            State::Empty => 1,
            State::Failed {
                session: failed_under,
                attempts,
                failure,
                at_ms,
            } => {
                if failed_under.as_deref() != session {
                    // A new session: the failure says nothing about it.
                    1
                } else if *failure == Failure::Transient
                    && *attempts < MAX_ATTEMPTS_PER_SESSION
                    && now_ms.saturating_sub(*at_ms) >= RETRY_BACKOFF_MS
                {
                    attempts.saturating_add(1)
                } else {
                    return Step::Use(Capabilities::NONE);
                }
            }
        };
        let ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.wrapping_add(1);
        self.state = State::InFlight {
            ticket,
            session: session.map(str::to_owned),
            attempts,
        };
        Step::Fetch(ticket)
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
            attempts,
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
                attempts: *attempts,
                failure,
                at_ms: now_ms,
            },
        };
        true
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

#[cfg(test)]
#[path = "capabilities_cache_tests.rs"]
mod tests;
