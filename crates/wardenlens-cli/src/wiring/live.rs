//! The live side of one camera's recording path (ADR 0008 section 1, ticket #412).
//!
//! The supervisor sends straight into the recorder's channel, as before #412. The recorder's own thread
//! pulls frames through [`TeedSource`], which offers each one a byte-budgeted copy for the live hub with
//! [`LiveTee::offer`] (`try_acquire` and `try_send`: it never waits) and only then hands the frame on. The
//! recorder can therefore never wait on live or lag out, and the recorder path buffers what it always did.

use std::collections::HashMap;
use std::sync::Arc;

use tokio::task::JoinHandle;
use wardenlens_api::LiveSettings;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::config::Config;
use wardenlens_core::connection::Backoff;
use wardenlens_core::live::{
    ClassifierConfig, ClientClassifier, LiveError, LiveLimits, LiveLimitsInput, LiveSource, Mode,
    Stream,
};
use wardenlens_core::video::Frame;
use wardenlens_ingest::{
    CancelToken, ConnectionNotice, InstantClock, SplitMixJitter, StreamSource, Supervisor,
    SupervisorConfig,
};
use wardenlens_live::{HubHandle, LiveHub, LiveTee, ProducerTasks, Subscription};
use wardenlens_recorder::FrameSource;

use super::backoff_log::{LogGate, kind_name};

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

/// The live limits every hub of the service uses: the validated defaults. A refusal (the defaults are valid)
/// turns live off for the whole service and is logged once; recording is unaffected.
pub(super) fn limits() -> Option<LiveLimits> {
    match LiveLimits::new(LiveLimitsInput::default()) {
        Ok(l) => Some(l),
        Err(e) => {
            tracing::error!(error = %e, "live is off: the limits are refused");
            None
        }
    }
}

/// What [`start`] made for one camera.
pub(super) struct Started {
    pub(super) tee: Option<LiveTee>,
    pub(super) tasks: Option<ProducerTasks>,
    pub(super) hub: Option<HubHandle<InstantClock>>,
}

/// The live hub of one camera's main stream with its byte-budgeted tee, and the pump and ticker tasks. With no
/// limits (`None`, live is off) the camera records and has no hub.
pub(super) fn start(id: &CameraId, limits: Option<&LiveLimits>) -> Started {
    let Some(limits) = limits else {
        return Started {
            tee: None,
            tasks: None,
            hub: None,
        };
    };
    let (tee, rx) = wardenlens_live::tee(limits);
    let hub = LiveHub::new(id.clone(), StreamRole::Main, *limits, InstantClock::new());
    let handle = hub.handle();
    Started {
        tee: Some(tee),
        tasks: Some(wardenlens_live::spawn_producer(rx, hub)),
        hub: Some(handle),
    }
}

/// One camera's sub-stream session (ADR 0008 section 1): its own supervisor and its own hub. The sub stream is
/// never recorded and its connection state never reaches the camera's status: nothing here touches the main
/// stream's supervisor, link or recorder.
pub(super) struct SubStarted {
    pub(super) supervisor: JoinHandle<()>,
    /// Moves the supervisor's frames into the tee; ends when the supervisor does.
    pub(super) feeder: JoinHandle<()>,
    pub(super) tasks: ProducerTasks,
    pub(super) hub: HubHandle<InstantClock>,
}

/// Salt of the sub session's jitter seed, so it does not retry in step with the main session.
const SUB_SEED_SALT: u64 = 0x5b5b_5b5b_5b5b_5b5b;

