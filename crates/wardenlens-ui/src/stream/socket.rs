//! The message state machine of the live video WebSocket (ADR 0008 section 5; `live-ws.schema.json`).
//!
//! After the upgrade the server sends one text `init` message, then one binary message with the init segment, then
//! one binary message per fragment, then a text `end` message and a close. The client only reads. Every message is
//! bounded before it is looked at; a message out of place, over its bound, or not what the schema says ends the
//! stream as `source_lost` with the observed cause. Unknown message types and fields are ignored (the schema says
//! clients do), so a later server can add some.

use serde::Deserialize;

use super::boxes::fragment_is_keyframe;
use super::{EndReason, MAX_BOX, Mode, Role, Unit, UnitKind};

/// The largest text message the player reads (ADR 0008 section 5: outbound text is at most 4 KiB).
pub const MAX_TEXT: usize = 4096;

/// The longest `mime` the schema allows, in characters (`maxLength` counts characters, not bytes).
const MAX_MIME: usize = 1024;

/// The only protocol version.
const VERSION: u64 = 1;

/// The close code after an `end` of `auth`: log in again.
pub const CLOSE_AUTH: u16 = 4401;
/// The close code after `lagged`: retry allowed.
pub const CLOSE_LAGGED: u16 = 1013;
/// The close code of a shutdown or a pong timeout.
pub const CLOSE_SHUTDOWN: u16 = 1001;

/// What the `init` message says about the stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitInfo {
    /// `video/mp4; codecs="avc1.PPCCLL"`, for `isTypeSupported` and `addSourceBuffer`.
    pub mime: String,
    /// Picture width.
    pub width: u16,
    /// Picture height.
    pub height: u16,
    /// The stream served.
    pub stream: Role,
    /// The mode served.
    pub mode: Mode,
}

/// Why a message ended the stream (the observed cause, ERR-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Violation {
    /// A text message over [`MAX_TEXT`] bytes.
    #[error("a text message of {0} bytes, over the bound")]
    TextTooLarge(usize),
    /// A text message that is not a JSON object of the schema (or a field of the wrong type or range).
    #[error("a text message that is not valid")]
    BadText,
    /// A text message of another protocol version.
    #[error("a text message of protocol version {0}")]
    BadVersion(u64),
    /// An `init` message without a field the schema requires, or with a value outside the schema.
    #[error("an init message without `{0}` or with a bad value for it")]
    BadInit(&'static str),
    /// An `end` message with a reason that is not one of the five.
    #[error("an end message with an unknown reason")]
    BadEndReason,
    /// A binary message before the `init` text message.
    #[error("a binary message before the init message")]
    BinaryBeforeInit,
    /// An empty binary message.
    #[error("an empty binary message")]
    EmptyBinary,
    /// A binary message over the bound.
    #[error("a binary message of {0} bytes, over the bound")]
    BinaryTooBig(usize),
}

/// Why the stream ended, with the evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// An `end` message.
    EndMessage,
    /// The socket closed with `code` and no `end` message: the reason follows from the code.
    Close(u16),
    /// A message the player refused.
    Violation(Violation),
}

/// How the stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// The reason to count and to act on.
    pub reason: EndReason,
    /// Why.
    pub cause: Cause,
}

/// What one message did.
#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// The `init` message: the stream's description.
    Info(InitInfo),
    /// Media to append.
    Unit(Unit),
    /// The stream is over: stop and report.
    Ended(Ended),
    /// Nothing to do (an ignored message, or any message after the end).
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for the `init` text message.
    AwaitInit,
    /// Waiting for binary message 1, the init segment.
    AwaitInitSegment,
    /// Fragments.
    Media,
    /// Over.
    Over(Ended),
}

/// One video socket's messages, in order.
#[derive(Debug)]
pub struct Session {
    phase: Phase,
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}

/// What every message has: the version and the type. Other fields are read only once the type says what they are.
#[derive(Deserialize)]
struct Head {
    v: u64,
    #[serde(rename = "type")]
    kind: String,
}

/// The fields of an `init` message (owned strings: a JSON escape cannot be borrowed from the text).
#[derive(Deserialize)]
struct InitText {
    mime: Option<String>,
    width: Option<u64>,
    height: Option<u64>,
    stream: Option<String>,
    mode: Option<String>,
}

/// The fields of an `end` message.
#[derive(Deserialize)]
struct EndText {
    reason: Option<String>,
}

enum Parsed {
    Init(InitInfo),
    End(EndReason),
    Ignored,
}

