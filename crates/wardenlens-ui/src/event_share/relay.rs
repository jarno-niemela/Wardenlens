//! The leader's model of its connection (S5): what a joiner needs to start where the leader is.

use std::collections::BTreeMap;

use super::REPLAY_PART_BYTES;
use super::envelope::Envelope;
use crate::api::types::EventDto;
use crate::event_stream::{MAX_SNAPSHOT_EVENTS, MAX_TEXT, Message, parse};

/// The most snapshot parts the leader keeps for a joiner while a snapshot is still arriving.
const MAX_STORED_PARTS: usize = MAX_SNAPSHOT_EVENTS;

/// The leader's model of its connection (S5): what a joiner needs to start where the leader is.
#[derive(Debug, Clone)]
pub struct Relay {
    lead: String,
    tag: String,
    /// The last `hello`, as received.
    hello: Option<String>,
    /// Whether a snapshot completed since the last `hello` or `resync`.
    synced: bool,
    /// The snapshot parts received so far, as received, while not synced.
    parts: Vec<String>,
    /// The events of those parts, kept as `Session` keeps them.
    staged: Vec<EventDto>,
    open: BTreeMap<u64, EventDto>,
    seq: u64,
}

impl Relay {
    /// A model of a connection that has seen nothing, for the leader `lead` of the group `tag`.
    pub fn new(lead: &str, tag: &str) -> Self {
        Self {
            lead: lead.to_owned(),
            tag: tag.to_owned(),
            hello: None,
            synced: false,
            parts: Vec::new(),
            staged: Vec::new(),
            open: BTreeMap::new(),
            seq: 0,
        }
    }

    fn restart(&mut self) {
        self.synced = false;
        self.parts.clear();
        self.staged.clear();
        self.open.clear();
        self.seq = 0;
    }

    /// The socket got `text`: the message to broadcast, or `None` when the frame is over the limit (the page ignores it too).
    pub fn on_frame(&mut self, text: &str) -> Option<String> {
        if text.len() > MAX_TEXT {
            return None;
        }
        match parse(text) {
            Message::Hello => {
                self.restart();
                self.hello = Some(text.to_owned());
            }
            Message::Resync => self.restart(),
            Message::Snapshot { seq, events, more } if self.hello.is_some() => {
                let room = MAX_SNAPSHOT_EVENTS.saturating_sub(self.staged.len());
                let before = self.staged.len();
                self.staged.extend(events.into_iter().take(room));
                if more {
                    // A part is kept for a joiner only when the page took events from it (a part with none, or one that
                    // arrives with the cap reached, adds nothing to replay, and counting it would let empty parts crowd out a
                    // later part with events), and at most `MAX_STORED_PARTS` of them, so a snapshot that never ends cannot
                    // grow this without bound; the joiner's session cuts the open set at the same cap as the leader's.
                    if self.staged.len() > before && self.parts.len() < MAX_STORED_PARTS {
                        self.parts.push(text.to_owned());
                    }
                } else {
                    self.open = std::mem::take(&mut self.staged)
                        .into_iter()
                        .map(|e| (e.id, e))
                        .collect();
                    self.parts.clear();
                    self.seq = seq;
                    self.synced = true;
                }
            }
            Message::Event { seq, event } if self.synced && seq > self.seq => {
                self.seq = seq;
                if event.ended_at.is_none() {
                    // At the cap a new open event is left out of this model (a page keeps at most this many, too). A follower
                    // that was already listening still applies it, so a joiner after that point can lack it until the next
                    // snapshot: the same bounded loss a page has after the cap, and not worth an unbounded set (S5).
                    if self.open.len() < MAX_SNAPSHOT_EVENTS || self.open.contains_key(&event.id) {
                        self.open.insert(event.id, event);
                    }
                } else {
                    self.open.remove(&event.id);
                }
            }
            Message::Snapshot { .. } | Message::Event { .. } | Message::Ignored => {}
        }
        Some(
            Envelope::Frame {
                lead: self.lead.clone(),
                to: None,
                text: text.to_owned(),
            }
            .encode(&self.tag),
        )
    }

