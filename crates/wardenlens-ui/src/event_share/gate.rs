//! The follower's side of the channel (S6, S7).

use super::CLOSE_LEADER_GONE;
use super::envelope::Envelope;
use crate::event_stream::{Message, parse};

/// What a follower hands its page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    /// A text frame, as the server sent it.
    Text(String),
    /// The connection is over with this close code.
    Close(u16),
}

/// The follower's side of the channel (S6, S7).
#[derive(Debug, Clone)]
pub struct Gate {
    tag: String,
    me: String,
    lead: Option<String>,
    streaming: bool,
    closed: bool,
    /// Whether the last messages read included one from the bound leader (see [`Gate::take_heard`]).
    heard: bool,
}

impl Gate {
    /// A follower with the id `me` in the group `tag`.
    pub fn new(tag: &str, me: &str) -> Self {
        Self {
            tag: tag.to_owned(),
            me: me.to_owned(),
            lead: None,
            streaming: false,
            closed: false,
            heard: false,
        }
    }

    /// Whether the leader has answered the join: a leader is bound only by an `ack` addressed to this follower (S6).
    pub const fn acked(&self) -> bool {
        self.lead.is_some()
    }

    /// Whether a message of the bound leader (its `ack`, a frame, a beat) came since the last call: the follower's sign that
    /// the leader is alive (S13). Reads and clears the flag.
    pub fn take_heard(&mut self) -> bool {
        std::mem::take(&mut self.heard)
    }

    fn is_hello(text: &str) -> bool {
        parse(text) == Message::Hello
    }

    /// Reads one channel message and says what the page gets.
    pub fn on_message(&mut self, raw: &str) -> Vec<Out> {
        if self.closed {
            return Vec::new();
        }
        let Some(envelope) = Envelope::decode(raw, &self.tag) else {
            return Vec::new();
        };
        match envelope {
            Envelope::Join { .. } | Envelope::Ping { .. } => Vec::new(),
            Envelope::Ack { lead, to } => {
                if to == self.me && self.lead.is_none() {
                    self.lead = Some(lead);
                    self.heard = true;
                }
                Vec::new()
            }
            Envelope::Beat { lead } => {
                self.heard |= self.lead.as_deref() == Some(lead.as_str());
                Vec::new()
            }
            Envelope::Frame { lead, to, text } => {
                self.heard |= self.lead.as_deref() == Some(lead.as_str());
                self.on_frame(&lead, to.as_deref(), text)
            }
            Envelope::Close { lead, code } => {
                if self.lead.as_deref() != Some(lead.as_str()) {
                    return Vec::new();
                }
                self.closed = true;
                vec![Out::Close(code)]
            }
        }
    }

    fn on_frame(&mut self, lead: &str, to: Option<&str>, text: String) -> Vec<Out> {
        if to.is_some_and(|t| t != self.me) {
            return Vec::new();
        }
        match &self.lead {
            Some(bound) if bound != lead => return Vec::new(),
            Some(_) => {}
            // Only an `ack` addressed to this follower binds a leader (S6). A broadcast frame before it is the leader's live
            // stream from before it read the `join`: the replay that follows the `ack` carries everything it had, so
            // taking the frame as well would play it twice. (Per-sender order on a `BroadcastChannel`: ack, replay, live.)
            None => return Vec::new(),
        }
        if !self.streaming {
            if !Self::is_hello(&text) {
                return Vec::new();
            }
            self.streaming = true;
        }
        vec![Out::Text(text)]
    }

    /// The leader has been silent for too long (S13): the same one close as [`Gate::on_lock_released`].
    pub fn on_silence(&mut self) -> Option<Out> {
        self.on_lock_released()
    }

    /// The queued request for the lock was granted: the leader is gone (S8). One close, unless one was handed over.
    pub fn on_lock_released(&mut self) -> Option<Out> {
        if self.closed {
            return None;
        }
        self.closed = true;
        Some(Out::Close(CLOSE_LEADER_GONE))
    }
}