/// Starts the sub-stream session of `id` from `source` into a new hub. `cancel` is the service's ingest token:
/// the same stop and the same deadline as the main sessions.
pub(super) fn start_sub<S: StreamSource>(
    id: &CameraId,
    source: S,
    limits: &LiveLimits,
    config: SupervisorConfig,
    cancel: CancelToken,
    seed: u64,
) -> SubStarted {
    let (mut tee, rx) = wardenlens_live::tee(limits);
    let hub = LiveHub::new(id.clone(), StreamRole::Sub, *limits, InstantClock::new());
    let handle = hub.handle();
    let (mut frames, state, _dropped, supervisor) = Supervisor::spawn_observed(
        source,
        InstantClock::new(),
        Backoff::DEFAULT,
        SplitMixJitter::new(seed ^ SUB_SEED_SALT),
        config,
        cancel,
        sub_observer(id.clone()),
    );
    // Nothing reads the sub stream's link state: the status API shows the main stream's only.
    drop(state);
    let feeder = tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            tee.offer(&frame);
        }
    });
    SubStarted {
        supervisor,
        feeder,
        tasks: wardenlens_live::spawn_producer(rx, hub),
        hub: handle,
    }
}

/// Logs a failing sub session with the same rate limit as the main one (camera id, kind, attempt: no host or
/// error text), and records nothing for the API.
fn sub_observer(camera: CameraId) -> impl FnMut(ConnectionNotice) + Send + 'static {
    let mut gate = LogGate::default();
    move |notice| match notice {
        ConnectionNotice::Failed(note) => {
            if let Some(held_back) = gate.admit(note.kind, note.at) {
                tracing::warn!(
                    camera = %camera,
                    stream = "sub",
                    kind = kind_name(note.kind),
                    attempt = note.attempt,
                    held_back,
                    "sub stream connection failed, backing off; the main stream is unaffected"
                );
            }
        }
        ConnectionNotice::Recovered => gate.reset(),
        _ => {}
    }
}

/// The hubs of every camera that started: the service's one [`LiveSource`] (the router asks it by camera and
/// stream).
#[derive(Clone, Default)]
pub(super) struct Hubs(Arc<HashMap<CameraId, CameraHubs>>);

struct CameraHubs {
    main: HubHandle<InstantClock>,
    sub: Option<HubHandle<InstantClock>>,
}

impl Hubs {
    pub(super) fn new(
        hubs: impl IntoIterator<
            Item = (
                CameraId,
                HubHandle<InstantClock>,
                Option<HubHandle<InstantClock>>,
            ),
        >,
    ) -> Self {
        Self(Arc::new(
            hubs.into_iter()
                .map(|(id, main, sub)| (id, CameraHubs { main, sub }))
                .collect(),
        ))
    }
}

impl LiveSource for Hubs {
    type Subscription = Subscription;

    async fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> Result<Subscription, LiveError> {
        let hubs = self.0.get(camera).ok_or(LiveError::NoSuchCamera)?;
        let hub = match stream {
            Stream::Main => &hubs.main,
            Stream::Sub => hubs.sub.as_ref().ok_or(LiveError::NoSuchStream)?,
            // `Stream` is non-exhaustive: a stream added later is not served until it is wired here.
            _ => return Err(LiveError::NoSuchStream),
        };
        LiveSource::subscribe(hub, camera, stream, mode).await
    }
}

/// The client classifier from `live.local_networks`, the default tailnet prefixes and `api.trusted_proxies`
/// (ADR 0008 section 8). The tailnet list has no config key: it is the classifier's default.
pub(super) fn classifier(config: &Config) -> ClientClassifier {
    ClientClassifier::new(ClassifierConfig {
        local_networks: config.local_networks().to_vec(),
        trusted_proxies: config.trusted_proxies().to_vec(),
        ..ClassifierConfig::default()
    })
}

/// The live route's settings over `hubs`, with the config's classifier. `None` when live is off.
pub(super) fn settings(
    config: &Config,
    hubs: Hubs,
    limits: Option<LiveLimits>,
    shutdown: wardenlens_api::ShutdownSignal,
) -> Option<LiveSettings> {
    Some(LiveSettings::new(hubs, limits?, shutdown).with_classifier(classifier(config)))
}
