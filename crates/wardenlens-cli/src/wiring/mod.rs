//! The composition root of `wardenlens serve` (ticket #68, ADR 0004 section 9, ADR 0005 sections
//! 6 to 9): everything that does I/O is wired here and nowhere else.
//!
//! **Locks.** The process lock is `wardenlens.lock` next to the index, taken in
//! `commands::serve` before `Index::open` (a second `serve` with the same state directory is
//! refused). [`run`] takes a second exclusive `flock` on `.wardenlens.lock` inside the hot root,
//! so two instances with different state directories over one hot root are refused too (they
//! would run two storage loops on the same files, ADR 0005 section 7). `Index::open`'s own
//! `flock` serialises only openers and is released after the open; `token` and `import` therefore
//! run beside a live `serve` and serialise with it only through that open. There is exactly one
//! [`Index`] per process: it is shared behind [`BackgroundIndex`] (the recorders and the storage
//! loop) and [`SharedIndex`] (the API).
//!
//! **Start-up order** (ADR 0005, the #68 row): the hot root is opened once and locked, the
//! storage loop is built on that handle, the start-up reconciliation probes both volumes and runs
//! the decision table, and only then do the storage thread and the recorders start. A missing,
//! read-only, unmarked or same-filesystem archive starts in `archive_unavailable` mode; a hot root
//! that cannot be opened refuses to start. All of this blocking work runs on the blocking pool and
//! is raced against the stop signal, so a SIGTERM during a long walk exits at once ([`Stopped::Abandoned`]).
//!
//! **Live** (ADR 0008, #302): per camera the recorder's own thread tees each main-stream frame into the
//! camera's main hub, and a camera with a registered sub path also runs a second, separately supervised session
//! (same host, login and Basic opt-in) into a sub hub. The sub session is never recorded and has no link in the
//! status API: its failures are logged by camera id and nothing else, so it cannot touch the main stream's
//! connection state, failure record or recording. The hubs of the cameras that started are the router's one
//! live source (`with_live`), classed by `live.local_networks` and `api.trusted_proxies`; the live WebSocket
//! (#304) will reuse the same settings. Live limits are the validated defaults; the TOML keys of the rest are
//! #598's. Shutdown cancels the sub sessions with the main ones and waits for them inside the same deadline.
//!
//! **Events** (ADR 0007, #315, #783, #784): one event source per camera whose catalogue model lists ONVIF, Baichuan
//! or Dahua CGI events (built in `commands::serve` from the catalogue, never from a camera id), one engine task, a writer to the index, a
//! maintenance task (heartbeat, orphan sweep, retention on the storage tick) and the ports of
//! `GET /api/v1/events`, the event socket and the recap: see [`events`] for the data flow, the failure isolation
//! and the shutdown order. All of it runs in tasks of its own, so a source or the store failing never reaches a
//! camera's recorder, live hub or sub session.
//!
//! **Video analysis** (ADR 0017, #822): one task per camera with a sub stream decodes that stream in a child process
//! and keeps the cell activity of the last seconds; see [`analysis`]. It holds the sub session, asks for it only
//! while the main stream runs, and `analysis.enabled = false` turns all of it off.
//!
//! Per camera: a recorder (on a blocking thread), an ingest supervisor (async), and two small
//! watcher tasks (connection state for the API, a full-volume wake for the storage loop). A camera
//! that cannot be set up is logged by id and skipped; the others run. Decrypted credentials exist
//! only inside the stream sources handed in by the caller (SEC-6).
//!
//! **Shutdown**: the API stops accepting, ingest is cancelled, each recorder drains its queue and
//! flushes and indexes its open segment, the storage thread finishes its tick; all of it within
//! the deadline ([`Tuning::shutdown_deadline`]); then `run` waits, inside the same deadline and for at most
//! [`Tuning::index_drain`], until nothing holds the index any more (`index::close`: a closure, a download
//! thread, an abandoned camera set-up, the login job), so `Clean` means the index is closed. When a part overruns it, [`run`] returns
//! [`ServeError::ShutdownTimeout`] (or, for the index, [`ServeError::IndexBusyAtShutdown`]) and the caller must release the runtime with
//! [`release_runtime_within`], which abandons blocking tasks instead of waiting for them: a tokio runtime
//! dropped normally waits without limit for `spawn_blocking` work (a storage tick of up to 64
//! moves, a recorder stuck in `fsync`). Abandoning a tier move or a `.part` file is crash-safe
//! (ADR 0005 sections 7 and 9: the same state a power cut leaves, repaired at the next start).

mod analysis;
mod backoff_log;
mod events;
mod http;
mod index;
mod judge;
mod limits;
mod live;
mod lock;
mod sessions;
mod status;
mod storage_task;
mod tls;
mod ui;

use std::future::Future;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use wardenlens_api::{
    ClipSettings, EventSettings, EventSocketSettings, with_clips, with_event_socket, with_events,
    with_motion_masks, with_remote_status,
};
use wardenlens_core::camera::{Camera, CameraId};
use wardenlens_core::config::Config;
use wardenlens_core::connection::{Backoff, ConnectionState};
use wardenlens_core::motion::MotionMask;
use wardenlens_core::recording::{RecordingError, SegmentConfig};
use wardenlens_core::time::Timestamp;
use wardenlens_fsutil::RootDir;
use wardenlens_index::{Index, Registration};
use wardenlens_ingest::{
    CancelToken, InstantClock, SplitMixJitter, StreamSource, Supervisor, SupervisorConfig,
};
use wardenlens_recorder::{
    ChannelSource, HoldReason, HotStore, Recorder, RecorderConfig, RecorderHealth, RecorderState,
};
use wardenlens_storage::{
    Reconciled, RequestFiles, Storage, StorageConfig, StorageError, StorageLoop, TickError,
    VolumeUsage,
};

