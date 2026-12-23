//! Message 33, the alarm event push (note 7.3).
//!
//! The parse looks elements up by name in any order, ignores and counts what it does not model,
//! and keeps unknown `status` and `AItype` tokens as [`StatusToken::Other`] and
//! [`AiToken::Other`] for the session layer to count. A `<body>` of 240 bytes per channel is
//! typical (note 10.2), so [`MAX_EVENTS`] events fit the post-login body cap.

use crate::body::{BodyError, parse_digits, parse_root};
use crate::xml::{Doc, trim_xml};

/// Most `AlarmEvent` elements read from one push. A recorder has at most 100 channels
/// (note 3.3); the rest are counted in [`AlarmEvents::skipped_events`].
pub const MAX_EVENTS: usize = 128;
/// Most distinct tokens kept per `status` or `AItype` field; the rest are counted in
/// [`AlarmEvents::dropped_tokens`].
pub const MAX_TOKENS: usize = 16;
/// Longest token kept; a longer one is counted in [`AlarmEvents::dropped_tokens`].
pub const MAX_TOKEN_BYTES: usize = 64;
/// The `status` token that means motion.
const MOTION: &str = "MD";

/// One token of the comma-separated `status` field (note 7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusToken {
    /// `MD`: motion.
    Motion,
    /// Any other token (`visitor`, `tamper`, an unknown one), kept as received.
    Other(String),
}

/// One token of the comma-separated `AItype` field (note 7.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiToken {
    /// `people`.
    People,
    /// `vehicle`.
    Vehicle,
    /// `dog_cat`.
    DogCat,
    /// `face`.
    Face,
    /// Any other token (`other` included), kept as received.
    Other(String),
}

/// One `AlarmEvent` element. The token lists are empty when the field is `none` or absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlarmEvent {
    /// `channelId`, 0-based.
    pub channel_id: u16,
    /// `status` tokens.
    pub status: Vec<StatusToken>,
    /// Whether `status` tokens were dropped, so the list is not complete. `MD` is never dropped.
    pub status_truncated: bool,
    /// Whether the event has more than one `status`; `status` holds the first.
    pub status_repeated: bool,
    /// Whether the event has more than one `channelId`; `channel_id` holds the first.
    pub channel_repeated: bool,
    /// `AItype` tokens.
    pub ai_types: Vec<AiToken>,
    /// `recording`, when present and 0 or 1.
    pub recording: Option<bool>,
    /// `timeStamp`, when present and a number. Its epoch and unit are not established (note Q6).
    pub time_stamp: Option<u64>,
}

impl AlarmEvent {
    /// Whether `status` holds `MD`.
    #[must_use]
    pub fn is_motion(&self) -> bool {
        self.status.contains(&StatusToken::Motion)
    }

    /// How many tokens (status and AI type) are of an unknown kind, for the session's counter.
    #[must_use]
    pub fn other_tokens(&self) -> usize {
        let s = self
            .status
            .iter()
            .filter(|t| matches!(t, StatusToken::Other(_)))
            .count();
        let a = self
            .ai_types
            .iter()
            .filter(|t| matches!(t, AiToken::Other(_)))
            .count();
        s.saturating_add(a)
    }
}

/// The events of one push and what was ignored.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AlarmEvents {
    /// The events, in document order.
    pub events: Vec<AlarmEvent>,
    /// Children that were not used: unknown siblings of `AlarmEvent` in the list, unknown or
    /// repeated children of an event, and optional fields with an unusable value.
    pub ignored_elements: usize,
    /// `AlarmEvent` elements dropped: no usable `channelId` or `status`, or past [`MAX_EVENTS`].
    pub skipped_events: usize,
    /// The channel of each skipped event, `None` when it is not known: one entry per
    /// [`Self::skipped_events`], so the element limit of the parser bounds it.
    pub skipped_channels: Vec<Option<u16>>,
    /// Tokens dropped for length or count (see [`MAX_TOKENS`], [`MAX_TOKEN_BYTES`]).
    pub dropped_tokens: usize,
}

impl AlarmEvents {
    fn skip(&mut self, channel: Option<u16>) {
        self.skipped_events = self.skipped_events.saturating_add(1);
        self.skipped_channels.push(channel);
    }

    /// Whether an event was skipped that is, or may be, one of `channel`.
    #[must_use]
    pub fn skipped_event_of(&self, channel: u16) -> bool {
        self.skipped_channels
            .iter()
            .any(|c| c.is_none_or(|c| c == channel))
    }
}

