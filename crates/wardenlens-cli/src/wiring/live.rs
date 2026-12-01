//! The live side of one camera's recording path (ADR 0008 section 1, ticket #412).
//!
//! The supervisor sends straight into the recorder's channel, as before #412. The recorder's own thread
//! pulls frames through [`TeedSource`], which offers each one a byte-budgeted copy for the live hub with
//! [`LiveTee::offer`] (`try_acquire` and `try_send`: it never waits) and only then hands the frame on. The
//! recorder can therefore never wait on live or lag out, and the recorder path buffers what it always did.

use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::live::{LiveLimits, LiveLimitsInput};
use wardenlens_core::video::Frame;
use wardenlens_ingest::InstantClock;
use wardenlens_live::{HubHandle, LiveHub, LiveTee, ProducerTasks};
use wardenlens_recorder::FrameSource;

/// A recorder frame source that tees every frame to live before returning it.
pub(super) struct TeedSource<S> {
    inner: S,
    /// `None` when live is off for the camera: the recorder path is the same.
    tee: Option<LiveTee>,
}

impl<S: FrameSource> TeedSource<S> {
    pub(super) const fn new(inner: S, tee: Option<LiveTee>) -> Self {
        Self { inner, tee }
    }
}

impl<S: FrameSource> FrameSource for TeedSource<S> {
    fn next_frame(&mut self) -> Option<Frame> {
        let frame = self.inner.next_frame()?;
        if let Some(tee) = &mut self.tee {
            tee.offer(&frame);
        }
        Some(frame)
    }
}

impl<S> Drop for TeedSource<S> {
    fn drop(&mut self) {
        if let Some(tee) = &self.tee {
            // #301 exposes the count as a gauge.
            tracing::info!(
                live_frames_lost = tee.lost(),
                "recorder stopped; the live tee ends"
            );
        }
    }
}

/// What [`start`] made for one camera.
pub(super) struct Started {
    pub(super) tee: Option<LiveTee>,
    pub(super) tasks: Option<ProducerTasks>,
    pub(super) hub: Option<HubHandle<InstantClock>>,
}

/// The live hub of one camera's main stream with its byte-budgeted tee, and the pump and ticker tasks. A
/// refusal of the limits (the defaults are valid) turns live off for the camera; recording is unaffected.
pub(super) fn start(id: &CameraId) -> Started {
    let limits = match LiveLimits::new(LiveLimitsInput::default()) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(camera = %id, error = %e, "live is off for the camera: the limits are refused");
            return Started {
                tee: None,
                tasks: None,
                hub: None,
            };
        }
    };
    let (tee, rx) = wardenlens_live::tee(&limits);
    let hub = LiveHub::new(id.clone(), StreamRole::Main, limits, InstantClock::new());
    let handle = hub.handle();
    Started {
        tee: Some(tee),
        tasks: Some(wardenlens_live::spawn_producer(rx, hub)),
        hub: Some(handle),
    }
}
