//! What the server does with a frame the client sent (ADR 0007 section 9 "inbound"): in v1 the
//! client sends nothing, so only control frames are acceptable. Pure: no socket.
//!
//! The library enforces the 125-byte ceiling (`max_message_size` and `max_frame_size` are both
//! 125) before a frame reaches [`classify`]: a larger frame is an error from `recv`, answered
//! through [`error_close`]. Everything [`classify`] sees is therefore at most 125 bytes, and any
//! data frame among it is a policy violation whatever its size.

use axum::extract::ws::{Message, close_code};

/// The inbound ceiling: both `max_message_size` and `max_frame_size` (RFC 6455's limit for a
/// control frame, so pings and pongs fit and nothing else matters).
pub(super) const MAX_INBOUND_BYTES: usize = 125;

/// What one received message means for the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Inbound {
    /// A ping: the library has queued the pong itself; nothing else to do.
    Ignore,
    /// A pong: the peer is alive.
    Pong,
    /// The peer sent a close frame; the library replies to it.
    PeerClosed,
    /// Close the socket with this code.
    Close(u16),
}

/// Classifies a message the library accepted.
pub(super) fn classify(message: &Message) -> Inbound {
    match message {
        Message::Ping(_) => Inbound::Ignore,
        Message::Pong(_) => Inbound::Pong,
        Message::Close(_) => Inbound::PeerClosed,
        // A data frame, whatever its size: the client sends nothing in v1.
        Message::Text(_) | Message::Binary(_) => Inbound::Close(close_code::POLICY),
    }
}

/// The close code for a failed `recv`: `1009` when the library refused a frame or message over
/// the ceiling, `None` for anything else (a malformed frame, a reset: the connection is just
/// dropped, as the library leaves it; `1002` is not used).
pub(super) fn error_close(error: &axum::Error) -> Option<u16> {
    let inner = std::error::Error::source(error)?;
    match inner.downcast_ref::<tungstenite::Error>() {
        Some(tungstenite::Error::Capacity(_)) => Some(close_code::SIZE),
        _ => None,
    }
}