pub(crate) use self::analysis::Tuning as AnalysisTuning;
#[cfg(test)]
pub(crate) use self::events::NoSource;
pub(crate) use self::events::{
    BaichuanEvents, BlockingLookup, CameraEvents, DahuaEvents, EventDriver, EventInput,
    EventInputs, FingerprintKey, FingerprintKeyUnavailable, Hosts, OneAtATime, VendorParts,
};
pub(crate) use self::http::{Accept, ConnectionStats, HttpLimits};
use self::index::{BackgroundIndex, SharedIndex};
pub(crate) use self::limits::raise_nofile_limit;
use self::status::{Directory, Links, Snapshots, track_link};
use self::storage_task::Wake;
#[cfg(test)]
pub(crate) use self::tls::tests as tls_fixtures;
pub(crate) use self::tls::{
    RELOAD_POLL, TlsFileError, TlsFiles, TlsListener, load as load_tls, load_leaf,
};

/// Segment size cap handed to the segmenter (ADR 0005 section 2: 1 GiB).
const MAX_SEGMENT_BYTES: u64 = 1 << 30;
/// How often the storage loop ticks when nothing wakes it earlier.
pub(crate) const STORAGE_INTERVAL: Duration = Duration::from_secs(30);
/// How long shutdown may take (ticket #68: exit 0 within 10 s). **Everything is inside it**, the
/// wait for the last handle on the index too ([`Tuning::index_drain`] is cut to what is left):
/// `Ok(Stopped::Clean)` is never later than this after the signal.
pub(crate) const SHUTDOWN_DEADLINE: Duration = Duration::from_secs(10);

/// One camera to run: what the API shows of it, the source its main stream is read from and, when the camera
/// has a sub stream, the source of that (same credentials and Basic opt-in as the main; never recorded).
pub(crate) struct CameraInput<S> {
    pub(crate) camera: Camera,
    pub(crate) source: S,
    pub(crate) sub: Option<S>,
    /// Which camera and view this is, from the listing that `camera` comes from: what is learned of it is kept under
    /// this. `None`: it is not kept.
    pub(crate) registration: Option<Registration>,
}

/// The hub handles of the cameras that started (a test hook).
#[cfg(test)]
pub(crate) type LiveProbe = Arc<std::sync::Mutex<Vec<wardenlens_live::HubHandle<InstantClock>>>>;

/// What the analysis shows of the cameras that started (a test hook).
#[cfg(test)]
pub(crate) type AnalysisProbe = Arc<std::sync::Mutex<Vec<(CameraId, analysis::View)>>>;

/// Any monotonic clock (a test hook).
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestClock(
    pub(crate) Arc<dyn wardenlens_core::time::MonotonicClock + Send + Sync>,
);

#[cfg(test)]
impl wardenlens_core::time::MonotonicClock for TestClock {
    fn now(&self) -> wardenlens_core::time::MonoMs {
        self.0.now()
    }
}

/// Knobs with production defaults; tests shrink them.
#[derive(Clone)]
pub(crate) struct Tuning {
    pub(crate) storage_interval: Duration,
    pub(crate) shutdown_deadline: Duration,
    /// The most the stop waits, after every task has stopped and inside `shutdown_deadline`,
    /// for the last handle on the index to go ([`INDEX_DRAIN`]).
    pub(crate) index_drain: Duration,
    pub(crate) http: HttpLimits,
    pub(crate) supervisor: SupervisorConfig,
    pub(crate) recorder: RecorderConfig,
    /// The event service's timing (engine tick, writer, retention cadence).
    pub(crate) events: events::Tuning,
    /// Connections served now and at most; read at shutdown.
    pub(crate) stats: ConnectionStats,
    /// The decoder of the video analysis, and its timing.
    pub(crate) analysis: analysis::Tuning,
    /// Test hook: what the analysis shows of each camera is pushed here when it starts.
    #[cfg(test)]
    pub(crate) analysis_probe: Option<AnalysisProbe>,
    /// Test hook: what gives the video of the analysis its arrival times, in place of the clock of the events.
    #[cfg(test)]
    pub(crate) analysis_clock: Option<TestClock>,
    /// Test hook run before each recorder is built (to hold a camera in start-up).
    #[cfg(test)]
    pub(crate) before_recorder: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Test hook: every camera's live hub handle is pushed here when it starts.
    #[cfg(test)]
    pub(crate) live_probe: Option<LiveProbe>,
    /// Test hook: every camera's sub-stream hub handle is pushed here when its session starts.
    #[cfg(test)]
    pub(crate) sub_probe: Option<LiveProbe>,
    /// Test hook: the live limits, most of which have no config key.
    #[cfg(test)]
    pub(crate) live_limits: Option<wardenlens_core::live::LiveLimits>,
    /// Two directories of one filesystem as hot and archive (storage's test switch).
    #[cfg(test)]
    pub(crate) allow_same_filesystem: bool,
    /// Test hook: the UI bundle load never finishes (an injected stall, not a real mount).
    #[cfg(test)]
    pub(crate) stall_ui_load: bool,
}

/// The test hooks of [`Tuning`], as the camera set-up reads them.
#[cfg(test)]
#[derive(Clone)]
struct Hooks {
    before_recorder: Option<Arc<dyn Fn() + Send + Sync>>,
    live_probe: Option<LiveProbe>,
    sub_probe: Option<LiveProbe>,
}

#[cfg(test)]
impl Tuning {
    fn hooks(&self) -> Hooks {
        Hooks {
            before_recorder: self.before_recorder.clone(),
            live_probe: self.live_probe.clone(),
            sub_probe: self.sub_probe.clone(),
        }
    }
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            storage_interval: STORAGE_INTERVAL,
            shutdown_deadline: SHUTDOWN_DEADLINE,
            index_drain: INDEX_DRAIN,
            http: HttpLimits::default(),
            supervisor: SupervisorConfig::default(),
            recorder: RecorderConfig::default(),
            events: events::Tuning::default(),
            stats: ConnectionStats::default(),
            analysis: analysis::Tuning::default(),
            #[cfg(test)]
            analysis_probe: None,
            #[cfg(test)]
            analysis_clock: None,
            #[cfg(test)]
            before_recorder: None,
            #[cfg(test)]
            live_probe: None,
            #[cfg(test)]
            sub_probe: None,
            #[cfg(test)]
            live_limits: None,
            #[cfg(test)]
            allow_same_filesystem: false,
            #[cfg(test)]
            stall_ui_load: false,
        }
    }
}

