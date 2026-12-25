//! What a source counts instead of failing.

use crate::parser::Stats;

/// What the source ignored or found odd since it was built, over all its connections. All
/// saturate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct DahuaCounters {
    /// Parts of the stream, heartbeats included.
    pub parts: u64,
    /// Parts without an event line; a heartbeat is one ([`Stats::malformed_parts`]).
    pub malformed_parts: u64,
    /// Parts whose `Content-Length` was wrong ([`Stats::length_mismatches`]).
    pub length_mismatches: u64,
    /// Events that are not a motion start or stop: another code, or another action (ADR 0007
    /// section 7).
    pub ignored_events: u64,
    /// Motion starts and stops of other channels.
    pub other_channel_events: u64,
    /// Signals dropped because the wall clock was outside 2000 to 2099.
    pub unstamped_signals: u64,
    /// Attempts whose latest login got neither a 200 nor a refusal and after which the next one
    /// waits [`UNCONFIRMED_LOGIN_WAIT`](crate::UNCONFIRMED_LOGIN_WAIT). Each may be a wrong password.
    pub slowed_logins: u64,
}

impl DahuaCounters {
    /// Adds what one push into the parser changed.
    pub(crate) fn add_parts(&mut self, before: Stats, after: Stats) {
        for (total, before, after) in [
            (&mut self.parts, before.parts, after.parts),
            (
                &mut self.malformed_parts,
                before.malformed_parts,
                after.malformed_parts,
            ),
            (
                &mut self.length_mismatches,
                before.length_mismatches,
                after.length_mismatches,
            ),
        ] {
            *total = total.saturating_add(after.saturating_sub(before));
        }
    }
}

pub(crate) fn add_one(counter: &mut u64) {
    *counter = counter.saturating_add(1);
}
