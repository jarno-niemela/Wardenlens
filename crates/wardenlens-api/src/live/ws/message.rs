//! The text messages of the live video socket and the close code each end carries (ADR 0008
//! section 5). Pure: no socket.
//!
//! The media is binary and bounded by [`MAX_BINARY`]; the text is bounded by [`MAX_TEXT`], checked
//! on the encoded message before it is sent. The JSON Schema of these messages is committed as
//! `crates/wardenlens-api/live-ws.schema.json`, and a test checks both against each other.

use axum::extract::ws::close_code;
use serde::Serialize;
use wardenlens_core::live::{LiveEndReason, LiveInit, Mode, Stream};

/// The largest outbound text message (ADR 0008 section 5).
pub(super) const MAX_TEXT: usize = 4 * 1024;

/// The largest outbound binary message: one maximum fragment (`MAX_SAMPLE_LEN`, 8 MiB, of the
/// muxer crate this crate does not depend on) plus the box overhead (ADR 0008 section 5).
pub(super) const MAX_BINARY: usize = 8 * 1024 * 1024 + 4 * 1024;

/// The longest `init` `mime` (`maxLength` of `live-ws.schema.json`): the server never sends what
/// its own schema refuses.
pub(super) const MAX_MIME: usize = 1024;

/// The version of every message (`"v"`).
const VERSION: u8 = 1;

/// A text message the server sends.
#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Outbound<'a> {
    /// First, before the init segment: what the stream is.
    Init {
        v: u8,
        mime: &'a str,
        width: u16,
        height: u16,
        stream: &'static str,
        mode: &'static str,
    },
    /// Last, before the close: why the stream ended.
    End { v: u8, reason: &'static str },
}

impl<'a> Outbound<'a> {
    /// The `init` message for `init`, served as `stream` in `mode`.
    pub(super) fn init(init: &'a LiveInit, stream: Stream, mode: Mode) -> Self {
        Self::Init {
            v: VERSION,
            mime: &init.mime,
            width: init.width,
            height: init.height,
            stream: stream.as_str(),
            mode: mode.as_str(),
        }
    }

    /// The `end` message for `reason`.
    pub(super) fn end(reason: LiveEndReason) -> Self {
        Self::End {
            v: VERSION,
            reason: reason.as_str(),
        }
    }
}

/// Why a message was not produced (ERR-6: one variant per cause).
#[derive(Debug, thiserror::Error)]
pub(super) enum EncodeError {
    /// The serialiser failed.
    #[error("the message could not be serialised: {0}")]
    Serialise(#[from] serde_json::Error),
    /// The `mime` of an `init` message is over [`MAX_MIME`].
    #[error("the stream's mime type is {0} bytes, over the {MAX_MIME} byte bound")]
    MimeTooLong(usize),
    /// The encoded message is over [`MAX_TEXT`].
    #[error("the encoded message is {0} bytes, over the {MAX_TEXT} byte bound")]
    TooLong(usize),
}

/// The wire text of `message`, at most [`MAX_TEXT`] bytes, an `init` `mime` at most [`MAX_MIME`].
pub(super) fn encode(message: &Outbound<'_>) -> Result<String, EncodeError> {
    if let Outbound::Init { mime, .. } = message
        && mime.len() > MAX_MIME
    {
        return Err(EncodeError::MimeTooLong(mime.len()));
    }
    bounded(serde_json::to_string(message)?)
}

/// `text`, if it is at most [`MAX_TEXT`] bytes.
pub(super) fn bounded(text: String) -> Result<String, EncodeError> {
    if text.len() > MAX_TEXT {
        return Err(EncodeError::TooLong(text.len()));
    }
    Ok(text)
}

/// The close that follows an `end` with `reason` (ADR 0008 section 5): `1013` after `lagged`,
/// `1001` after `shutdown`, `4401` after `auth`, `1000` otherwise. A reason added to the
/// non-exhaustive [`LiveEndReason`] later is an internal error until this table names it.
pub(super) fn close_for(reason: LiveEndReason) -> (u16, &'static str) {
    match reason {
        LiveEndReason::Restarted | LiveEndReason::SourceLost => (close_code::NORMAL, "end"),
        LiveEndReason::Lagged => (close_code::AGAIN, "lagged"),
        LiveEndReason::Auth => (4401, "credential revoked"),
        LiveEndReason::Shutdown => (close_code::AWAY, "going away"),
        _ => (close_code::ERROR, "internal error"),
    }
}