/// Why the service could not start or did not stop cleanly. Nothing here carries a path, a
/// camera address or a credential.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ServeError {
    /// Another instance holds the lock inside the hot root.
    #[error("another wardenlens instance is using the hot root (it holds its lock)")]
    HotRootLocked,
    /// The lock file inside the hot root cannot be created or locked.
    #[error("the hot root lock cannot be taken")]
    HotRootLock(#[source] lock::LockError),
    /// The storage loop could not be built, or the hot root cannot be opened (the only volume
    /// problem that refuses to start).
    #[error("the storage loop cannot be built")]
    Storage(#[source] StorageError),
    /// The start-up reconciliation could not probe the hot volume.
    #[error("the start-up reconciliation failed")]
    Reconcile(#[source] TickError),
    /// `recording.segment_target_secs` was refused by the segmenter.
    #[error("the segment settings are invalid")]
    Segment(#[source] RecordingError),
    /// A thread could not be started.
    #[error("a service thread could not be started")]
    Thread(#[source] std::io::Error),
    /// The start-up task failed (it panicked).
    #[error("the start-up task failed")]
    Startup,
    /// Some part of the service was still running when the deadline passed.
    #[error("the service did not stop within {0:?}")]
    ShutdownTimeout(Duration),
    /// Every part stopped in time, but a handle on the index was still held when the stop
    /// deadline (or [`Tuning::index_drain`], whichever is first) ended: the index is not closed.
    #[error("the index was still in use when the service stopped")]
    IndexBusyAtShutdown,
}

/// The wall clock, for arrival times and tick times.
pub(crate) fn wall_now() -> Timestamp {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    Timestamp::from_unix_millis(ms)
}

/// The wall clock as the core `Clock` port (frame arrival times).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemClock;

impl wardenlens_core::time::Clock for SystemClock {
    fn now(&self) -> Timestamp {
        wall_now()
    }
}

/// A camera whose tasks are running.
struct Running {
    id: CameraId,
    /// As in [`CameraInput`].
    registration: Option<Registration>,
    supervisor: JoinHandle<()>,
    /// The state of the main stream.
    link: watch::Receiver<ConnectionState>,
    /// The on-demand sub-stream session's handle and actor; `None` for a camera without a sub stream, or with
    /// live off. The actor ends with the service's ingest token and is joined after every main stream.
    sub: Option<(live::SubCamera, JoinHandle<()>)>,
    /// The hub's pump and ticker; `None` when the live limits were refused (the recorder runs regardless). The
    /// pump ends when the recorder's frame source (which owns the tee) is dropped.
    live: Option<wardenlens_live::ProducerTasks>,
    /// Read at shutdown for the log; the router's live source serves subscribers from it.
    live_hub: Option<wardenlens_live::HubHandle<InstantClock>>,
    recorder: JoinHandle<RecorderHealth>,
    /// Wakes the storage loop on `ENOSPC`; ends with the recorder's health channel. Kept here so
    /// that the wiring cannot be dropped without the compiler noticing (see `stop_all`).
    wake_watcher: JoinHandle<()>,
}

/// How a service that did not fail ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stopped {
    /// Started, then stopped on the signal with every part finished in time.
    Clean,
    /// The signal arrived during start-up: nothing was started, and blocking start-up work (a
    /// long reconciliation walk) may still be running. Release the runtime with
    /// [`release_runtime_within`] with `clean = false`.
    Abandoned,
}

/// The most a clean release waits for blocking tasks that are still running (a DNS lookup that
/// ingest started for a camera host, an API index read).
const CLEAN_GRACE: Duration = Duration::from_secs(1);

/// How long a clean release may wait: [`CLEAN_GRACE`], but never more than what is left of the
/// `limit` that started when the stop signal arrived (`signalled`), so that the whole exit stays
/// within the ticket's 10 s. Pure, so it is tested with explicit instants.
pub(crate) fn clean_budget(
    signalled: std::time::Instant,
    limit: Duration,
    now: std::time::Instant,
) -> Duration {
    let remaining = signalled
        .checked_add(limit)
        .map_or(Duration::ZERO, |end| end.saturating_duration_since(now));
    remaining.min(CLEAN_GRACE)
}

/// Releases the runtime after [`run`]; always with `shutdown_timeout`, never a plain drop,
/// because dropping a multi-thread runtime waits without limit for `spawn_blocking` tasks (even
/// after every part stopped in time, a hung `getaddrinfo` would hold the process). A clean stop
/// waits at most `budget` (see [`clean_budget`]) for leftovers; after an overrun or an abandoned
/// start-up it does not wait at all, so the 10 s deadline holds. What is abandoned is crash-safe
/// (see the module docs).
pub(crate) fn release_runtime_within(
    runtime: tokio::runtime::Runtime,
    clean: bool,
    budget: Duration,
) {
    runtime.shutdown_timeout(if clean {
        budget.min(CLEAN_GRACE)
    } else {
        Duration::ZERO
    });
}

/// [`release_runtime_within`] with the full [`CLEAN_GRACE`] (tests).
#[cfg(test)]
pub(crate) fn release_runtime(runtime: tokio::runtime::Runtime, clean: bool) {
    release_runtime_within(runtime, clean, CLEAN_GRACE);
}

/// Aborts a task when dropped.
struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What start-up built before the recorders start.
struct Prepared<U> {
    looper: StorageLoop<BackgroundIndex, wardenlens_storage::RealFs, U>,
    files: RequestFiles,
    /// The hot root, opened once; the storage loop has its own descriptor of the same directory.
    hot: Arc<RootDir>,
    /// Held until the service has stopped.
    _lock: std::fs::File,
    reconciled: Reconciled,
}

/// Opens and locks the hot root, builds the storage loop on it and runs the start-up
/// reconciliation (which probes both volumes first). All of it blocks, so it runs on the blocking
/// pool.
async fn prepare<U: VolumeUsage + Send + 'static>(
    config: &Config,
    index: &BackgroundIndex,
    request: &SharedIndex,
    usage: U,
    tuning: &Tuning,
) -> Result<Prepared<U>, ServeError> {
    let cfg = storage_config(config, tuning);
    let index = index.clone();
    let request = request.clone();
    tokio::task::spawn_blocking(move || {
        let hot_error = |e| ServeError::Storage(StorageError::HotRoot(e));
        let hot = RootDir::open(&cfg.hot_root).map_err(hot_error)?;
        let lock = lock::lock_hot_root(&hot)?;
        let shared = hot.try_clone().map_err(hot_error)?;
        // The downloads read their segment row through the request-path handle (permits, timed
        // lock, a deadline), never through the background handle the loop uses: `open_on`
        // cannot be called without a lookup (#420).
        let (mut looper, files) = Storage::open_on(hot, cfg, index, usage, Arc::new(request))
            .map_err(ServeError::Storage)?;
        let reconciled = looper.reconcile_startup().map_err(ServeError::Reconcile)?;
        Ok(Prepared {
            looper,
            files,
            hot: Arc::new(shared),
            _lock: lock,
            reconciled,
        })
    })
    .await
    .map_err(|_| ServeError::Startup)?
}

/// Runs the service until `shutdown` completes, then stops it in order.
///
/// # Errors
/// [`ServeError`]: a start-up refusal, or a shutdown that overran its deadline (the caller then
/// calls [`release_runtime_within`] with `false`).
pub(crate) async fn run<S, L, U, E>(
    config: &Config,
    index: Index,
    (cameras, event_sources): (Vec<CameraInput<S>>, EventInputs<E>),
    listener: L,
    shutdown: impl Future<Output = ()> + Send + 'static,
    tuning: Tuning,
    usage: U,
) -> Result<Stopped, ServeError>
where
    S: StreamSource,
    L: Accept,
    U: VolumeUsage + Send + 'static,
    E: EventDriver + Send + 'static,
{
    let (stop, _watcher) = stop_token(shutdown);
    let (index, background, session_settings) =
        session_settings(config, index, listener.local_addr(), L::TLS).await?;
    let recorder_config = recorder_config(config, &tuning)?;

    let prepared = tokio::select! {
        biased;
        () = stop.cancelled() => {
            tracing::info!("stopped during start-up; nothing was started");
            return Ok(Stopped::Abandoned);
        }
        p = prepare(config, &background, &index, usage, &tuning) => p?,
    };
    let Prepared {
        looper,
        files,
        hot,
        _lock,
        reconciled,
    } = prepared;
    log_reconciliation(&reconciled);

    let (snapshots_tx, snapshots_rx) = watch::channel(looper.snapshot());
    let storage = storage_task::spawn(looper, tuning.storage_interval, snapshots_tx, wall_now)
        .map_err(ServeError::Thread)?;
    let mono = event_sources.mono;
    let (event_service, event_ports) =
        events::start(&index, event_sources, snapshots_rx.clone(), tuning.events);
    let links = Links::default();
    let cancel = CancelToken::new();
    // The config's validated limits: live, downloads, clips and recaps read this one value, so
    // they share one per-connection media budget (#598). `None` turns live off (none today).
    let live_limits = Some(live_limits(config, &tuning));
    let (running, directory) = start_cameras(
        cameras,
        &Shared {
            hot,
            index: background,
            config: recorder_config,
            supervisor: tuning.supervisor,
            cancel: cancel.clone(),
            stop: stop.clone(),
            links: links.clone(),
            reconciled: &reconciled,
            live_limits,
            #[cfg(test)]
            hooks: tuning.hooks(),
        },
        &storage,
    )
    .await;
    let judged = (&event_service, &index);
    let (analysis, masks) = start_analysis((config, &tuning), &running, mono, judged, &cancel);

    let parts = (session_settings, directory, snapshots_rx);
    let ui = (config.assets_dir(), &tuning);
    let router = router_off_runtime(ui, parts, (&index, &links, &files), &stop).await;
    let stop_http = CancelToken::new();
    let router = layer_routes(
        router,
        (config, &stop_http),
        (event_ports, masks),
        (hubs_of(&running), live_limits),
    );
    let http = tokio::spawn(http::serve(
        listener,
        router,
        tuning.http,
        tuning.stats.clone(),
        stop_http.clone(),
    ));

    stop.cancelled().await;
    tracing::info!("shutting down");
    let parts = Parts {
        running,
        events: event_service,
        analysis,
        storage,
        http,
        stop_http,
        cancel,
    };
    shut_down_and_close(parts, (index, files), &tuning).await
}

/// [`shut_down`], then closes the index: waits for the request-path closures, drops the handles
/// `run` holds (`index`, the request `files`), and waits until no other handle is left either
/// ([`index::close`]). A store call abandoned at the deadline, a download thread opening
/// its file, an abandoned camera set-up and the login job all hold the index past their tasks.
///
/// The whole is inside the one stop deadline (`tuning.shutdown_deadline`, 10 s from the signal):
/// the wait for the index is at most `tuning.index_drain` and never past the deadline. When the
/// index is still held then, the answer is [`ServeError::IndexBusyAtShutdown`] (exit 1), never
/// `Clean`: `Ok(Stopped::Clean)` means that every task has stopped and the index is closed.
async fn shut_down_and_close(
    parts: Parts,
    (index, files): (SharedIndex, RequestFiles),
    tuning: &Tuning,
) -> Result<Stopped, ServeError> {
    // A deadline that cannot be represented is "now": stop as fast as possible.
    let now = Instant::now();
    let deadline = now.checked_add(tuning.shutdown_deadline).unwrap_or(now);
    let stopped = shut_down(parts, deadline, tuning.shutdown_deadline, &tuning.stats).await?;
    // The request files hold a handle on the index (the downloads' segment row).
    drop(files);
    close_index(
        index,
        drain_until(Instant::now(), deadline, tuning.index_drain),
    )
    .await?;
    Ok(stopped)
}

/// How long the index may still be held after every task has stopped: `drain` from `now`, and
/// never past the stop `deadline` (so the exit is never later than the documented 10 s). A
/// `drain` that cannot be represented is "until the deadline" (the longest wait there is).
fn drain_until(now: Instant, deadline: Instant, drain: Duration) -> Instant {
    now.checked_add(drain).map_or(deadline, |t| t.min(deadline))
}

/// Closes `index` by `until` ([`index::close`]); the recorders and the storage thread were
/// joined in `shut_down`, with their handles.
///
/// # Errors
/// [`ServeError::IndexBusyAtShutdown`] when a closure or another handle still holds it then.
async fn close_index(index: SharedIndex, until: Instant) -> Result<(), ServeError> {
    if index::close(index, until).await {
        Ok(())
    } else {
        tracing::error!("the index was still in use at shutdown; it is not closed");
        Err(ServeError::IndexBusyAtShutdown)
    }
}

/// The default of [`Tuning::index_drain`]: how long the stop waits for the index handles still
/// held after every task has stopped (a closure's own deadline is at most 2.5 s, ADR 0009
/// section 7, so this is that plus a margin). Never past the stop deadline.
const INDEX_DRAIN: Duration = Duration::from_secs(3);

/// The signal as a token, so start-up and the running service can both wait on it; the task that
/// turns one into the other ends with the guard.
fn stop_token(shutdown: impl Future<Output = ()> + Send + 'static) -> (CancelToken, AbortOnDrop) {
    let stop = CancelToken::new();
    let watcher = AbortOnDrop(tokio::spawn({
        let stop = stop.clone();
        async move {
            shutdown.await;
            stop.cancel();
        }
    }));
    (stop, watcher)
}

/// The routes that need the running service: the event socket, the events, the masks and the clips (whose recap
/// reads the same events port) and the live route.
fn layer_routes(
    router: axum::Router,
    (config, stop_http): (&Config, &CancelToken),
    (event_ports, masks): (events::Ports, judge::MaskPort),
    (hubs, live_limits): (live::Hubs, Option<wardenlens_core::live::LiveLimits>),
) -> axum::Router {
    let router = with_event_socket(router, event_socket_settings(config, stop_http));
    let router = with_events(
        router,
        EventSettings::new(event_ports.clone()).with_review(event_ports.clone()),
    );
    let router = with_motion_masks(router, masks);
    let router = with_clips(router, clip_settings(config, event_ports));
    // The `remote` field of the health body: no remote-access config exists yet (#380), so it is
    // always `not_configured`.
    let router = with_remote_status(router, status::NoRemote);
    live::with_route(router, config, hubs, live_limits, stop_http)
}

/// Starts the video analysis of the cameras that started, and the judges between it and `events`, which keep what they
/// learn in `index`. A camera that is not analysed has a mask too.
fn start_analysis(
    (config, tuning): (&Config, &Tuning),
    running: &[Running],
    clock: InstantClock,
    (events, index): (&events::Service, &SharedIndex),
    cancel: &CancelToken,
) -> ((analysis::Service, judge::Service), judge::MaskPort) {
    let cameras = running.iter().map(|r| analysis::Input {
        id: r.id.clone(),
        sub: r.sub.as_ref().map(|(sub, _)| sub.clone()),
        main: r.link.clone(),
    });
    let enabled = config.analysis_enabled();
    #[cfg(test)]
    let clock = tuning
        .analysis_clock
        .clone()
        .unwrap_or(TestClock(Arc::new(clock)));
    let service = analysis::start(cameras, enabled, &tuning.analysis, &clock, cancel);
    #[cfg(test)]
    if let Some(probe) = &tuning.analysis_probe {
        let mut probe = probe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        probe.extend(service.views.iter().cloned());
    }
    let masks = judge::Masks::new(index.clone(), events.has_unwritten(), cancel);
    let input = |(camera, view): &(CameraId, analysis::View)| {
        let of = running.iter().find(|r| r.id == *camera);
        let of = of.and_then(|r| r.registration.clone());
        judge::Input {
            camera: camera.clone(),
            view: view.clone(),
            mask: MotionMask::new(),
            home: of.map(|of| (masks.clone(), of)),
        }
    };
    let mut judges = judge::start(service.analysed().map(input), events.judges(), cancel);
    for camera in service.not_analysed() {
        judges.keep(input(camera), cancel);
    }
    let port = judges.port(masks.clone(), events.verdict_counts());
    ((service, judges), port)
}

/// The live source over the cameras that started: their main hubs, and the sub sessions of those with a sub
/// stream.
fn hubs_of(running: &[Running]) -> live::Hubs {
    live::Hubs::new(
        running
            .iter()
            .filter_map(|r| Some((r.id.clone(), r.live_hub.clone()?))),
        live::SubSessions::new(
            running
                .iter()
                .filter_map(|r| Some((r.id.clone(), r.sub.as_ref()?.0.clone()))),
        ),
    )
}

/// The clip route's settings: the configured `clip.*` and `recap.*` caps (#598), the wall clock
/// and the event lister the recap reads (#315), which is the same port `GET /api/v1/events` uses.
fn clip_settings(config: &Config, events: events::Ports) -> ClipSettings {
    clip_limits_settings(config).with_events(events)
}

/// [`clip_settings`] before the events port: the configured caps and the wall clock.
fn clip_limits_settings(config: &Config) -> ClipSettings {
    ClipSettings::new(config.clip_limits(), Arc::new(SystemClock))
}

/// The event WebSocket's settings (ADR 0007 section 9): the configured caps, the wall clock and a
/// stop signal that fires when the HTTP server is asked to stop, so each upgraded socket closes
/// itself with `1001` (`GracefulShutdown::watch` does not see an upgraded socket). A cap that
/// cannot be represented is `0`: fail closed, every upgrade refused.
fn event_socket_settings(config: &Config, stop_http: &CancelToken) -> EventSocketSettings {
    let signal = live::stop_signal(stop_http);
    let cap = |n: u32| usize::try_from(n).unwrap_or(0);
    EventSocketSettings::new(
        cap(config.event_ws_max_connections()),
        cap(config.event_ws_per_principal()),
        signal,
        Arc::new(SystemClock),
    )
}

/// [`build_router`] on the blocking pool: its session part hashes a start-up dummy password
/// (Argon2id, 64 MiB), which must not run on a runtime worker (PERF-3). The router task cannot
/// fail unless it panicked; the recorders already run, so this does not return an error: it
/// stops the service and the one shutdown path ends them (the router is then an empty one).
async fn router_off_runtime(
    ui: (Option<&std::path::Path>, &Tuning),
    (session_settings, cameras, snapshots): (
        sessions::Sessions,
        Vec<Camera>,
        watch::Receiver<wardenlens_core::storage::StorageSnapshot>,
    ),
    (index, links, files): (&SharedIndex, &Links, &RequestFiles),
    stop: &CancelToken,
) -> axum::Router {
    // After the recorders started: a slow or broken bundle never delays or stops recording.
    let ui = ui::load_unless_stopped(stop, ui_bundle(ui.0, ui.1)).await;
    let snapshots = Snapshots::new(snapshots);
    let (index, links, files) = (index.clone(), links.clone(), files.clone());
    let built = tokio::task::spawn_blocking(move || {
        build_router(
            ui,
            session_settings,
            &index,
            &Directory::new(cameras),
            &links,
            &snapshots,
            &files,
        )
    })
    .await;
    built.unwrap_or_else(|_| {
        tracing::error!("the router could not be built; stopping");
        stop.cancel();
        axum::Router::new()
    })
}

/// The recorders' configuration: `tuning`'s with the configured segment size.
fn recorder_config(config: &Config, tuning: &Tuning) -> Result<RecorderConfig, ServeError> {
    let segment = SegmentConfig::new(config.segment_target_secs(), MAX_SEGMENT_BYTES)
        .map_err(ServeError::Segment)?;
    Ok(tuning.recorder.with_segment(segment))
}

/// The settings of the session routes. The CSRF key is created on the first start and read on
/// every start, and the session limits are applied to the stored sessions (blocking, so on the blocking pool); a failure is logged once by
/// `sessions::prepare` and never stops the service.
async fn session_settings(
    config: &Config,
    mut index: Index,
    bound: Option<std::net::SocketAddr>,
    tls: bool,
) -> Result<(SharedIndex, BackgroundIndex, sessions::Sessions), ServeError> {
    let limits_of = config.clone();
    let (index, key) = tokio::task::spawn_blocking(move || {
        let key = sessions::start(&mut index, &limits_of, wall_now());
        (index, key)
    })
    .await
    .map_err(|_| ServeError::Startup)?;
    let listen = bound.unwrap_or_else(|| config.listen());
    let (shared, background) = index::handles(index);
    Ok((
        shared,
        background,
        sessions::prepare(config, listen, tls, key),
    ))
}

/// The live limits of the config, or those of the test hook.
fn live_limits(config: &Config, tuning: &Tuning) -> wardenlens_core::live::LiveLimits {
    #[cfg(test)]
    if let Some(limits) = tuning.live_limits {
        return limits;
    }
    let _ = tuning;
    config.live_limits()
}

/// The bundle load, or a load that never finishes when the test hook says so.
async fn ui_bundle(
    dir: Option<&std::path::Path>,
    tuning: &Tuning,
) -> Option<wardenlens_api::UiAssets> {
    #[cfg(test)]
    if tuning.stall_ui_load {
        std::future::pending::<()>().await;
    }
    let _ = tuning;
    ui::load_for_serve(dir).await
}

/// The API router: the token API, the session routes (or their `503` stand-ins when the key could
/// not be loaded) and the UI when a bundle was loaded, in the one router whose outermost layer is
/// the security-header layer of #288.
fn build_router(
    ui: Option<wardenlens_api::UiAssets>,
    session_settings: sessions::Sessions,
    index: &SharedIndex,
    directory: &Directory,
    links: &Links,
    snapshots: &Snapshots,
    files: &RequestFiles,
) -> axum::Router {
    let (store, recordings) = (Arc::new(index.clone()), index.clone());
    let unavailable = |ui| {
        wardenlens_api::router_with_sessions_unavailable(
            Arc::clone(&store),
            directory.clone(),
            links.clone(),
            snapshots.clone(),
            recordings.clone(),
            files.clone(),
            ui,
        )
    };
    let sessions::Sessions::Ready(settings) = session_settings else {
        return unavailable(ui);
    };
    let bundle = ui.as_ref().map(|u| u.bundle_id().to_owned());
    let ports = wardenlens_api::SessionPorts {
        users: index.clone(),
        sessions: index.clone(),
        config: settings.into_config(bundle),
        clock: Arc::new(SystemClock),
        ui: ui.clone(),
    };
    wardenlens_api::router_with_sessions(
        Arc::clone(&store),
        directory.clone(),
        links.clone(),
        snapshots.clone(),
        recordings.clone(),
        files.clone(),
        ports,
    )
    .unwrap_or_else(|e| {
        sessions::log_disabled(sessions::KeyError::from(e));
        unavailable(ui)
    })
}

/// The running parts that [`shut_down`] stops.
struct Parts {
    running: Vec<Running>,
    events: events::Service,
    analysis: (analysis::Service, judge::Service),
    storage: storage_task::StorageTask,
    http: JoinHandle<()>,
    stop_http: CancelToken,
    cancel: CancelToken,
}

/// Stops every part by `deadline` (`limit` from the signal, for the error).
async fn shut_down(
    parts: Parts,
    deadline: Instant,
    limit: Duration,
    stats: &ConnectionStats,
) -> Result<Stopped, ServeError> {
    parts.stop_http.cancel();
    parts.cancel.cancel();
    // The event service stops beside the recorders, under the same deadline, and is joined after
    // them (see `events` for the order inside it): by then every open event is closed as `restart`
    // and persisted, so the index, which `run` drops after this returns, closes after the last event
    // row. A store that is down cannot cost a recorder its final flush: no recorder waits for it.
    let events = tokio::spawn(parts.events.stop(deadline));
    // The analysis began to stop with the ingest token. Its children die with it.
    let (analysis, judges) = parts.analysis;
    let analysis = tokio::spawn(analysis.stop(deadline));
    let mut on_time = stop_all(parts.running, parts.storage, parts.http, deadline).await;
    on_time &= within(deadline, events).await.unwrap_or(false);
    on_time &= within(deadline, analysis).await.unwrap_or(false);
    // They end by themselves: their reports and the engine are gone. What they learned is saved last, so that it takes no
    // time from a recording or an event.
    on_time &= judges.stop(deadline).await;
    tracing::info!(peak_connections = stats.peak(), "API connections at most");
    if on_time {
        Ok(Stopped::Clean)
    } else {
        Err(ServeError::ShutdownTimeout(limit))
    }
}

/// Counts only: never a name (SEC-6).
fn log_reconciliation(reconciled: &Reconciled) {
    let report = &reconciled.report;
    tracing::info!(
        adopted = report.adopted,
        quarantined = report.quarantined,
        missing = report.missing,
        size_mismatch = report.size_mismatch,
        duplicates_deleted = report.duplicates_deleted,
        foreign_twins = report.foreign_twins,
        unverified = report.unverified,
        archive_unavailable = report.archive_unavailable,
        walk_cap_exceeded = report.walk_cap_exceeded,
        "start-up reconciliation done"
    );
    if report.health_error() {
        tracing::error!("start-up reconciliation reports a health error");
    }
}

/// Starts every camera that can be set up; returns what runs and what the API shows. A camera
/// that fails is logged by id and left out.
async fn start_cameras<S: StreamSource>(
    cameras: Vec<CameraInput<S>>,
    shared: &Shared<'_>,
    storage: &storage_task::StorageTask,
) -> (Vec<Running>, Vec<Camera>) {
    let mut directory = Vec::new();
    let mut running = Vec::new();
    for (position, input) in cameras.into_iter().enumerate() {
        if shared.stop.is_cancelled() {
            tracing::info!("stopped while starting cameras; the rest are not started");
            break;
        }
        let id = input.camera.id().clone();
        let setup = Setup {
            shared,
            wake: storage.waker(),
            seed: u64::try_from(position).unwrap_or(0),
            registration: input.registration,
        };
        if let Ok(r) = setup.start(&id, input.source, input.sub).await {
            running.push(r);
            directory.push(input.camera);
        } else if !shared.stop.is_cancelled() {
            tracing::error!(camera = %id, "camera skipped: its recorder could not be set up");
        }
    }
    tracing::info!(cameras = %running.len(), "recording started");
    (running, directory)
}

/// Waits for every part to stop, in order, until `deadline`. `false` if any part overran it.
async fn stop_all(
    running: Vec<Running>,
    storage: storage_task::StorageTask,
    http: JoinHandle<()>,
    deadline: Instant,
) -> bool {
    let mut on_time = true;
    // Every main stream first (its recorder flushes and indexes the open segment), then the sub sessions: a
    // sub session that cannot stop must not cost any camera its final flush. They all began stopping with the
    // same cancel; this is only the order of the joins under the one deadline.
    let mut subs = Vec::new();
    for r in running {
        on_time &= within(deadline, r.supervisor).await.is_some();
        if let Some(health) = within(deadline, r.recorder).await {
            tracing::info!(
                segments_indexed = health.segments_indexed,
                segments_aborted = health.segments_aborted,
                segments_unindexed = health.segments_unindexed,
                "recorder stopped"
            );
        } else {
            on_time = false;
        }
        // The recorder's source, and the tee in it, is gone: the pump ends and closes the hub.
        if let Some(live) = r.live {
            on_time &= end_live(deadline, live).await;
        }
        if let Some(hub) = r.live_hub {
            tracing::info!(live_hub = ?hub.closed_reason(), "live hub ended");
        }
        subs.extend(r.sub.map(|(_, actor)| (r.id.clone(), actor)));
        // It ends by itself with the recorder's health channel; make sure either way.
        r.wake_watcher.abort();
    }
    for (id, actor) in subs {
        on_time &= live::end_sub(deadline, &id, actor).await;
    }
    let storage_stopped = tokio::task::spawn_blocking(move || storage.stop());
    on_time &= within(deadline, storage_stopped).await.is_some();
    on_time &= within(deadline, http).await.is_some();
    on_time
}

/// Waits for a camera's live pump until `deadline`, then aborts it and the ticker, so that no task outlives the
/// stop. `false` if the pump overran the deadline.
async fn end_live(deadline: Instant, live: wardenlens_live::ProducerTasks) -> bool {
    let pump = live.pump.abort_handle();
    let done = within(deadline, live.pump).await.is_some();
    pump.abort();
    // The ticker ends within a tick of the hub closing; make sure either way.
    live.ticks.abort();
    done
}

/// Awaits `handle` until `deadline`. `None` when it did not finish in time or panicked.
async fn within<T>(deadline: Instant, handle: JoinHandle<T>) -> Option<T> {
    match tokio::time::timeout_at(deadline, handle).await {
        Ok(Ok(v)) => Some(v),
        Ok(Err(_)) => {
            tracing::error!("a service task ended abnormally");
            None
        }
        Err(_) => None,
    }
}

fn storage_config(config: &Config, tuning: &Tuning) -> StorageConfig {
    let actions = usize::try_from(config.max_actions_per_tick()).unwrap_or(usize::MAX);
    let cfg = StorageConfig::new(
        config.hot_root().to_path_buf(),
        config.archive_root().to_path_buf(),
        config.storage_policy(),
    )
    .with_max_actions_per_tick(actions);
    #[cfg(test)]
    let cfg = cfg.with_allow_same_filesystem(tuning.allow_same_filesystem);
    #[cfg(not(test))]
    let _ = tuning;
    cfg
}

/// What every camera's tasks share.
struct Shared<'a> {
    hot: Arc<RootDir>,
    index: BackgroundIndex,
    config: RecorderConfig,
    supervisor: SupervisorConfig,
    cancel: CancelToken,
    links: Links,
    /// The stop signal: a camera that is still being set up when it arrives is not started.
    stop: CancelToken,
    /// Test hook run on the blocking pool before a recorder is built.
    #[cfg(test)]
    hooks: Hooks,
    /// The start-up reconciliation: the newest key it saw per camera is the recorder's seed.
    reconciled: &'a Reconciled,
    /// The live limits; `None` when live is off.
    live_limits: Option<wardenlens_core::live::LiveLimits>,
}

/// What one camera's tasks need.
struct Setup<'a> {
    shared: &'a Shared<'a>,
    wake: Sender<Wake>,
    seed: u64,
    registration: Option<Registration>,
}

