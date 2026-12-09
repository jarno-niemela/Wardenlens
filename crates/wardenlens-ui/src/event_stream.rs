//! The event socket's messages and the session rules for them (task #325; ADR 0007 section 9,
//! `crates/wardenlens-api/events-ws.schema.json`). Pure: the wasm side only hands each text frame to [`Session::on_text`]
//! and acts on the [`Step`] it returns, so every rule here is tested natively.
//!
//! What the socket promises, and what this module does with it:
//!
//! * Each frame is one JSON object with `"v": 1` and a `"type"`. A frame of another version, an unknown type, a known type
//!   with a field missing or of the wrong kind, a frame that is not an object, and a frame over [`MAX_TEXT`] bytes are all
//!   `Message::Ignored`: the schema tells clients to ignore what they do not know, and a half-read message is worse than
//!   none.
//! * After `hello` (or `resync`) the server sends the open events as `snapshot` parts, `more` true on all but the last. The
//!   parts are held until the last arrives ([`MAX_SNAPSHOT_EVENTS`] at most), then handed over as one step. Event messages
//!   with a `seq` not above the snapshot's are already in it and are dropped, as are repeats and older ones.
//! * Closed events are never replayed. A `resync`, or a connection that follows an earlier synced one, sets a flag so that
//!   the next snapshot's step tells the page to list again (the events listing with `from`, see `recent::Query::requery`).
//!   The first connection does not: the page has just listed.
//! * `camera_health` and `storage_alert` belong to other parts of the UI and are ignored here.

use serde::Deserialize;

use crate::api::types::EventDto;

/// The longest text frame read, bytes. The server sends at most 4 KiB (ADR 0007 section 9); a frame past this is ignored
/// before it is parsed.
pub const MAX_TEXT: usize = 8 * 1024;
/// The most open events a snapshot is allowed to hand over; the rest are dropped.
pub const MAX_SNAPSHOT_EVENTS: usize = 500;
/// The longest wait before reconnecting, milliseconds. It is no shorter than the server's `Retry-After: 5` on a refused
/// upgrade (ADR 0007 section 9: `429` over the per-principal cap, `503` over the global cap or a slow credential lookup).
pub const RECONNECT_MAX_MS: u32 = 30_000;
const RECONNECT_FIRST_MS: u32 = 1_000;
/// How long a connection must stay up after its snapshot before it counts as healthy and the failure count starts over,
/// milliseconds. A snapshot alone proves nothing: a server or proxy that sends `hello` and a snapshot and then closes would
/// otherwise reset the backoff every time and drive a reconnect (and a requery of the whole filter window) once a second.
pub const STABLE_MS: i64 = 10_000;

/// One frame, as far as the Recent page cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Message {
    /// The first frame of a connection (its `epoch` is required on the wire and not used).
    Hello,
    /// The socket fell behind: replace the view with the snapshot that follows.
    Resync,
    /// A part of the open events.
    Snapshot {
        /// The sequence number of the last transition the snapshot reflects.
        seq: u64,
        /// The events in this part.
        events: Vec<EventDto>,
        /// More parts follow.
        more: bool,
    },
    /// One change to an event, carrying the whole event after it (opened, updated and closed read alike).
    Event {
        /// Its sequence number.
        seq: u64,
        /// The event after the change.
        event: EventDto,
    },
    /// Anything else.
    Ignored,
}

/// Reads one text frame.
pub(crate) fn parse(text: &str) -> Message {
    if text.len() > MAX_TEXT {
        return Message::Ignored;
    }
    read(text).unwrap_or(Message::Ignored)
}

/// A frame as the wire spells it: one parse, tagged by `type`. A type this page does not know is [`Wire::Other`]. Fields the
/// page does not use (`server_time`, `epoch`'s value) are read only as far as their kind is checked, and unknown fields are
/// skipped.
#[derive(Deserialize)]
#[serde(tag = "type")]
enum Wire {
    #[serde(rename = "hello")]
    Hello {
        v: u64,
        #[serde(rename = "epoch")]
        _epoch: String,
    },
    #[serde(rename = "resync")]
    Resync { v: u64 },
    #[serde(rename = "snapshot")]
    Snapshot {
        v: u64,
        seq: u64,
        events: Vec<EventDto>,
        more: bool,
    },
    #[serde(rename = "event")]
    Event {
        v: u64,
        seq: u64,
        #[serde(rename = "change")]
        _change: Change,
        event: EventDto,
    },
    #[serde(other)]
    Other,
}

