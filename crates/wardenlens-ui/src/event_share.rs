//! One event socket for all tabs of a browser, the pure part (task #626; ADR 0007 section 9, "One event socket for all tabs",
//! rules S1 to S12). The wasm side (`shared_socket`) only moves strings between the lock, the `BroadcastChannel`, the real
//! `WebSocket` and the page, and asks these types what to do, so every rule here is tested natively.
//!
//! * [`session_tag`] and [`group_name`] name the group: tabs share only with tabs that hold the same session token.
//! * [`Envelope`] is the channel's framing: one JSON object per message, with a version, a kind and the group's tag. Anything
//!   else (another version, an unknown kind, a field of the wrong kind, an oversized message, another group's tag) is dropped.
//! * [`Relay`] is the leader's model of its connection: it frames what the socket sends, and answers a joiner with the
//!   replay that gives it a consistent start.
//! * [`Gate`] is the follower's side: it hands its page nothing before a `hello`, ignores other leaders and followers, and
//!   hands over one close.
//! * [`Election`] is the role of one tab's connection (leader, follower, own socket) and what each event asks of the glue.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::types::EventDto;
use crate::event_stream::{MAX_SNAPSHOT_EVENTS, MAX_TEXT, Message, parse};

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
                self.staged.extend(events.into_iter().take(room));
                if more {
                    self.parts.push(text.to_owned());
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

    /// The close of the socket: the message to broadcast.
    pub fn on_close(&self, code: u16) -> String {
        Envelope::Close {
            lead: self.lead.clone(),
            code,
        }
        .encode(&self.tag)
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

    /// The open set as `snapshot` messages of at most [`REPLAY_PART_BYTES`], `more` on all but the last; one empty part when
    /// nothing is open. An event that alone does not fit a frame is left out (the page would ignore such a frame).
    fn snapshot_parts(&self) -> Vec<String> {
        let mut groups: Vec<Vec<String>> = vec![Vec::new()];
        let mut size = 0usize;
        for event in self.open.values() {
            let Ok(text) = serde_json::to_string(event) else {
                continue;
            };
            if text.len().saturating_add(96) > MAX_TEXT {
                continue;
            }
            let full = size.saturating_add(text.len()).saturating_add(96) > REPLAY_PART_BYTES;
            if full && groups.last().is_some_and(|g| !g.is_empty()) {
                groups.push(Vec::new());
                size = 0;
            }
            size = size.saturating_add(text.len()).saturating_add(1);
            if let Some(group) = groups.last_mut() {
                group.push(text);
            }
        }
        let last = groups.len().saturating_sub(1);
        groups
            .into_iter()
            .enumerate()
            .map(|(i, events)| {
                format!(
                    r#"{{"v":1,"type":"snapshot","seq":{},"events":[{}],"more":{}}}"#,
                    self.seq,
                    events.join(","),
                    i < last
                )
            })
            .collect()
    }
}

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
    acked: bool,
    streaming: bool,
    closed: bool,
}

impl Gate {
    /// A follower with the id `me` in the group `tag`.
    pub fn new(tag: &str, me: &str) -> Self {
        Self {
            tag: tag.to_owned(),
            me: me.to_owned(),
            lead: None,
            acked: false,
            streaming: false,
            closed: false,
        }
    }

    /// Whether the leader has answered the join.
    pub const fn acked(&self) -> bool {
        self.acked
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
            Envelope::Join { .. } => Vec::new(),
            Envelope::Ack { lead, to } => {
                if to == self.me && self.lead.is_none() {
                    self.lead = Some(lead);
                    self.acked = true;
                }
                Vec::new()
            }
            Envelope::Frame { lead, to, text } => self.on_frame(&lead, to.as_deref(), text),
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
            // A leader that has not acked is bound by what proves it has a connection to start from: a `hello`.
            None if Self::is_hello(&text) => self.lead = Some(lead.to_owned()),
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

    /// The queued request for the lock was granted: the leader is gone (S8). One close, unless one was handed over.
    pub fn on_lock_released(&mut self) -> Option<Out> {
        if self.closed {
            return None;
        }
        self.closed = true;
        Some(Out::Close(CLOSE_LEADER_GONE))
    }
}

/// The role of one connection of one tab (S1, S8, S11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The lock has been asked for and not answered.
    Electing,
    /// The tab holds the lock and owns the real socket.
    Leader,
    /// Another tab holds the lock; the tab listens on the channel.
    Following,
    /// The tab has its own socket, as before the amendment (S11).
    Direct,
    /// The connection is over (or the instance dropped).
    Ended,
}