    /// The leader's sign of life: the message to broadcast every [`BEAT_INTERVAL_MS`](super::BEAT_INTERVAL_MS) (S13).
    pub fn on_beat(&self) -> String {
        Envelope::Beat {
            lead: self.lead.clone(),
        }
        .encode(&self.tag)
    }

    /// The close of the socket: the message to broadcast.
    pub fn on_close(&self, code: u16) -> String {
        Envelope::Close {
            lead: self.lead.clone(),
            code,
        }
        .encode(&self.tag)
    }

    /// One message of the group's channel, as the leader's handler sees it: the messages to post in answer (S3, S13). A `join`
    /// gets its `ack` and the replay, a `ping` gets a `beat` at once (it must not wait for the leader's timer), and everything
    /// else (another kind, a message of another group, a malformed one) gets nothing.
    pub fn on_channel_message(&self, raw: &str) -> Vec<String> {
        match Envelope::decode(raw, &self.tag) {
            Some(Envelope::Join { from }) => self.on_join(&from),
            Some(Envelope::Ping { .. }) => vec![self.on_beat()],
            _ => Vec::new(),
        }
    }

    /// A follower `from` joins: its `ack`, then the replay, each as a message addressed to it, in order.
    pub fn on_join(&self, from: &str) -> Vec<String> {
        let to = |text: String| {
            Envelope::Frame {
                lead: self.lead.clone(),
                to: Some(from.to_owned()),
                text,
            }
            .encode(&self.tag)
        };
        let mut out = vec![
            Envelope::Ack {
                lead: self.lead.clone(),
                to: from.to_owned(),
            }
            .encode(&self.tag),
        ];
        let Some(hello) = &self.hello else {
            return out;
        };
        out.push(to(hello.clone()));
        if self.synced {
            out.extend(self.snapshot_parts().into_iter().map(to));
        } else {
            out.extend(self.parts.iter().cloned().map(to));
        }
        out
    }

    /// One `snapshot` frame of the replay.
    fn snapshot_frame(seq: u64, events: &[String], more: bool) -> String {
        format!(
            r#"{{"v":1,"type":"snapshot","seq":{seq},"events":[{}],"more":{more}}}"#,
            events.join(",")
        )
    }

    /// The open set as `snapshot` messages of at most [`REPLAY_PART_BYTES`] (a single event bigger than that gets a frame of
    /// its own, up to [`MAX_TEXT`], the page's limit), `more` on all but the last; one empty part when nothing is open. An
    /// event whose frame would be over [`MAX_TEXT`] is left out (the page would ignore such a frame). Sizes are exact: the
    /// frame's fixed part is measured with this replay's `seq` (and `more: false`, the longer spelling), so an event that fits
    /// a frame is never dropped for a margin.
    fn snapshot_parts(&self) -> Vec<String> {
        let fixed = Self::snapshot_frame(self.seq, &[], false).len();
        let mut groups: Vec<Vec<String>> = vec![Vec::new()];
        // The length of the events of the last group, joined: their lengths and one comma between each two.
        let mut joined = 0usize;
        for event in self.open.values() {
            let Ok(text) = serde_json::to_string(event) else {
                continue;
            };
            if fixed.saturating_add(text.len()) > MAX_TEXT {
                continue;
            }
            let grown = joined.saturating_add(1).saturating_add(text.len());
            let full = fixed.saturating_add(grown) > REPLAY_PART_BYTES;
            if full && groups.last().is_some_and(|g| !g.is_empty()) {
                groups.push(Vec::new());
                joined = 0;
            }
            joined = match groups.last() {
                Some(g) if !g.is_empty() => joined.saturating_add(1).saturating_add(text.len()),
                _ => text.len(),
            };
            if let Some(group) = groups.last_mut() {
                group.push(text);
            }
        }
        let last = groups.len().saturating_sub(1);
        groups
            .into_iter()
            .enumerate()
            .map(|(i, events)| Self::snapshot_frame(self.seq, &events, i < last))
            .collect()
    }
}
