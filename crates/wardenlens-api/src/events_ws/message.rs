//! The outbound messages of the event socket (ADR 0007 section 9 "Messages"): JSON text frames,
//! one object each, with `"v": 1` and a `"type"`. This module owns the wire format of the
//! types `hello`, `resync`, `camera_health`, `storage_alert`, `snapshot` and `event`; the committed
//! JSON Schema `events-ws.schema.json` describes them and a test checks the file against these
//! types.
//!
//! Payloads carry ids, kinds, states and percentages only: never camera-sent text, a path or a
//! host.

use serde::Serialize;

use crate::cameras::FailureKindDto;
use crate::events::EventDto;
use crate::storage::{ArchiveStateDto, TickErrorDto, UnavailableCauseDto};

/// The protocol version in every envelope.
pub(super) const PROTOCOL_VERSION: u8 = 1;
/// The largest outbound message, in bytes: an application check before every send (ADR 0007
/// section 9, "outbound message"); not a tungstenite setting.
pub(super) const MAX_OUTBOUND_BYTES: usize = 4096;

/// Connection state of a camera as pushed. The first four are `GET /api/v1/cameras`'s
/// `connection.state`; the other two say what that route says with a `null`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CameraState {
    /// Connected and receiving.
    Streaming,
    /// A connection attempt is in flight.
    Connecting,
    /// Waiting to retry after a failure.
    Backoff,
    /// The retry budget is spent.
    Degraded,
    /// The camera exists but no connection is supervised for it (yet).
    Unsupervised,
    /// The camera is no longer in the directory.
    Removed,
}

/// One camera's connection state (`camera_health`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct CameraHealth {
    /// True in the connect (and `resync`) snapshot, false for a live change.
    pub(super) snapshot: bool,
    /// The camera id (a lowercase slug of at most 32 characters).
    pub(super) camera: String,
    pub(super) state: CameraState,
    /// When the camera entered `state`, in UTC Unix milliseconds; absent for `unsupervised` and
    /// `removed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) since: Option<i64>,
    /// Kind of the most recent failure; present only while `state` is `degraded`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error_kind: Option<FailureKindDto>,
    /// Failures since the connection was last stable; absent for `unsupervised` and `removed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) attempts: Option<u32>,
}

/// One tier against its floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct TierAlert {
    /// Free space is under the floor; `null` while the volume cannot be measured.
    pub(super) below_floor: Option<bool>,
    /// Free space as a percentage of capacity; `null` while it cannot be measured.
    pub(super) free_percent: Option<u8>,
    /// The configured floor in percent; `null` before the first tick.
    pub(super) min_free_percent: Option<u8>,
}

/// The archive tier and its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct ArchiveAlert {
    #[serde(flatten)]
    pub(super) tier: TierAlert,
    pub(super) state: ArchiveStateDto,
    /// Present exactly when `state` is `unavailable`.
    pub(super) unavailable_cause: Option<UnavailableCauseDto>,
}

/// The storage thresholds and the archive's state (`storage_alert`). Pushed when a tier crosses
/// its floor, the archive changes state or the storage loop's failure kind changes; the numbers
/// ride along and never trigger a push alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct StorageAlert {
    /// True in the connect (and `resync`) snapshot, false for a live change.
    pub(super) snapshot: bool,
    pub(super) hot: TierAlert,
    pub(super) archive: ArchiveAlert,
    /// Kind of the latest storage tick's failure; `null` when it succeeded.
    pub(super) last_error: Option<TickErrorDto>,
}

/// Why a `resync` was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ResyncReason {
    /// The socket fell behind the feed and missed messages.
    Lagged,
}

/// What happened to an event (`event.change`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ChangeDto {
    /// The event was created, open.
    Opened,
    /// An open event gained a source or was touched, or the verdict of an open or a closed event
    /// changed.
    Updated,
    /// The event was closed.
    Closed,
}

/// A message the server sends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(super) enum Outbound {
    /// First message: the per-boot epoch and the server's wall clock (informational).
    Hello {
        /// 16 hex characters from `getrandom`, new at every boot.
        epoch: String,
        /// UTC Unix milliseconds.
        server_time: i64,
    },
    /// A camera's connection state.
    CameraHealth(CameraHealth),
    /// The storage thresholds.
    StorageAlert(StorageAlert),
    /// The open events as of `seq`, in one or more messages (`more` is true on all but the last);
    /// the client applies only `event` messages with a larger `seq`.
    Snapshot {
        /// The sequence number of the last transition reflected in the open set; 0 if none.
        seq: u64,
        /// The open events of this part.
        events: Vec<EventDto>,
        /// True when another `snapshot` part follows.
        more: bool,
    },
    /// One change to an event, carrying the whole event after it.
    Event {
        /// The transition's sequence number.
        seq: u64,
        /// What happened.
        change: ChangeDto,
        /// The event after the change.
        event: EventDto,
    },
    /// "Replace your whole view with the full connect snapshot that follows." Socket-wide: it
    /// covers every kind of message the socket carries (`camera_health`, `storage_alert` and the
    /// events `snapshot`).
    Resync {
        /// Why.
        reason: ResyncReason,
    },
}

/// The wire envelope: `v` first, then the message's own fields (`type` among them).
#[derive(Serialize)]
struct Envelope<'a, T: Serialize> {
    v: u8,
    #[serde(flatten)]
    body: &'a T,
}

/// Why a message could not be encoded. Neither carries message content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum EncodeError {
    /// The serialiser failed.
    #[error("the message could not be serialised")]
    Serialize,
    /// The encoded message exceeds [`MAX_OUTBOUND_BYTES`].
    #[error("the encoded message is {len} bytes, over the {MAX_OUTBOUND_BYTES} byte limit")]
    TooLarge {
        /// The encoded length.
        len: usize,
    },
}

/// Serialises `body` in the envelope and applies the outbound size bound.
pub(super) fn encode_body<T: Serialize>(body: &T) -> Result<String, EncodeError> {
    let text = serde_json::to_string(&Envelope {
        v: PROTOCOL_VERSION,
        body,
    })
    .map_err(|_| EncodeError::Serialize)?;
    if text.len() > MAX_OUTBOUND_BYTES {
        return Err(EncodeError::TooLarge { len: text.len() });
    }
    Ok(text)
}

/// The JSON text of `message`.
///
/// # Errors
/// [`EncodeError`] when it cannot be serialised or is over [`MAX_OUTBOUND_BYTES`].
pub(super) fn encode(message: &Outbound) -> Result<String, EncodeError> {
    encode_body(message)
}

/// A per-boot epoch: 16 lowercase hex characters from 8 random bytes.
pub(super) fn epoch_text(bytes: [u8; 8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(16), |mut out, b| {
        // Writing to a `String` cannot fail.
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A new epoch, or `None` when the random source fails (the route then refuses to upgrade: an
/// epoch that could repeat would let a client mistake a restarted service for the one it knew).
pub(super) fn new_epoch() -> Option<String> {
    let mut bytes = [0_u8; 8];
    getrandom::fill(&mut bytes).ok()?;
    Some(epoch_text(bytes))
}
