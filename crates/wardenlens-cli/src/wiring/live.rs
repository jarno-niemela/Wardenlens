//! The live side of one camera's recording path (ADR 0008 section 1, ticket #412).
//!
//! The supervisor sends straight into the recorder's channel, as before #412. The recorder's own thread
//! pulls frames through [`TeedSource`], which offers each one a byte-budgeted copy for the live hub with
//! [`LiveTee::offer`] (`try_acquire` and `try_send`: it never waits) and only then hands the frame on. The
//! recorder can therefore never wait on live or lag out, and the recorder path buffers what it always did.

mod sub;

use std::collections::HashMap;
use std::sync::Arc;

use tokio::task::JoinHandle;
use tokio::time::Instant;
use wardenlens_api::LiveSettings;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::config::Config;
use wardenlens_core::live::{
    ClassifierConfig, ClientClassifier, LiveError, LiveInit, LiveItem, LiveLimits, LiveLimitsInput,
    LiveSource, LiveSubscription, Mode, Stream, SubSessionControl, SubSessionError,
};
use wardenlens_core::video::Frame;
use wardenlens_ingest::{CancelToken, InstantClock, StreamSource, SupervisorConfig};
use wardenlens_live::{HubHandle, LiveHub, LiveTee, ProducerTasks, Subscription};
use wardenlens_recorder::FrameSource;

pub(super) use self::sub::{SubCamera, SubSessions, SubSpec};
use super::within;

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

/// The camera's on-demand sub-stream session actor, or `None` with the one log line that says why there is none.
/// Nothing is connected here: the first live viewer of the sub stream starts the session ([`SubCamera`]).
pub(super) fn spawn_sub<S: StreamSource>(
    id: &CameraId,
    sub: Option<S>,
    limits: Option<&LiveLimits>,
    config: SupervisorConfig,
    cancel: CancelToken,
    seed: u64,
    #[cfg(test)] probe: Option<super::LiveProbe>,
) -> Option<(SubCamera, JoinHandle<()>)> {
    let Some(source) = sub else {
        tracing::info!(camera = %id, "no sub stream registered; live view uses the main stream");
        return None;
    };
    let spec = SubSpec::new(id.clone(), source, *limits?, config, seed, cancel);
    #[cfg(test)]
    let spec = spec.with_probe(probe);
    Some(SubCamera::spawn(spec))
}

/// Waits for a camera's sub-session actor until `deadline`. One that overran is aborted, which drops its
/// session and aborts the session's tasks. `false` if it overran.
pub(super) async fn end_sub(deadline: Instant, id: &CameraId, actor: JoinHandle<()>) -> bool {
    let abort = actor.abort_handle();
    let on_time = within(deadline, actor).await.is_some();
    abort.abort();
    tracing::info!(camera = %id, on_time, "sub session joined at shutdown");
    on_time
}

/// The hubs of every camera that started: the service's one [`LiveSource`] (the router asks it by camera and
/// stream). The main hubs are always on; a sub stream is joined through a lease on the camera's on-demand
/// session ([`SubSessionControl`]).
#[derive(Clone, Default)]
pub(super) struct Hubs {
    main: Arc<HashMap<CameraId, HubHandle<InstantClock>>>,
    sub: SubSessions,
}

impl Hubs {
    pub(super) fn new(
        main: impl IntoIterator<Item = (CameraId, HubHandle<InstantClock>)>,
        sub: SubSessions,
    ) -> Self {
        Self {
            main: Arc::new(main.into_iter().collect()),
            sub,
        }
    }
}

/// A subscription that keeps its sub session's lease for as long as it lives: dropped at the first end, it
/// releases the lease, and the linger timer starts when the last one is gone.
pub(super) struct HubSubscription {
    inner: Subscription,
    _lease: Option<sub::SubLease>,
}

impl LiveSubscription for HubSubscription {
    fn init(&self) -> &LiveInit {
        self.inner.init()
    }

    fn next(&mut self) -> impl Future<Output = LiveItem> + Send {
        LiveSubscription::next(&mut self.inner)
    }
}

impl LiveSource for Hubs {
    type Subscription = HubSubscription;

    async fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> Result<HubSubscription, LiveError> {
        let main = self.main.get(camera).ok_or(LiveError::NoSuchCamera)?;
        match stream {
            Stream::Main => Ok(HubSubscription {
                inner: LiveSource::subscribe(main, camera, stream, mode).await?,
                _lease: None,
            }),
            Stream::Sub => {
                let lease = self.sub.acquire(camera).await.map_err(|e| match e {
                    SubSessionError::NotConfigured => LiveError::NoSuchStream,
                    SubSessionError::ShuttingDown => LiveError::ShuttingDown,
                    // `SubSessionError` is non-exhaustive: a cause added later is a retry-later answer.
                    _ => LiveError::SourceUnavailable,
                })?;
                // The lease is held across the wait for the first keyframe: dropped with this future when
                // the api's subscribe wait runs out, and with the subscription at its end.
                let inner = LiveSource::subscribe(lease.hub(), camera, stream, mode).await?;
                Ok(HubSubscription {
                    inner,
                    _lease: Some(lease),
                })
            }
            // `Stream` is non-exhaustive: a stream added later is not served until it is wired here.
            _ => Err(LiveError::NoSuchStream),
        }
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

/// Gives the router the live route's settings: the hubs as the one live source, the configured client
/// classifier, and a stop signal that fires with the HTTP server's (a live stream then ends `wlnd` 5). Without
/// live limits the router stays as it is and the live route answers `503` (fail closed).
pub(super) fn with_route(
    router: axum::Router,
    config: &Config,
    hubs: Hubs,
    limits: Option<LiveLimits>,
    stop_http: &CancelToken,
) -> axum::Router {
    match settings(config, hubs, limits, stop_signal(stop_http)) {
        Some(settings) => wardenlens_api::with_live(router, settings),
        None => router,
    }
}

/// A signal that fires when `stop_http` is cancelled (detached: it ends with that or with the runtime).
pub(super) fn stop_signal(stop_http: &CancelToken) -> wardenlens_api::ShutdownSignal {
    let (trigger, signal) = wardenlens_api::shutdown_channel();
    let stop = stop_http.clone();
    drop(tokio::spawn(async move {
        stop.cancelled().await;
        trigger.fire();
    }));
    signal
}
