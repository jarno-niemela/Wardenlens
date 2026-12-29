//! What a driver hands the engine, and the port a driver implements (ADR 0007 section 2).

use std::future::Future;

use super::engine_rules::{is_clamp, wall_before};
use crate::camera::CameraId;
use crate::catalogue::{EventKind, EventSource};
use crate::time::{MonoMs, UnixMs};

/// When a driver read a message (ADR 0007 section 3): both clocks, stamped immediately after the
/// read that completed it. Wall time is stored; monotonic time drives every deadline.
///
/// **Both belong to the same instant**, for every input of the engine: it counts from one to the other
/// (ADR 0017 section 6). [`at`](Self::at) gives the pair of an earlier instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrival {
    /// Wall-clock arrival, proven inside 2000 to 2099.
    pub wall: UnixMs,
    /// Monotonic arrival.
    pub mono: MonoMs,
}

impl Arrival {
    /// The pair of the instant `mono` on the same clocks; this one if `mono` is later. A wall time that
    /// only says that the clock is broken ([`UnixMs::MIN`] or [`UnixMs::MAX`]) stays as it is.
    #[must_use]
    pub fn at(self, mono: MonoMs) -> Self {
        let mono = mono.min(self.mono);
        let before = self.mono.saturating_duration_since(mono).as_millis();
        let wall = if is_clamp(self.wall) {
            self.wall
        } else {
            wall_before(self.wall, before)
        };
        Self { wall, mono }
    }
}

/// The state a signal reports.
///
/// ADR 0007 section 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SignalState {
    /// The activity started or is ongoing.
    Active,
    /// The activity stopped.
    Inactive,
    /// `Active` and `Inactive` at the same instant.
    Pulse,
}

/// One activity message from one channel of one camera.
///
/// `kind` should never be `client_disconnect`, which is a client-presence signal and not an event
/// kind; the type does not forbid it because the engine rejects it with a counted drop (ADR 0007
/// section 1), so a buggy driver is observable instead of unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RawSignal {
    /// The camera.
    pub camera: CameraId,
    /// What kind of activity.
    pub kind: EventKind,
    /// The channel it arrived on.
    pub source: EventSource,
    /// Active, inactive or a pulse.
    pub state: SignalState,
    /// When it arrived.
    pub at: Arrival,
}

impl RawSignal {
    /// Builds a signal.
    ///
    /// ADR 0007 section 2.
    #[must_use]
    pub fn new(
        camera: CameraId,
        kind: EventKind,
        source: EventSource,
        state: SignalState,
        at: Arrival,
    ) -> Self {
        Self {
            camera,
            kind,
            source,
            state,
            at,
        }
    }
}

/// What [`SignalSource::next`] yields.
///
/// ADR 0007 section 2.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum SourceItem {
    /// An activity message.
    Signal(RawSignal),
    /// The subscription is live again; the camera's initial state messages follow as signals.
    Connected {
        /// The camera.
        camera: CameraId,
        /// The channel.
        source: EventSource,
        /// When it came up.
        at: Arrival,
    },
    /// The connection failed, emitted at the first failure: a `Stop` may have been missed.
    Lost {
        /// The camera.
        camera: CameraId,
        /// The channel.
        source: EventSource,
        /// When it failed.
        at: Arrival,
    },
}

/// A permanent failure of a source: drivers reconnect themselves, so they return an error only when
/// retrying cannot help. Names the observed cause and carries no credential, host or payload (SEC-6).
///
/// ADR 0007 section 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SourceError {
    /// The camera refused the credentials.
    #[error("source credentials were refused")]
    CredentialsRefused,
    /// The egress policy denies the connection (operating mode or address class, ADR 0014). The
    /// camera was not contacted; the owner of the source restarts it when the policy changes.
    #[error("source connection is denied by the egress policy")]
    EgressDenied,
    /// The camera does not offer this channel.
    #[error("source channel is not supported by the camera")]
    NotSupported,
    /// The source was shut down on purpose; no more items will come.
    #[error("source was closed")]
    Closed,
}

/// One `(camera, channel)` source of activity messages (ADR 0007 section 2). The name is
/// `SignalSource`, not `EventSource`, because that is the channel enum.
pub trait SignalSource {
    /// Waits for the next item. Drivers reconnect themselves, so this returns `Err` only for a
    /// permanent failure.
    ///
    /// # Errors
    /// [`SourceError`] naming the permanent cause.
    fn next(&mut self) -> impl Future<Output = Result<SourceItem, SourceError>> + Send;
}