impl Setup<'_> {
    /// Builds the recorder first (so a failure leaves nothing running), then the ingest
    /// supervisor and the watchers. The recorder's set-up reads the index and clones a
    /// descriptor, so it runs on the blocking pool. The error is logged here without detail.
    async fn start<S: StreamSource>(
        self,
        id: &CameraId,
        source: S,
        sub: Option<S>,
    ) -> Result<Running, ()> {
        let shared = self.shared;
        let built = {
            let (id, hot, index) = (id.clone(), Arc::clone(&shared.hot), shared.index.clone());
            let (config, newest) = (shared.config, shared.reconciled.newest.get(&id));
            #[cfg(test)]
            let hook = shared.hooks.before_recorder.clone();
            let blocking = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                if let Some(h) = hook {
                    h();
                }
                let root = hot.try_clone().map_err(|e| {
                    tracing::error!(camera = %id, error = %e, "cannot open the hot root for the camera");
                })?;
                Recorder::new(
                    id.clone(),
                    config,
                    HotStore::new(root, id.clone()),
                    index,
                    newest,
                )
                .map_err(|e| tracing::error!(camera = %id, error = %e, "cannot build the recorder"))
            });
            // A set-up that hangs (a busy index) must not hold the stop: abandon it.
            tokio::select! {
                biased;
                () = shared.stop.cancelled() => return Err(()),
                built = blocking => built,
            }
        };
        let Ok(Ok((recorder, health))) = built else {
            return Err(());
        };
        let jitter_seed = self.seed ^ u64::try_from(wall_now().as_unix_millis()).unwrap_or(0);
        let (frames, state, _dropped, supervisor) = Supervisor::spawn_observed(
            source,
            InstantClock::new(),
            Backoff::DEFAULT,
            SplitMixJitter::new(jitter_seed),
            shared.supervisor,
            shared.cancel.clone(),
            backoff_log::observer(id.clone(), shared.links.clone(), wall_now),
        );
        tokio::spawn(track_link(
            id.clone(),
            state.clone(),
            shared.links.clone(),
            wall_now,
        ));
        let sub = self.start_sub(id, sub, jitter_seed);
        let wake_watcher = wire_storage_wake(health, self.wake);
        // The recorder's own thread offers each frame it takes to the live tee, without waiting, before it
        // processes it (ADR 0008 section 1): the supervisor sends straight into the recorder's channel as before.
        let live::Started { tee, tasks, hub } = live::start(id, shared.live_limits.as_ref());
        #[cfg(test)]
        if let (Some(probe), Some(hub)) = (&shared.hooks.live_probe, &hub) {
            probe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(hub.clone());
        }
        let recorder = tokio::task::spawn_blocking(move || {
            recorder.run(live::TeedSource::new(ChannelSource::new(frames), tee))
        });
        Ok(Running {
            id: id.clone(),
            registration: self.registration,
            supervisor,
            link: state,
            sub,
            live: tasks,
            live_hub: hub,
            recorder,
            wake_watcher,
        })
    }
}

