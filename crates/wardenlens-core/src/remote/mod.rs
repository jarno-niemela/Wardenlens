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

/// The default tailscaled socket path (ADR 0015 section 4 point 3 and section 6). The one value
/// the adapters (#379, #380) use to decide `ProbeOutcome::SocketMissingAtDefault`. Compare
/// canonical forms of both paths, not strings: `/var/run` is often a symlink to `/run`. Core
/// does no I/O, so it only owns the value; the canonicalisation is the adapter's.
pub const DEFAULT_TAILSCALED_SOCKET: &str = "/var/run/tailscale/tailscaled.sock";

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
    /// Anything else: another string, an over-long or malformed body, an empty string, or
    /// another probe I/O or HTTP failure (`ProbeOutcome::Failed`: EACCES, a non-200 reply, a
    /// reset mid-body).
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
        ProbeKind::from_backend_state(raw).state()
    }

    /// The one mapping from a probe outcome to a state: classify once, then derive.
    #[must_use]
    pub fn from_probe(outcome: ProbeOutcome<'_>) -> Self {
        ProbeKind::from_probe(outcome).state()
    }
}

/// An owned, text-free classification of what the probe observed (ADR 0015 section 4 point 3,
/// section 11). It keeps the distinctions [`RemoteState`] merges into `Down` or `Unknown`, so
/// doctor and `serve` decide severity from it without matching `BackendState` text a second
/// time (SEC-10). Built once by [`ProbeKind::from_probe`]; it holds no input text, so its
/// derived `Debug` shows variant names only (TYPE-1).
///
/// # What the compiler enforces, and what only review does (#727)
///
/// The lowering kinds, [`ProbeKind::Stopped`] and [`ProbeKind::SocketMissingAtDefault`], carry
/// no field: a missing socket at the default path is its own unit variant, not a `bool` that a
/// `{ default_path, .. }` pattern could bind by `&mut` and flip (enum-variant fields are always
/// public, so a flag would have been reachable). Every variant is `#[non_exhaustive]`.
///
/// - **Enforced.** Outside this crate no variant can be constructed (`Kind`, `Kind {}`, struct
///   update), and no field exists to rewrite. The doc-tests below pin every variant.
/// - **Not enforced.** Outside this crate a kind can still be *matched* with a `Kind { .. }`
///   pattern, and [`ProbeKind::from_backend_state`] is public, so `from_backend_state("Stopped")`
///   gives `Stopped`: that is the text pass-list working, not a forgery. A crate may therefore
///   decide severity from such a `match` and skip [`lowers_userspace_hazard`]. "Severity only
///   through `lowers_userspace_hazard` and `state()`" is a review rule for #379 and #380, not a
///   compiler guarantee.
///
/// A positive control with the same `use` line compiles, so each `compile_fail` below differs from
/// it only in its construction line (on the pinned stable rustdoc a `compile_fail` passes on any
/// error and ignores the error code):
///
/// ```
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let mut kind = ProbeKind::from_probe(ProbeOutcome::SocketMissing);
/// assert!(matches!(kind, ProbeKind::SocketMissing { .. }));
/// if let ProbeKind::SocketMissing { .. } = &mut kind {}
/// assert!(matches!(
///     ProbeKind::from_probe(ProbeOutcome::SocketMissingAtDefault),
///     ProbeKind::SocketMissingAtDefault { .. }
/// ));
/// ```
///
/// No field to reach:
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let mut kind = ProbeKind::from_probe(ProbeOutcome::SocketMissing);
/// if let ProbeKind::SocketMissing { default_path, .. } = &mut kind {
///     *default_path = true;
/// }
/// ```
///
/// No construction, one line per variant:
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::NotConfigured;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::SocketMissing;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::SocketMissingAtDefault;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Refused;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::TimedOut;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Oversize;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Malformed;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Failed;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Running;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::LoginRequired;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Stopped;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Other;
/// ```
///
/// ```compile_fail
/// use wardenlens_core::remote::{ProbeKind, ProbeOutcome};
/// let _ = ProbeKind::Stopped {};
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProbeKind {
    /// `remote.access = "none"`; the socket was never opened.
    #[non_exhaustive]
    NotConfigured,
    /// The socket does not exist, and it was not the default path (or that is unknown). Never
    /// lowers the hazard severity.
    #[non_exhaustive]
    SocketMissing,
    /// The socket does not exist at the default path (a lowering kind).
    #[non_exhaustive]
    SocketMissingAtDefault,
    /// The connection was refused.
    #[non_exhaustive]
    Refused,
    /// The request timed out.
    #[non_exhaustive]
    TimedOut,
    /// The body was over the cap and was not parsed.
    #[non_exhaustive]
    Oversize,
    /// The body was not the expected shape.
    #[non_exhaustive]
    Malformed,
    /// Another I/O or HTTP failure (EACCES, a non-200 reply, a reset mid-body).
    #[non_exhaustive]
    Failed,
    /// `BackendState` was exactly `Running`.
    #[non_exhaustive]
    Running,
    /// `BackendState` was exactly `NeedsLogin` or `NeedsMachineAuth`.
    #[non_exhaustive]
    LoginRequired,
    /// `BackendState` was exactly `Stopped`.
    #[non_exhaustive]
    Stopped,
    /// Any other `BackendState` text (not kept).
    #[non_exhaustive]
    Other,
}