/// The changes an event message names; any other is a message this page does not read.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Change {
    Opened,
    Updated,
    Closed,
}

fn read(text: &str) -> Option<Message> {
    let (v, message) = match serde_json::from_str::<Wire>(text).ok()? {
        Wire::Hello { v, .. } => (v, Message::Hello),
        Wire::Resync { v } => (v, Message::Resync),
        Wire::Snapshot {
            v,
            seq,
            events,
            more,
        } => (v, Message::Snapshot { seq, events, more }),
        Wire::Event { v, seq, event, .. } => (v, Message::Event { seq, event }),
        Wire::Other => return None,
    };
    (v == 1).then_some(message)
}

/// What the page does after a frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Nothing.
    Nothing,
    /// The snapshot is complete: these events are open now.
    Snapshot {
        /// Every open event of the snapshot, all parts together.
        open: Vec<EventDto>,
        /// List again from the newest card, because the socket may have missed closed events.
        requery: bool,
    },
    /// One live event to show.
    Event(EventDto),
}

/// The state of the socket across connections.
#[derive(Debug, Clone, Default)]
pub struct Session {
    seq: u64,
    synced: bool,
    ever_synced: bool,
    needs_requery: bool,
    parts: Vec<EventDto>,
}

impl Session {
    /// A session that has seen nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// The sequence number of the last transition applied.
    #[cfg(test)]
    pub const fn seq(&self) -> u64 {
        self.seq
    }

    /// Whether a snapshot has completed on this connection, so event messages may be applied.
    #[cfg(test)]
    pub const fn synced(&self) -> bool {
        self.synced
    }

    /// A new connection is being opened: nothing is applied until its snapshot completes, and if an earlier connection had
    /// synced, that snapshot asks for a requery.
    pub fn on_connect(&mut self) {
        self.begin();
        if self.ever_synced {
            self.needs_requery = true;
        }
    }

    fn begin(&mut self) {
        self.synced = false;
        self.seq = 0;
        self.parts.clear();
    }

    /// Handles one text frame.
    pub fn on_text(&mut self, text: &str) -> Step {
        match parse(text) {
            Message::Hello => {
                self.begin();
                Step::Nothing
            }
            Message::Resync => {
                self.begin();
                self.needs_requery = true;
                Step::Nothing
            }
            Message::Snapshot { seq, events, more } => self.on_snapshot(seq, events, more),
            Message::Event { seq, event } => {
                if !self.synced || seq <= self.seq {
                    return Step::Nothing;
                }
                self.seq = seq;
                Step::Event(event)
            }
            Message::Ignored => Step::Nothing,
        }
    }

    fn on_snapshot(&mut self, seq: u64, events: Vec<EventDto>, more: bool) -> Step {
        let room = MAX_SNAPSHOT_EVENTS.saturating_sub(self.parts.len());
        self.parts.extend(events.into_iter().take(room));
        if more {
            return Step::Nothing;
        }
        self.seq = seq;
        self.synced = true;
        self.ever_synced = true;
        Step::Snapshot {
            open: std::mem::take(&mut self.parts),
            requery: std::mem::take(&mut self.needs_requery),
        }
    }
}

