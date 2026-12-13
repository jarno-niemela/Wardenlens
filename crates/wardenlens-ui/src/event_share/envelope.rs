//! The channel's framing (S3): one JSON object per message, with a version, a kind and the group's tag.

use serde::Deserialize;
use serde_json::{Value, json};

use super::{MAX_ENVELOPE, VERSION, is_id};
use crate::event_stream::MAX_TEXT;

/// One message on the group's channel (S3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Envelope {
    /// A follower asks the leader for a consistent start.
    Join {
        /// The follower's id.
        from: String,
    },
    /// The leader answers a join: it exists and will send the replay.
    Ack {
        /// The leader's id.
        lead: String,
        /// The follower it answers.
        to: String,
    },
    /// One text frame of the server, byte for byte (the live ones to everybody, the replay to one follower).
    Frame {
        /// The leader's id.
        lead: String,
        /// The follower it is for; `None` for all.
        to: Option<String>,
        /// The frame.
        text: String,
    },
    /// The leader is alive (S13): it sends one every [`BEAT_INTERVAL_MS`](super::BEAT_INTERVAL_MS), so a follower can tell a
    /// leader that is frozen or stuck from one that only has nothing to say.
    Beat {
        /// The leader's id.
        lead: String,
    },
    /// A follower that has heard nothing from its leader for a while asks whether it is alive (S13): the leader answers with a
    /// `beat` straight from its message handler, which a hidden tab's throttled timers do not delay.
    Ping {
        /// The follower's id.
        from: String,
    },
    /// The leader's socket closed with `code`.
    Close {
        /// The leader's id.
        lead: String,
        /// The close code, 1000 to 4999.
        code: u16,
    },
}

/// A message as the channel spells it. One parse; the fields a kind does not use are not read.
#[derive(Deserialize)]
struct Raw {
    v: u64,
    k: String,
    s: String,
    from: Option<String>,
    lead: Option<String>,
    to: Option<String>,
    text: Option<String>,
    code: Option<u64>,
}

impl Envelope {
    /// The message as text, for the group `tag`.
    pub fn encode(&self, tag: &str) -> String {
        let mut value = json!({ "v": VERSION, "s": tag });
        let (kind, fields): (&str, Vec<(&str, Value)>) = match self {
            Self::Join { from } => ("join", vec![("from", json!(from))]),
            Self::Ack { lead, to } => ("ack", vec![("lead", json!(lead)), ("to", json!(to))]),
            Self::Frame { lead, to, text } => {
                let mut f = vec![("lead", json!(lead)), ("text", json!(text))];
                if let Some(to) = to {
                    f.push(("to", json!(to)));
                }
                ("frame", f)
            }
            Self::Beat { lead } => ("beat", vec![("lead", json!(lead))]),
            Self::Ping { from } => ("ping", vec![("from", json!(from))]),
            Self::Close { lead, code } => {
                ("close", vec![("lead", json!(lead)), ("code", json!(code))])
            }
        };
        if let Some(object) = value.as_object_mut() {
            object.insert("k".to_owned(), json!(kind));
            for (key, v) in fields {
                object.insert(key.to_owned(), v);
            }
        }
        value.to_string()
    }

    /// Reads one message of the group `tag`; `None` for everything that is not exactly one (S3).
    pub fn decode(raw: &str, tag: &str) -> Option<Self> {
        if raw.len() > MAX_ENVELOPE {
            return None;
        }
        let r: Raw = serde_json::from_str(raw).ok()?;
        if r.v != VERSION || r.s != tag {
            return None;
        }
        let id = |v: Option<String>| v.filter(|s| is_id(s));
        match r.k.as_str() {
            "join" => Some(Self::Join { from: id(r.from)? }),
            "ack" => Some(Self::Ack {
                lead: id(r.lead)?,
                to: id(r.to)?,
            }),
            "frame" => {
                let text = r.text.filter(|t| t.len() <= MAX_TEXT)?;
                let to = match r.to {
                    None => None,
                    Some(to) => Some(id(Some(to))?),
                };
                Some(Self::Frame {
                    lead: id(r.lead)?,
                    to,
                    text,
                })
            }
            "beat" => Some(Self::Beat { lead: id(r.lead)? }),
            "ping" => Some(Self::Ping { from: id(r.from)? }),
            "close" => {
                let code = u16::try_from(r.code?)
                    .ok()
                    .filter(|c| (1000..5000).contains(c))?;
                Some(Self::Close {
                    lead: id(r.lead)?,
                    code,
                })
            }
            _ => None,
        }
    }
}
