//! One event socket for all tabs of a browser, the pure part (task #626; ADR 0007 section 9, "One event socket for all tabs",
//! rules S1 to S14). The wasm side (`shared_socket`) only moves strings between the lock, the `BroadcastChannel`, the real
//! `WebSocket` and the page, and asks these types what to do, so every rule here is tested natively.
//!
//! * [`session_tag`] and [`group_name`] name the group: tabs share only with tabs that hold the same session token.
//! * [`Envelope`] is the channel's framing: one JSON object per message, with a version, a kind and the group's tag. Anything
//!   else (another version, an unknown kind, a field of the wrong kind, an oversized message, another group's tag) is dropped.
//! * [`Relay`] is the leader's model of its connection: it frames what the socket sends, answers a joiner with the replay that
//!   gives it a consistent start, and makes the beat and answers a `ping` with one (S13).
//! * [`Gate`] is the follower's side: it binds only to the leader whose `ack` is addressed to it, hands its page nothing before
//!   a `hello`, ignores other leaders and followers, hands over one close, and says when it heard its leader (S13).
//! * [`Election`] is the role of one tab's connection (leader, follower, own socket) and what each event asks of the glue,
//!   including the silence check of an acked follower (a `ping` first, S13) and the leader's step-down on a freeze.
//! * [`Parking`] keeps the lock of a dropped leader for the next connection of the same tab (S14).

mod election;
mod envelope;
mod gate;
mod parking;
mod relay;

pub use election::{Act, Election, Mode};
pub use envelope::Envelope;
pub use gate::{Gate, Out};
pub use parking::Parking;
pub use relay::Relay;

use crate::event_stream::MAX_TEXT;

/// The longest channel message read, bytes: every allowed frame fits even if every character of it is escaped (a control
/// character is six bytes in JSON), plus the envelope's own fields.
pub const MAX_ENVELOPE: usize = 6 * MAX_TEXT + 256;
/// How long a follower waits for the leader's `ack` before it opens a socket of its own, milliseconds (S4).
pub const JOIN_TIMEOUT_MS: i32 = 3_000;
/// How long a follower waits after its queued lock request is granted before it hands its page the close
/// [`CLOSE_LEADER_GONE`], milliseconds: a leader that closed on a real code (`1011`, `4401`) sends that `close` first, and the
/// browser does not order the channel's message against the lock's release, so the explicit code gets this long to win (S8).
pub const LEADER_GONE_GRACE_MS: i32 = 200;
/// The close code a follower's page gets when its leader is gone without a `close` (S8): "going away".
pub const CLOSE_LEADER_GONE: u16 = 1001;
/// The most bytes of a snapshot part the replay sends (the server's own bound is 4 KiB, ADR 0007 section 9).
pub const REPLAY_PART_BYTES: usize = 4 * 1024;
/// How often a leader posts a beat, milliseconds (S13). A follower hears something at least this often from a live leader
/// that has events to send, and a beat every five seconds costs the channel one tiny message.
pub const BEAT_INTERVAL_MS: i32 = 5_000;
/// How long an acked follower tolerates hearing nothing from its leader before it asks, milliseconds (S13): four beats. A
/// hidden tab's timer may be late (browsers delay it to once a second, a page with no live connection to once a minute), so
/// the silence alone proves nothing; it only makes the follower post a `ping` (see [`PING_DEADLINE_MS`]).
pub const LEADER_SILENCE_MS: u64 = 20_000;
/// How long a follower waits for any message of its leader after its `ping`, milliseconds (S13), on its own clock. A live
/// leader answers from its message handler (timers are not involved, and a throttled tab still runs handlers) in a few
/// milliseconds, so the value only has to ride out a long task of the leader's page; it differs from [`JOIN_TIMEOUT_MS`] so
/// the two timers are told apart. A leader that is frozen or stuck costs its followers [`LEADER_SILENCE_MS`] plus this, plus up
/// to one beat interval for the check to run.
pub const PING_DEADLINE_MS: i32 = 4_000;
/// How long a leader that is dropped keeps the lock for the next connection of the same tab, milliseconds (S14): a page
/// that navigates drops its link and the next page opens its own at once; the follower tabs reconnect no sooner than the
/// backoff's first delay (500 ms), so the lock is free by then. This assumes on-time timers: only a leader dropped in a visible
/// tab parks (a hidden tab's timers run late, so it lets go at once).
pub const PARK_MS: i32 = 250;
/// The envelope's version.
const VERSION: u64 = 1;

/// FNV-1a (64 bit) of `token`, as 16 lower-case hex characters: an equality label for a group, not a secret (S10). A
/// different token is a different group; a collision would need two live sessions of one browser to hash alike.
pub fn session_tag(token: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in token.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The name of the lock and of the channel of a group.
pub fn group_name(tag: &str) -> String {
    format!("wardenlens.events.{tag}")
}

/// An instance id from two random 32-bit numbers: 16 lower-case hex characters.
pub fn new_id(high: u32, low: u32) -> String {
    format!("{high:08x}{low:08x}")
}

/// Whether `text` is an id or a tag: exactly 16 lower-case hex characters.
pub fn is_id(text: &str) -> bool {
    text.len() == 16 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// Host only: proptest does not build for wasm32 (see Cargo.toml).
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "event_share_tests.rs"]
mod tests;