fn parse_text(text: &str) -> Result<Parsed, Violation> {
    if text.len() > MAX_TEXT {
        return Err(Violation::TextTooLarge(text.len()));
    }
    let head: Head = serde_json::from_str(text).map_err(|_| Violation::BadText)?;
    if head.v != VERSION {
        return Err(Violation::BadVersion(head.v));
    }
    match head.kind.as_str() {
        "init" => {
            let message: InitText = serde_json::from_str(text).map_err(|_| Violation::BadText)?;
            let mime = message
                .mime
                .filter(|m| !m.is_empty() && m.chars().count() <= MAX_MIME)
                .ok_or(Violation::BadInit("mime"))?;
            let dimension = |value: Option<u64>, name| {
                value
                    .and_then(|n| u16::try_from(n).ok())
                    .ok_or(Violation::BadInit(name))
            };
            let stream = match message.stream.as_deref() {
                Some("main") => Role::Main,
                Some("sub") => Role::Sub,
                _ => return Err(Violation::BadInit("stream")),
            };
            let mode = match message.mode.as_deref() {
                Some("all") => Mode::All,
                Some("keyframes") => Mode::Keyframes,
                _ => return Err(Violation::BadInit("mode")),
            };
            Ok(Parsed::Init(InitInfo {
                mime,
                width: dimension(message.width, "width")?,
                height: dimension(message.height, "height")?,
                stream,
                mode,
            }))
        }
        "end" => {
            let message: EndText = serde_json::from_str(text).map_err(|_| Violation::BadText)?;
            message
                .reason
                .as_deref()
                .and_then(EndReason::from_name)
                .map(Parsed::End)
                .ok_or(Violation::BadEndReason)
        }
        // A type this player does not know: ignored with all its fields, as the schema says.
        _ => Ok(Parsed::Ignored),
    }
}

impl Session {
    /// A session at the start of a socket.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::AwaitInit,
        }
    }

    /// Whether the stream has ended (an `end` message or a violation).
    #[must_use]
    pub const fn is_over(&self) -> bool {
        matches!(self.phase, Phase::Over(_))
    }

    fn end(&mut self, reason: EndReason, cause: Cause) -> Event {
        let ended = Ended { reason, cause };
        self.phase = Phase::Over(ended);
        Event::Ended(ended)
    }

    fn violate(&mut self, violation: Violation) -> Event {
        self.end(EndReason::SourceLost, Cause::Violation(violation))
    }

    /// A text message the page did not copy because its JavaScript string is longer than [`MAX_TEXT`] code units (each is
    /// at least one UTF-8 byte, so the text is over the bound whatever it holds): ends the stream with `len`.
    pub fn on_text_too_large(&mut self, len: usize) -> Event {
        if self.is_over() {
            return Event::Nothing;
        }
        self.violate(Violation::TextTooLarge(len))
    }

    /// A text message.
    pub fn on_text(&mut self, text: &str) -> Event {
        if self.is_over() {
            return Event::Nothing;
        }
        match parse_text(text) {
            Err(violation) => self.violate(violation),
            Ok(Parsed::End(reason)) => self.end(reason, Cause::EndMessage),
            Ok(Parsed::Init(info)) => {
                if self.phase == Phase::AwaitInit {
                    self.phase = Phase::AwaitInitSegment;
                    Event::Info(info)
                } else {
                    // A second description changes nothing the player uses.
                    Event::Nothing
                }
            }
            Ok(Parsed::Ignored) => Event::Nothing,
        }
    }

    /// A binary message: the init segment (the first one) or a fragment.
    pub fn on_binary(&mut self, bytes: Vec<u8>) -> Event {
        if bytes.len() > MAX_BOX && !self.is_over() {
            return self.violate(Violation::BinaryTooBig(bytes.len()));
        }
        match self.phase {
            Phase::Over(_) => Event::Nothing,
            Phase::AwaitInit => self.violate(Violation::BinaryBeforeInit),
            _ if bytes.is_empty() => self.violate(Violation::EmptyBinary),
            Phase::AwaitInitSegment => {
                self.phase = Phase::Media;
                Event::Unit(Unit {
                    kind: UnitKind::Init,
                    bytes,
                })
            }
            Phase::Media => {
                let keyframe = fragment_is_keyframe(&bytes);
                Event::Unit(Unit {
                    kind: UnitKind::Fragment { keyframe },
                    bytes,
                })
            }
        }
    }

    /// The socket closed with `code`. The reason is the `end` message's when one came; otherwise it follows from the
    /// code (`4401` auth, `1013` lagged, `1001` shutdown), and a close with no `end` message otherwise counts as
    /// `source_lost` (ADR 0008 section 5).
    #[must_use]
    pub fn on_close(&self, code: u16) -> Ended {
        if let Phase::Over(ended) = self.phase {
            return ended;
        }
        let reason = match code {
            CLOSE_AUTH => EndReason::Auth,
            CLOSE_LAGGED => EndReason::Lagged,
            CLOSE_SHUTDOWN => EndReason::Shutdown,
            _ => EndReason::SourceLost,
        };
        Ended {
            reason,
            cause: Cause::Close(code),
        }
    }
}

#[cfg(test)]
#[path = "socket_tests.rs"]
mod tests;
