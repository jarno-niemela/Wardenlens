//! Whether a camera is analysed, and why not (ADR 0017 section 9), with the log line of each change.

use std::fmt::Display;
use std::mem::{Discriminant, discriminant};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::live::LiveEndReason;
use wardenlens_decode::DecodeEnd;

use super::feed::Miss;

/// The least time between two lines of a camera about the same state and reason. A camera that comes and goes all day changes
/// its state all the time.
pub(super) const REPEAT: Duration = Duration::from_mins(15);

/// The state of the analysis of one camera. In every state but [`Analysing`](Self::Analysing) no event of the
/// camera can be judged, so all are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// The latest frame has a result.
    Analysing,
    /// Frames come, but the background is not known yet: after a start, a gap or damaged video.
    WarmingUp,
    /// `analysis.enabled = false`.
    Disabled,
    /// The camera has no sub stream.
    NoSubStream,
    /// The sub stream is not H.264, or it has B-frames.
    CodecUnsupported,
    /// There is no video of the sub stream.
    SourceDown,
    /// The program of the decoder does not exist.
    DecoderMissing,
    /// The decoder was not started, because it could not be locked in.
    SandboxUnavailable,
    /// The decoder crashed, hung, was too slow or gave something wrong.
    DecoderFailed,
}

impl State {
    /// The name in the log, and for the API.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Analysing => "analysing",
            Self::WarmingUp => "warming_up",
            Self::Disabled => "disabled",
            Self::NoSubStream => "no_sub_stream",
            Self::CodecUnsupported => "codec_unsupported",
            Self::SourceDown => "source_down",
            Self::DecoderMissing => "decoder_missing",
            Self::SandboxUnavailable => "sandbox_unavailable",
            Self::DecoderFailed => "decoder_failed",
        }
    }

    /// The state after a session of the decoder ended so.
    pub(super) const fn after(end: &DecodeEnd) -> Self {
        match end {
            // Not the camera: the decoder did not keep up with the video.
            DecodeEnd::InputEnded(LiveEndReason::Lagged) => Self::DecoderFailed,
            // Why there is no subscription is said by [`Miss`].
            DecodeEnd::NoSubscription(_) | DecodeEnd::InputEnded(_) | DecodeEnd::SilentVideo => {
                Self::SourceDown
            }
            DecodeEnd::ProgramMissing => Self::DecoderMissing,
            DecodeEnd::SandboxUnavailable => Self::SandboxUnavailable,
            // Every other end, those added later included, is something the decoder did.
            _ => Self::DecoderFailed,
        }
    }
}

/// Holds the state of a camera and logs its changes.
#[derive(Debug)]
pub(super) struct Status {
    camera: CameraId,
    state: watch::Sender<State>,
    log: Mutex<Log>,
}

impl Status {
    pub(super) fn new(camera: CameraId, state: State) -> (Self, watch::Receiver<State>) {
        let (sender, receiver) = watch::channel(state);
        let status = Self {
            camera,
            state: sender,
            log: Mutex::default(),
        };
        (status, receiver)
    }

    /// Changes the state without a line in the log.
    pub(super) fn set_quietly(&self, state: State) {
        let changed = self.state.send_if_modified(|now| {
            let changed = *now != state;
            *now = state;
            changed
        });
        if changed {
            let mut log = self.log();
            log.changes = log.changes.saturating_add(1);
        }
    }

    /// Changes the state, and logs it with its reason if the log does not say so yet. Call it again while the state
    /// lasts: a line that came too early after the last one of its kind is written later. `detail` must not name an
    /// address.
    pub(super) fn set(&self, state: State, reason: Reason, detail: impl Display) {
        self.set_quietly(state);
        let Some(changes) = self.log().admit((state, reason), Instant::now()) else {
            return;
        };
        let (camera, cause) = (&self.camera, state.as_str());
        if state == State::Analysing {
            tracing::info!(camera = %camera, changes, "the sub stream is analysed");
        } else {
            tracing::warn!(camera = %camera, cause, detail = %detail, changes, "the camera is not analysed, so all its events are shown; recording and live view are not affected");
        }
    }

    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The kind of a cause, without its details: two crashes are one reason, whatever the decoder wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reason {
    Miss(Discriminant<Miss>),
    End(Discriminant<DecodeEnd>),
    Text(&'static str),
}

impl From<Miss> for Reason {
    fn from(miss: Miss) -> Self {
        Self::Miss(discriminant(&miss))
    }
}

impl From<&DecodeEnd> for Reason {
    fn from(end: &DecodeEnd) -> Self {
        Self::End(discriminant(end))
    }
}

/// What the log says about a camera.
#[derive(Debug, Default)]
struct Log {
    /// The latest line.
    said: Option<(State, Reason)>,
    /// When each one was logged last. There are only as many as there are kinds of causes.
    lines: Vec<((State, Reason), Instant)>,
    /// Changes of the state since the latest line.
    changes: u32,
}

impl Log {
    /// Whether `line` is to be written now, with the changes since the last one.
    fn admit(&mut self, line: (State, Reason), now: Instant) -> Option<u32> {
        if self.said == Some(line) {
            return None;
        }
        match self.lines.iter_mut().find(|(l, _)| *l == line) {
            Some((_, at)) if now.saturating_duration_since(*at) < REPEAT => return None,
            Some((_, at)) => *at = now,
            None => self.lines.push((line, now)),
        }
        self.said = Some(line);
        Some(std::mem::take(&mut self.changes))
    }
}