/// How long to wait before reconnect attempt number `failures` (0 for the first), milliseconds: the step is one second,
/// doubling, at most [`RECONNECT_MAX_MS`]. `jitter` is a number of thousandths (0 to 1000, larger is clamped) that scales
/// the delay between half the step and the whole of it, so pages that were cut off together do not return together. The
/// caller draws it (the page uses `Math.random`); it is a parameter so the bounds are testable.
///
/// A browser WebSocket cannot read the HTTP status of a refused upgrade: for a `429` or `503` (with `Retry-After: 5`) it sees
/// an error and a close with 1006. So the server's backoff is honoured by treating a refused upgrade as a failure that grows
/// this delay, up to a cap longer than the server's 5 seconds. No status probe is made.
///
/// Requery rate: every reconnect that follows a synced one lists the filter window again, and a reconnect never comes sooner
/// than this delay after the close that caused it, which is at least half of the first step (500 ms). So the requery rate is
/// at most one per backoff delay, and [`Backoff`] keeps that delay growing for a server that closes right after its snapshot.
pub fn reconnect_delay_ms(failures: u32, jitter: u32) -> u32 {
    let step = RECONNECT_FIRST_MS
        .checked_shl(failures.min(16))
        .unwrap_or(RECONNECT_MAX_MS)
        .min(RECONNECT_MAX_MS);
    let half = step / 2;
    half.saturating_add(half.saturating_mul(jitter.min(1000)) / 1000)
}

/// What a closed socket asks of the page, from the close code and whether the connection had synced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Reconnect after a backoff. `forgive` says the connection may count as healthy (the failure count starts over) if it
    /// stayed up for [`STABLE_MS`] after its snapshot.
    Retry {
        /// See above.
        forgive: bool,
    },
    /// The principal is gone (`4401`, a definite revoke, ADR 0007 section 9): stop, and show the signed-out state.
    SignedOut,
}

/// The action for a socket that closed with `code` (`1006` when the browser saw no close frame, as on a refused upgrade).
///
/// * `4401`: signed out; reconnecting would only repeat the refusal.
/// * `1011`: "server busy, retrying" (the re-validation failed three periods running): reconnect with backoff, never login.
/// * `1013`: the server asks for a later retry; `1008`: the server refused something the client sent (the client sends
///   nothing in v1, so it is a bug or a proxy). Both reconnect with backoff and are never forgiven, so the delay keeps growing.
/// * `1001` (shutdown) and everything else: reconnect with backoff.
pub const fn close_action(code: u16, synced: bool) -> CloseAction {
    match code {
        4401 => CloseAction::SignedOut,
        1008 | 1011 | 1013 => CloseAction::Retry { forgive: false },
        _ => CloseAction::Retry { forgive: synced },
    }
}

/// What the page is told about its event link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkState {
    /// Not synced: connecting, or waiting to reconnect.
    Connecting,
    /// A snapshot has arrived on the open connection.
    Live,
    /// Closed with `4401`: the link has stopped and will not reconnect. The page shows that the user must sign in again.
    SignedOut,
}

/// The reconnect failure count, and the rule that resets it. Pure: the caller passes the time and the jitter.
#[derive(Debug, Clone, Default)]
pub struct Backoff {
    failures: u32,
    /// When the open connection first synced.
    synced_at: Option<i64>,
}

impl Backoff {
    /// A backoff at its first step.
    pub fn new() -> Self {
        Self::default()
    }

    /// A connection is being opened.
    pub fn on_connect(&mut self) {
        self.synced_at = None;
    }

    /// A snapshot completed at `now_ms`. Only the first on a connection counts: a `resync` does not restart the clock.
    pub fn on_snapshot(&mut self, now_ms: i64) {
        self.synced_at.get_or_insert(now_ms);
    }

    /// The connection closed at `now_ms`: the delay before the next attempt, milliseconds. The failure count starts over first
    /// if `forgive` (see [`CloseAction`]) and the connection stayed up at least [`STABLE_MS`] after its snapshot; a clock that
    /// went backwards is not stability.
    pub fn on_close(&mut self, forgive: bool, now_ms: i64, jitter: u32) -> u32 {
        let stable = self
            .synced_at
            .is_some_and(|at| now_ms.saturating_sub(at) >= STABLE_MS);
        if forgive && stable {
            self.failures = 0;
        }
        self.synced_at = None;
        let delay = reconnect_delay_ms(self.failures, jitter);
        self.failures = self.failures.saturating_add(1);
        delay
    }
}

#[cfg(test)]
#[path = "event_stream_tests.rs"]
mod tests;