/// What the glue does after an [`Election`] event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// Nothing.
    None,
    /// Open the real socket (leader).
    StartSocket,
    /// Open the channel, queue the lock request, send `join` and start the join timer (follower).
    Join,
    /// Open a socket of the tab's own and forget the channel and the queued request.
    OpenDirect,
    /// The leader is gone: hand the page the close [`CLOSE_LEADER_GONE`] and release the grant.
    LeaderGone,
    /// Close the channel and release the held lock (leader), telling the followers.
    ReleaseLock,
    /// Abort the lock request and close the channel.
    Abort,
}

/// The role of one connection and the events that change it. Pure; `shared_socket` drives it.
#[derive(Debug, Clone)]
pub struct Election {
    mode: Mode,
    acked: bool,
}

impl Election {
    /// A connection that starts. `apis` says the browser has Web Locks and `BroadcastChannel`; `token` that the page has a
    /// session token. Without either the tab opens its own socket (S11).
    pub const fn start(apis: bool, token: bool) -> (Self, Act) {
        if apis && token {
            (
                Self {
                    mode: Mode::Electing,
                    acked: false,
                },
                Act::None,
            )
        } else {
            (
                Self {
                    mode: Mode::Direct,
                    acked: false,
                },
                Act::OpenDirect,
            )
        }
    }

    /// An election in `mode`, for tests.
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub const fn in_mode(mode: Mode) -> Self {
        Self { mode, acked: false }
    }

    /// The role now.
    pub const fn mode(&self) -> Mode {
        self.mode
    }

    /// The `ifAvailable` lock request answered: `granted` or not.
    pub fn on_lock_answer(&mut self, granted: bool) -> Act {
        if self.mode != Mode::Electing {
            return Act::None;
        }
        if granted {
            self.mode = Mode::Leader;
            Act::StartSocket
        } else {
            self.mode = Mode::Following;
            Act::Join
        }
    }

    /// The lock request was rejected or threw: the tab has its own socket.
    pub fn on_lock_failed(&mut self) -> Act {
        if self.mode != Mode::Electing {
            return Act::None;
        }
        self.mode = Mode::Direct;
        Act::OpenDirect
    }

    /// The leader answered the join.
    pub fn on_ack(&mut self) {
        if self.mode == Mode::Following {
            self.acked = true;
        }
    }

    /// The join timer ran out.
    pub fn on_join_timeout(&mut self) -> Act {
        if self.mode == Mode::Following && !self.acked {
            self.mode = Mode::Direct;
            Act::OpenDirect
        } else {
            Act::None
        }
    }

    /// The queued lock request was granted: the leader's tab is gone. Only a follower cares.
    pub fn on_queued_grant(&mut self) -> Act {
        if self.mode == Mode::Following {
            self.mode = Mode::Ended;
            Act::LeaderGone
        } else {
            Act::None
        }
    }

    /// The leader's `close` reached the follower: the connection is over, nothing is held that matters.
    pub fn on_leader_close(&mut self) -> Act {
        if self.mode == Mode::Following {
            self.mode = Mode::Ended;
            Act::Abort
        } else {
            Act::None
        }
    }

    /// The real socket closed. Only a leader has one that matters here: it releases the lock.
    pub fn on_socket_closed(&mut self) -> Act {
        if self.mode == Mode::Leader {
            self.mode = Mode::Ended;
            Act::ReleaseLock
        } else {
            Act::None
        }
    }

    /// The instance is dropped: release what the role holds.
    pub fn on_drop(&mut self) -> Act {
        let act = match self.mode {
            Mode::Electing | Mode::Following => Act::Abort,
            Mode::Leader => Act::ReleaseLock,
            Mode::Direct | Mode::Ended => Act::None,
        };
        self.mode = Mode::Ended;
        act
    }
}

// Host only: proptest does not build for wasm32 (see Cargo.toml).
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "event_share_tests.rs"]
mod tests;