/// The distinct tokens of a comma-separated field, `none` left out. A place is kept for `keep`
/// wherever it stands in the list, so the count limit never drops it.
fn tokens(text: &str, keep: Option<&str>, dropped: &mut usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut awaited = keep.filter(|k| text.split(',').any(|raw| trim_xml(raw) == *k));
    for raw in text.split(',') {
        let t = trim_xml(raw);
        if t.is_empty() || t == "none" || out.iter().any(|o| o == t) {
            continue;
        }
        if awaited == Some(t) {
            awaited = None;
        }
        let kept = out.len().saturating_add(usize::from(awaited.is_some()));
        if t.len() > MAX_TOKEN_BYTES || kept >= MAX_TOKENS {
            *dropped = dropped.saturating_add(1);
        } else {
            out.push(t.to_owned());
        }
    }
    out
}

/// Reads one `AlarmEvent`; `Err` holds its channel, if that is known, when it is unusable.
fn read_event(doc: &Doc, node: usize, acc: &mut AlarmEvents) -> Result<AlarmEvent, Option<u16>> {
    let mut channel_id = None;
    let mut status: Option<Vec<String>> = None;
    let mut status_dropped = 0;
    let mut ai: Option<Vec<String>> = None;
    let mut recording = None;
    let mut time_stamp = None;
    let mut seen = [false; 5];
    let mut repeated = [false; 5];
    for c in doc.children(node) {
        let slot = match doc.name(c) {
            "channelId" => 0,
            "status" => 1,
            "AItype" => 2,
            "recording" => 3,
            "timeStamp" => 4,
            _ => {
                acc.ignored_elements = acc.ignored_elements.saturating_add(1);
                continue;
            }
        };
        if let Some(s) = seen.get_mut(slot) {
            if *s {
                if let Some(r) = repeated.get_mut(slot) {
                    *r = true;
                }
                acc.ignored_elements = acc.ignored_elements.saturating_add(1);
                continue;
            }
            *s = true;
        }
        let text = trim_xml(doc.text(c));
        match slot {
            0 => channel_id = parse_digits::<u16>(text),
            1 => status = Some(tokens(text, Some(MOTION), &mut status_dropped)),
            2 => ai = Some(tokens(text, None, &mut acc.dropped_tokens)),
            3 => match text {
                "0" => recording = Some(false),
                "1" => recording = Some(true),
                _ => acc.ignored_elements = acc.ignored_elements.saturating_add(1),
            },
            _ => match parse_digits::<u64>(text) {
                Some(n) => time_stamp = Some(n),
                None => acc.ignored_elements = acc.ignored_elements.saturating_add(1),
            },
        }
    }
    acc.dropped_tokens = acc.dropped_tokens.saturating_add(status_dropped);
    let channel_id = channel_id.ok_or(None)?;
    let status = status.ok_or(Some(channel_id))?;
    let [channel_repeated, status_repeated, ..] = repeated;
    Ok(AlarmEvent {
        channel_id,
        status_truncated: status_dropped > 0,
        status_repeated,
        channel_repeated,
        status: status
            .into_iter()
            .map(|t| {
                if t == MOTION {
                    StatusToken::Motion
                } else {
                    StatusToken::Other(t)
                }
            })
            .collect(),
        ai_types: ai
            .unwrap_or_default()
            .into_iter()
            .map(|t| match t.as_str() {
                "people" => AiToken::People,
                "vehicle" => AiToken::Vehicle,
                "dog_cat" => AiToken::DogCat,
                "face" => AiToken::Face,
                _ => AiToken::Other(t),
            })
            .collect(),
        recording,
        time_stamp,
    })
}

/// Parses a decrypted message 33 payload.
///
/// # Errors
///
/// [`BodyError`] when the payload is not a bounded XML document with a `<body>` root. A body with
/// no `AlarmEventList` is not an error: it has no events and the other children are counted.
pub fn parse_alarm_events(payload: &[u8]) -> Result<AlarmEvents, BodyError> {
    let doc = parse_root(payload, "body")?;
    let mut acc = AlarmEvents::default();
    for list in doc.children(Doc::ROOT) {
        if doc.name(list) != "AlarmEventList" {
            acc.ignored_elements = acc.ignored_elements.saturating_add(1);
            continue;
        }
        for node in doc.children(list) {
            if doc.name(node) != "AlarmEvent" {
                acc.ignored_elements = acc.ignored_elements.saturating_add(1);
                continue;
            }
            if acc.events.len() >= MAX_EVENTS {
                acc.skip(None);
                continue;
            }
            match read_event(&doc, node, &mut acc) {
                Ok(e) => acc.events.push(e),
                Err(channel) => acc.skip(channel),
            }
        }
    }
    Ok(acc)
}
