//! Live video ports, limits and the client classifier (ADR 0008 sections 1 and 4-8). Pure: no I/O.
//!
//! - `ports` (private, re-exported below): `LiveSource`, `LiveSubscription`, `SubSessionControl` and their data and error types.
//! - [`clip_limits`]: [`ClipLimits`], the caps of one clip (ADR 0008 section 10).
//! - [`limits`]: [`LiveLimits`], every default and bound, and the cap-sum invariant.
//! - [`classify`]: [`ClientClassifier`], the local-or-remote rule.

pub mod classify;
pub mod clip_limits;
pub mod limits;
mod ports;

#[cfg(test)]
mod ports_tests;

pub use classify::{
    ClassifierConfig, ClientClass, ClientClassifier, ForwardHeaders, IpNet, MAX_FORWARDED_ENTRIES,
    NetNotes, NetParseError,
};
pub use clip_limits::ClipLimits;
pub use limits::{LimitsError, LiveLimits, LiveLimitsInput, MAX_CAP_SUM, check_cap_sum};
pub use ports::{
    LiveEndReason, LiveError, LiveFragment, LiveInit, LiveItem, LiveSource, LiveSubscription, Mode,
    Stream, SubSessionControl, SubSessionError,
};
