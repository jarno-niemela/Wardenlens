//! The live ports of ADR 0008 section 1: what the live crate implements and the api and serve
//! crates consume. Generic traits, never `dyn` (ADR 0004 convention); pure data types.
//!
//! # End-reason table
//! [`LiveEndReason`] codes are the `wlnd` byte on HTTP and the `reason` of the WebSocket `end`
//! message: 1 `restarted`, 2 `lagged`, 3 `source_lost`, 4 `auth`, 5 `shutdown`. It is **not** ADR
//! 0007's event `EndReason`.

use bytes::Bytes;

use crate::camera::CameraId;

/// Which stream of a camera.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Stream {
    /// The main stream (a free tap of what the recorder ingests).
    Main,
    /// The sub stream (an on-demand second session).
    Sub,
}

impl Stream {
    /// The query and header value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::Sub => "sub",
        }
    }
}

/// Which fragments a subscriber receives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Mode {
    /// Every access unit (the default).
    #[default]
    All,
    /// Keyframes only (cheap idle tiles).
    Keyframes,
}

impl Mode {
    /// The query and header value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Keyframes => "keyframes",
        }
    }
}

/// Why a live stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LiveEndReason {
    /// A GOP overrun or an epoch end: reconnect.
    Restarted,
    /// The subscriber was too slow.
    Lagged,
    /// The source stalled or vanished.
    SourceLost,
    /// The credential expired or was revoked.
    Auth,
    /// The process is shutting down.
    Shutdown,
}

impl LiveEndReason {
    /// The `wlnd` byte (1-5).
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Restarted => 1,
            Self::Lagged => 2,
            Self::SourceLost => 3,
            Self::Auth => 4,
            Self::Shutdown => 5,
        }
    }

    /// The reason for a `wlnd` byte; `None` for a code outside 1-5.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Restarted),
            2 => Some(Self::Lagged),
            3 => Some(Self::SourceLost),
            4 => Some(Self::Auth),
            5 => Some(Self::Shutdown),
            _ => None,
        }
    }

    /// The WebSocket `end` message reason.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Restarted => "restarted",
            Self::Lagged => "lagged",
            Self::SourceLost => "source_lost",
            Self::Auth => "auth",
            Self::Shutdown => "shutdown",
        }
    }
}

/// Why a subscribe failed. One variant per cause (ERR-6). `lagged` is not here: it is
/// `LiveItem::End(LiveEndReason::Lagged)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LiveError {
    /// No such camera.
    #[error("no such camera")]
    NoSuchCamera,
    /// The camera has no such stream (for example an explicit `sub` without one).
    #[error("the camera has no such stream")]
    NoSuchStream,
    /// The stream is not H.264.
    #[error("the stream codec is not supported for live video")]
    CodecUnsupported,
    /// The stream has B frames; retrying does not help.
    #[error("the stream contains b frames, which live video does not support")]
    BFramesUnsupported,
    /// The source has no media yet or is down; retry later.
    #[error("the live source is unavailable")]
    SourceUnavailable,
    /// The process is shutting down.
    #[error("the service is shutting down")]
    ShuttingDown,
}

/// Why an on-demand sub session could not be acquired. One variant per cause (ERR-6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SubSessionError {
    /// The camera has no sub stream configured.
    #[error("the camera has no sub stream configured")]
    NotConfigured,
    /// The session could not be started; retry later.
    #[error("the sub stream session is unavailable")]
    Unavailable,
    /// The process is shutting down.
    #[error("the service is shutting down")]
    ShuttingDown,
}

/// What a joiner needs before the first fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveInit {
    /// `video/mp4; codecs="avc1.PPCCLL"`.
    pub mime: String,
    /// `ftyp` + `moov`.
    pub init_segment: Bytes,
    /// Coded width.
    pub width: u16,
    /// Coded height.
    pub height: u16,
}

impl LiveInit {
    /// A new init description.
    #[must_use]
    pub fn new(mime: String, init_segment: Bytes, width: u16, height: u16) -> Self {
        Self {
            mime,
            init_segment,
            width,
            height,
        }
    }
}

/// One live fragment: a complete `moof` + `mdat`, shared and not copied per subscriber.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveFragment {
    /// Sequence number in the subscriber's space (`seq` or `key_seq`).
    pub seq: u64,
    /// Decode time of the first sample, in the stream's timescale.
    pub tfdt: u64,
    /// Duration, in the stream's timescale.
    pub duration: u32,
    /// Whether it starts with a keyframe.
    pub is_sync: bool,
    /// The complete fragment.
    pub bytes: Bytes,
}

impl LiveFragment {
    /// A new fragment.
    #[must_use]
    pub fn new(seq: u64, tfdt: u64, duration: u32, is_sync: bool, bytes: Bytes) -> Self {
        Self {
            seq,
            tfdt,
            duration,
            is_sync,
            bytes,
        }
    }
}

/// The next thing a subscription yields.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum LiveItem {
    /// A fragment to deliver.
    Fragment(LiveFragment),
    /// The stream ended; the subscription yields nothing useful afterwards.
    End(LiveEndReason),
}

/// A source of live video: the hub, seen from the api.
pub trait LiveSource {
    /// The subscription handle this source returns.
    type Subscription: LiveSubscription + Send + 'static;

    /// Joins `camera`'s `stream` in `mode`.
    ///
    /// # Errors
    /// [`LiveError`] naming the cause.
    fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> impl Future<Output = Result<Self::Subscription, LiveError>> + Send;
}

/// One subscriber's cursor.
pub trait LiveSubscription {
    /// The init segment and codec description of this subscription's epoch.
    fn init(&self) -> &LiveInit;

    /// The next fragment, or the end of the stream.
    fn next(&mut self) -> impl Future<Output = LiveItem> + Send;
}

/// The on-demand sub-session port: the cli implements it over the ingest supervisor.
pub trait SubSessionControl {
    /// The lease: the session stays up while it lives and is released on drop.
    type SubLease: Send + 'static;

    /// Starts (or joins) `camera`'s sub session.
    ///
    /// # Errors
    /// [`SubSessionError`] naming the cause.
    fn acquire(
        &self,
        camera: &CameraId,
    ) -> impl Future<Output = Result<Self::SubLease, SubSessionError>> + Send;
}