impl ProbeKind {
    /// Classifies tailscaled's `BackendState` text: the one pass-list (SEC-10). Exact and
    /// case-sensitive; over-long or unlisted text is `Other`. The text is not kept or echoed.
    #[must_use]
    pub fn from_backend_state(raw: &str) -> Self {
        let Some(text) = bound_backend_state(raw) else {
            return Self::Other;
        };
        match text {
            RUNNING => Self::Running,
            NEEDS_LOGIN | NEEDS_MACHINE_AUTH => Self::LoginRequired,
            STOPPED => Self::Stopped,
            _ => Self::Other,
        }
    }

    /// Builds the classification from a probe outcome. The borrowed `Backend` text ends here.
    #[must_use]
    pub fn from_probe(outcome: ProbeOutcome<'_>) -> Self {
        match outcome {
            ProbeOutcome::NotConfigured => Self::NotConfigured,
            ProbeOutcome::SocketMissing => Self::SocketMissing,
            ProbeOutcome::SocketMissingAtDefault => Self::SocketMissingAtDefault,
            ProbeOutcome::Refused => Self::Refused,
            ProbeOutcome::TimedOut => Self::TimedOut,
            ProbeOutcome::Oversize => Self::Oversize,
            ProbeOutcome::Malformed => Self::Malformed,
            ProbeOutcome::Failed => Self::Failed,
            ProbeOutcome::Backend(raw) => Self::from_backend_state(raw),
        }
    }

    /// The health-body state derived from this classification (ADR 0015 section 10).
    #[must_use]
    pub const fn state(self) -> RemoteState {
        match self {
            Self::NotConfigured => RemoteState::NotConfigured,
            Self::Running => RemoteState::Up,
            Self::LoginRequired => RemoteState::LoginRequired,
            Self::Stopped
            | Self::SocketMissing
            | Self::SocketMissingAtDefault
            | Self::Refused
            | Self::TimedOut => RemoteState::Down,
            Self::Oversize | Self::Malformed | Self::Failed | Self::Other => RemoteState::Unknown,
        }
    }
}

/// Whether the userspace-hazard severity may be lowered (ADR 0015 section 11): only for
/// `Stopped` or a socket missing at the default path. Never for refused, a timeout, a wrong
/// path, a failure or any other kind. The match is exhaustive on purpose: a new variant must
/// be decided here.
#[must_use]
pub const fn lowers_userspace_hazard(kind: ProbeKind) -> bool {
    match kind {
        ProbeKind::Stopped | ProbeKind::SocketMissingAtDefault => true,
        ProbeKind::SocketMissing
        | ProbeKind::NotConfigured
        | ProbeKind::Refused
        | ProbeKind::TimedOut
        | ProbeKind::Oversize
        | ProbeKind::Malformed
        | ProbeKind::Failed
        | ProbeKind::Running
        | ProbeKind::LoginRequired
        | ProbeKind::Other => false,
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

/// What the tailscaled probe observed, for [`ProbeKind::from_probe`] and
/// [`RemoteState::from_probe`]. The adapter builds it; it does no mapping of its own. `Debug`
/// never prints the `Backend` text.
#[derive(Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProbeOutcome<'a> {
    /// `remote.access = "none"`: the socket is never opened.
    NotConfigured,
    /// The socket does not exist, and it was not the default path (or that is unknown). Never
    /// lowers the hazard severity.
    SocketMissing,
    /// The socket does not exist at the default path.
    SocketMissingAtDefault,
    /// The connection was refused.
    Refused,
    /// The request timed out.
    TimedOut,
    /// The body was over the cap and was not parsed.
    Oversize,
    /// The body was not the expected shape.
    Malformed,
    /// Another I/O or HTTP failure (EACCES, a non-200 reply, a reset mid-body).
    Failed,
    /// The body parsed; this is its `BackendState` text (untrusted).
    Backend(&'a str),
}

impl fmt::Debug for ProbeOutcome<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotConfigured => "NotConfigured",
            Self::SocketMissing => "SocketMissing",
            Self::SocketMissingAtDefault => "SocketMissingAtDefault",
            Self::Refused => "Refused",
            Self::TimedOut => "TimedOut",
            Self::Oversize => "Oversize",
            Self::Malformed => "Malformed",
            Self::Failed => "Failed",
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
