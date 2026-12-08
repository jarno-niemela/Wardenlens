//! The event socket's messages and the session rules for them (task #325; ADR 0007 section 9,
//! `crates/wardenlens-api/events-ws.schema.json`). Pure: the wasm side only hands each text frame to [`Session::on_text`]
//! and acts on the [`Step`] it returns, so every rule here is tested natively.
//!
//! What the socket promises, and what this module does with it:
//!
//! * Each frame is one JSON object with `"v": 1` and a `"type"`. A frame of another version, an unknown type, a known type
//!   with a field missing or of the wrong kind, a frame that is not an object, and a frame over [`MAX_TEXT`] bytes are all
//!   [`Message::Ignored`]: the schema tells clients to ignore what they do not know, and a half-read message is worse than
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
/// The longest wait before reconnecting, milliseconds.
pub const RECONNECT_MAX_MS: u32 = 30_000;
const RECONNECT_FIRST_MS: u32 = 1_000;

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

/// How long to wait before reconnect attempt number `failures` (0 for the first), milliseconds: one second, doubling, at
/// most [`RECONNECT_MAX_MS`].
pub fn reconnect_delay_ms(failures: u32) -> u32 {
    (RECONNECT_FIRST_MS << failures.min(5)).min(RECONNECT_MAX_MS)
}

#[cfg(test)]
#[path = "event_stream_tests.rs"]
mod tests;