impl Setup<'_> {
    /// The camera's on-demand sub-stream session actor (nothing is connected yet), or the one log line that
    /// says it has none. `jitter_seed` is the camera's, mixed with the wall clock like the main session's.
    fn start_sub<S: StreamSource>(
        &self,
        id: &CameraId,
        sub: Option<S>,
        jitter_seed: u64,
    ) -> Option<(live::SubCamera, JoinHandle<()>)> {
        let shared = self.shared;
        live::spawn_sub(
            id,
            sub,
            shared.live_limits.as_ref(),
            shared.supervisor,
            shared.cancel.clone(),
            jitter_seed,
            #[cfg(test)]
            shared.hooks.sub_probe.clone(),
        )
    }
}

/// Whether a recorder in `state` is held off by a full hot volume (`ENOSPC`).
fn state_is_full(state: RecorderState) -> bool {
    state == RecorderState::Held(HoldReason::StorageFull)
}

fn health_is_full(h: &RecorderHealth) -> bool {
    state_is_full(h.state)
}

/// Wakes the storage loop whenever this recorder reports a full hot volume (one wake per rising
/// edge; the interval tick covers a volume that stays full).
fn wire_storage_wake(
    health: watch::Receiver<RecorderHealth>,
    wake: Sender<Wake>,
) -> JoinHandle<()> {
    tokio::spawn(wake_when(health, health_is_full, wake))
}

/// Sends [`Wake::Tick`] each time `wanted` turns true, until the sender of `rx` is gone. One edge
/// is one tick; the interval tick covers a volume that stays full.
pub(crate) async fn wake_when<T: Send + Sync>(
    mut rx: watch::Receiver<T>,
    wanted: impl Fn(&T) -> bool + Send,
    wake: Sender<Wake>,
) {
    let mut was = false;
    loop {
        let now = {
            let value = rx.borrow_and_update();
            wanted(&value)
        };
        if now && !was && wake.send(Wake::Tick).is_err() {
            break;
        }
        was = now;
        if rx.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests;
