//! The remote-access state the health route reports (ADR 0015 section 10).
//!
//! Pure: no I/O, no async. The adapter (#380) reads tailscaled and reports a [`ProbeOutcome`];
//! [`RemoteState::from_probe`] is the one mapping. The state is a fixed enum of five values and
//! carries no address, name or key (TYPE-1). Text from tailscaled is untrusted (SEC-2, SEC-10):
//! it is bounded, matched against an exact pass-list and never echoed (SEC-6): not in a result,
//! `Debug` or `Display`.

use std::fmt;

/// The longest `BackendState` text that is looked at, in bytes. Longer input is `unknown`
/// without being compared. Chosen well above the longest pass-list entry (`NeedsMachineAuth`).
pub const MAX_BACKEND_STATE_LEN: usize = 32;

/// The pass-list: the only `BackendState` strings with a meaning (ADR 0015 section 10, U9).
const RUNNING: &str = "Running";
const NEEDS_LOGIN: &str = "NeedsLogin";
const NEEDS_MACHINE_AUTH: &str = "NeedsMachineAuth";
const STOPPED: &str = "Stopped";

const _: () = assert!(NEEDS_MACHINE_AUTH.len() <= MAX_BACKEND_STATE_LEN);

/// The remote-access state. The wire values are fixed by ADR 0015 section 10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RemoteState {
    /// `remote.access = "none"`; the socket is never opened.
    NotConfigured,
    /// tailscaled answered and `BackendState` is exactly `Running`.
    Up,
    /// `BackendState` is exactly `NeedsLogin` or `NeedsMachineAuth`.
    LoginRequired,
    /// The socket is missing, refused or timed out, or `BackendState` is exactly `Stopped`.
    Down,
    /// Anything else: another string, an over-long or malformed body, an empty string.
    Unknown,
}

impl RemoteState {
    /// The stable lowercase wire name, as in the `remote` field of the health body.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::Up => "up",
            Self::LoginRequired => "login_required",
            Self::Down => "down",
            Self::Unknown => "unknown",
        }
    }

    /// Maps tailscaled's `BackendState` text. An exact, case-sensitive pass-list; anything else
    /// (another string, empty, other case, whitespace, over-long, non-ASCII) is `Unknown`. The
    /// input is never echoed.
    #[must_use]
    pub fn from_backend_state(raw: &str) -> Self {
        let Some(text) = bound_backend_state(raw) else {
            return Self::Unknown;
        };
        match text {
            RUNNING => Self::Up,
            NEEDS_LOGIN | NEEDS_MACHINE_AUTH => Self::LoginRequired,
            STOPPED => Self::Down,
            _ => Self::Unknown,
        }
    }

    /// The one mapping from a probe outcome to a state.
    #[must_use]
    pub fn from_probe(outcome: ProbeOutcome<'_>) -> Self {
        match outcome {
            ProbeOutcome::NotConfigured => Self::NotConfigured,
            ProbeOutcome::SocketMissing | ProbeOutcome::Refused | ProbeOutcome::TimedOut => {
                Self::Down
            }
            ProbeOutcome::Oversize | ProbeOutcome::Malformed => Self::Unknown,
            ProbeOutcome::Backend(raw) => Self::from_backend_state(raw),
        }
    }
}

/// Only the wire name; never any input text.
impl fmt::Display for RemoteState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns the text if it is short enough to compare, else `None` (SEC-2).
fn bound_backend_state(raw: &str) -> Option<&str> {
    (raw.len() <= MAX_BACKEND_STATE_LEN).then_some(raw)
}

/// What the tailscaled probe observed, for [`RemoteState::from_probe`]. The adapter builds it; it
/// does no mapping of its own. `Debug` never prints the `Backend` text.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProbeOutcome<'a> {
    /// `remote.access = "none"`: the socket is never opened.
    NotConfigured,
    /// The socket does not exist.
    SocketMissing,
    /// The connection was refused.
    Refused,
    /// The request timed out.
    TimedOut,
    /// The body was over the cap and was not parsed.
    Oversize,
    /// The body was not the expected shape.
    Malformed,
    /// The body parsed; this is its `BackendState` text (untrusted).
    Backend(&'a str),
}

impl fmt::Debug for ProbeOutcome<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotConfigured => "NotConfigured",
            Self::SocketMissing => "SocketMissing",
            Self::Refused => "Refused",
            Self::TimedOut => "TimedOut",
            Self::Oversize => "Oversize",
            Self::Malformed => "Malformed",
            Self::Backend(_) => "Backend(..)",
        })
    }
}

/// The current remote-access state, fed by the adapter. Synchronous and cheap: it returns the
/// last known value and does no I/O. Generic, never `dyn` (ADR 0004).
pub trait RemoteStatus {
    /// The last known state.
    fn current(&self) -> RemoteState;
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::MemoryRemoteStatus;

/// In-memory fake, behind the `test-support` feature (and `cfg(test)`) like
/// `MemorySegmentFiles`: other crates' tests need it; production builds do not compile it.
#[cfg(any(test, feature = "test-support"))]
mod fake {
    use std::sync::{Arc, Mutex, PoisonError};

    use super::{RemoteState, RemoteStatus};

    /// A settable [`RemoteStatus`]. Clones share the state, so a test keeps one handle to
    /// change it while the code under test holds another.
    #[derive(Debug, Clone)]
    pub struct MemoryRemoteStatus {
        state: Arc<Mutex<RemoteState>>,
    }

    impl MemoryRemoteStatus {
        /// A fake reporting `state`.
        #[must_use]
        pub fn new(state: RemoteState) -> Self {
            Self {
                state: Arc::new(Mutex::new(state)),
            }
        }

        /// Changes the reported state.
        pub fn set(&self, state: RemoteState) {
            *self.state.lock().unwrap_or_else(PoisonError::into_inner) = state;
        }
    }

    impl Default for MemoryRemoteStatus {
        /// Starts as `Unknown`, like a real adapter before its first probe.
        fn default() -> Self {
            Self::new(RemoteState::Unknown)
        }
    }

    impl RemoteStatus for MemoryRemoteStatus {
        fn current(&self) -> RemoteState {
            *self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }
}

#[cfg(test)]
mod tests;
