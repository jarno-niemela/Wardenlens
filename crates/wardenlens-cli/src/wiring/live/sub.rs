//! The on-demand sub-stream session of one camera (ADR 0008 section 1, ticket #302).
//!
//! Nothing is opened at start-up. The first live subscriber of the camera's sub stream acquires a
//! [`SubLease`], which makes the camera's actor start a session: a supervised connection (own supervisor, own
//! tee, own hub; same host, login and Basic opt-in as the main stream, never recorded, no link in the status
//! API). The last lease's release starts the `live.sub_linger_secs` timer; a lease acquired during the linger
//! cancels it, and at its end the session stops. The next viewer starts a **new** session with a new hub, so no
//! stale window is ever served.
//!
//! The video analysis (ADR 0017 section 1) holds a lease too, for as long as it gets video. It is no viewer:
//! its release does not start the linger time, but does not cut that of a viewer who has just left either. Its
//! lease also tells why the camera gives no video ([`SubFault`]), so that it can stop asking.
//!
//! * **No leak.** The lease travels in the reply of the acquire request itself, so a requester that gave up
//!   before the reply (the subscribe wait ran out) drops it and the release reaches the actor like any other.
//!   The release is an unbounded send from `Drop`: it never waits and never fails while the actor lives.
//! * **A viewer that arrives while the session connects** waits on the hub, as for the main hub (bounded by the
//!   api's subscribe wait).
//! * **Shutdown** (the service's ingest token) ends the session wherever the actor is: connecting, streaming
//!   or lingering. The actor's task is what `stop_all` joins, inside the shutdown deadline; one that overran is
//!   aborted, which drops the session, which aborts its tasks.
//! * **The source** is shared behind a mutex between successive sessions (a supervisor consumes its source),
//!   and dropped, with its credential, when the actor ends.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use wardenlens_core::camera::CameraId;
use wardenlens_core::catalogue::StreamRole;
use wardenlens_core::connection::Backoff;
use wardenlens_core::live::{LiveLimits, SubSessionControl, SubSessionError};
use wardenlens_ingest::{
    CancelToken, ConnectionNotice, IngestError, InstantClock, SplitMixJitter, StreamSource,
    Supervisor, SupervisorConfig,
};
use wardenlens_live::{HubHandle, LiveHub, ProducerTasks};

use crate::wiring::backoff_log::{LogGate, kind_name};

/// Salt of the sub session's jitter seed, so it does not retry in step with the main session.
const SUB_SEED_SALT: u64 = 0x5b5b_5b5b_5b5b_5b5b;

/// What one camera's actor needs.
pub(in crate::wiring) struct SubSpec<S> {
    id: CameraId,
    source: Arc<Mutex<S>>,
    limits: LiveLimits,
    config: SupervisorConfig,
    /// The camera's jitter seed, already mixed with the wall clock (the main session's own).
    seed: u64,
    /// The service's ingest token: the same stop as the main sessions.
    cancel: CancelToken,
    /// Test hook: every session's hub is pushed here as it starts.
    #[cfg(test)]
    probe: Option<crate::wiring::LiveProbe>,
}

impl<S: StreamSource> SubSpec<S> {
    pub(in crate::wiring) fn new(
        id: CameraId,
        source: S,
        limits: LiveLimits,
        config: SupervisorConfig,
        seed: u64,
        cancel: CancelToken,
    ) -> Self {
        Self {
            id,
            source: Arc::new(Mutex::new(source)),
            limits,
            config,
            seed,
            cancel,
            #[cfg(test)]
            probe: None,
        }
    }
}

#[cfg(test)]
impl<S> SubSpec<S> {
    pub(in crate::wiring) fn with_probe(mut self, probe: Option<crate::wiring::LiveProbe>) -> Self {
        self.probe = probe;
        self
    }
}

/// Who wants the sub stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::wiring) enum Holder {
    Viewer,
    Analysis,
}

/// Why the latest attempt to open the sub stream failed, if the camera said it in a way that a quick retry does
/// not mend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::wiring) enum SubFault {
    /// The video is not H.264.
    Codec,
    /// The camera refused the login.
    Login,
    /// The camera answered with another error status, for example because it has no room for a second session.
    Refused,
}

impl SubFault {
    fn of(error: IngestError) -> Option<Self> {
        match error {
            IngestError::UnsupportedCodec => Some(Self::Codec),
            IngestError::AuthRejected | IngestError::BasicAuthRefused => Some(Self::Login),
            IngestError::Rejected(_) => Some(Self::Refused),
            _ => None,
        }
    }
}

enum Cmd {
    Acquire(Holder, oneshot::Sender<SubLease>),
    Release(Holder),
}

/// The right to keep a camera's sub session up: released on drop. It also carries the session's hub, which a
/// subscriber joins.
pub(in crate::wiring) struct SubLease {
    hub: HubHandle<InstantClock>,
    holder: Holder,
    fault: watch::Receiver<Option<SubFault>>,
    release: mpsc::UnboundedSender<Cmd>,
}

impl SubLease {
    pub(in crate::wiring) const fn hub(&self) -> &HubHandle<InstantClock> {
        &self.hub
    }

    /// Why the latest attempt to open the stream failed; `None` again when one succeeds.
    pub(in crate::wiring) fn fault(&self) -> watch::Receiver<Option<SubFault>> {
        self.fault.clone()
    }
}

impl Drop for SubLease {
    fn drop(&mut self) {
        // The actor ending is the only way this fails, and then there is nothing left to release.
        let _ = self.release.send(Cmd::Release(self.holder));
    }
}

/// The handle of one camera's actor.
#[derive(Clone)]
pub(in crate::wiring) struct SubCamera {
    cmd: mpsc::UnboundedSender<Cmd>,
    #[cfg(test)]
    leases: Arc<AtomicUsize>,
}

impl SubCamera {
    /// Starts the camera's actor. Nothing is connected until the first [`SubCamera::acquire`].
    pub(in crate::wiring) fn spawn<S: StreamSource>(spec: SubSpec<S>) -> (Self, JoinHandle<()>) {
        let (cmd, rx) = mpsc::unbounded_channel();
        let leases = Arc::new(AtomicUsize::new(0));
        let me = Self {
            cmd: cmd.clone(),
            #[cfg(test)]
            leases: Arc::clone(&leases),
        };
        (me, tokio::spawn(run(spec, rx, cmd, leases)))
    }

    /// Starts (or joins) the session for a viewer and counts a lease.
    ///
    /// # Errors
    /// [`SubSessionError::ShuttingDown`] once the actor has ended or is ending.
    pub(in crate::wiring) async fn acquire(&self) -> Result<SubLease, SubSessionError> {
        self.acquire_for(Holder::Viewer).await
    }

    /// As [`SubCamera::acquire`], for any holder.
    ///
    /// # Errors
    /// As [`SubCamera::acquire`].
    pub(in crate::wiring) async fn acquire_for(
        &self,
        holder: Holder,
    ) -> Result<SubLease, SubSessionError> {
        let (reply, answer) = oneshot::channel();
        self.cmd
            .send(Cmd::Acquire(holder, reply))
            .map_err(|_| SubSessionError::ShuttingDown)?;
        answer.await.map_err(|_| SubSessionError::ShuttingDown)
    }

    /// Leases held now (a test probe).
    #[cfg(test)]
    pub(in crate::wiring) fn leases(&self) -> usize {
        self.leases.load(Ordering::SeqCst)
    }
}

/// The sub sessions of every camera that has a sub path, as the core port.
#[derive(Clone, Default)]
pub(in crate::wiring) struct SubSessions(Arc<HashMap<CameraId, SubCamera>>);

impl SubSessions {
    pub(in crate::wiring) fn new(cameras: impl IntoIterator<Item = (CameraId, SubCamera)>) -> Self {
        Self(Arc::new(cameras.into_iter().collect()))
    }
}

impl SubSessionControl for SubSessions {
    type SubLease = SubLease;

    async fn acquire(&self, camera: &CameraId) -> Result<SubLease, SubSessionError> {
        self.0
            .get(camera)
            .ok_or(SubSessionError::NotConfigured)?
            .acquire()
            .await
    }
}

/// A source shared between successive sessions: a supervisor consumes its source, the actor keeps it.
struct Shared<S> {
    source: Arc<Mutex<S>>,
    fault: watch::Sender<Option<SubFault>>,
}

impl<S: StreamSource> StreamSource for Shared<S> {
    type Stream = S::Stream;

    fn open(
        &mut self,
        idle_timeout: std::time::Duration,
    ) -> impl Future<Output = Result<S::Stream, IngestError>> + Send {
        let (source, fault) = (Arc::clone(&self.source), self.fault.clone());
        async move {
            let opened = source.lock().await.open(idle_timeout).await;
            fault.send_replace(opened.as_ref().err().copied().and_then(SubFault::of));
            opened
        }
    }
}

/// One running sub session. Dropping it aborts every task of it.
struct Session {
    token: CancelToken,
    supervisor: JoinHandle<()>,
    /// Moves the supervisor's frames into the tee; ends when the supervisor does.
    feeder: JoinHandle<()>,
    tasks: ProducerTasks,
    hub: HubHandle<InstantClock>,
    fault: watch::Receiver<Option<SubFault>>,
}

impl Session {
    fn start<S: StreamSource>(spec: &SubSpec<S>, seed: u64) -> Self {
        let (mut tee, rx) = wardenlens_live::tee(&spec.limits);
        let hub = LiveHub::new(
            spec.id.clone(),
            StreamRole::Sub,
            spec.limits,
            InstantClock::new(),
        );
        let handle = hub.handle();
        let token = CancelToken::new();
        let (fault, fault_rx) = watch::channel(None);
        let source = Shared {
            source: Arc::clone(&spec.source),
            fault,
        };
        // Nothing reads the sub stream's link state: the status API shows the main stream's only.
        let (mut frames, _state, _dropped, supervisor) = Supervisor::spawn_observed(
            source,
            InstantClock::new(),
            Backoff::DEFAULT,
            SplitMixJitter::new(seed),
            spec.config,
            token.clone(),
            observer(spec.id.clone()),
        );
        let feeder = tokio::spawn(async move {
            while let Some(frame) = frames.recv().await {
                tee.offer(&frame);
            }
        });
        Self {
            token,
            supervisor,
            feeder,
            tasks: wardenlens_live::spawn_producer(rx, hub),
            hub: handle,
            fault: fault_rx,
        }
    }

    /// Cancels the session and waits for its tasks.
    async fn stop(mut self) {
        self.token.cancel();
        let _ = (&mut self.supervisor).await;
        let _ = (&mut self.feeder).await;
        let _ = (&mut self.tasks.pump).await;
        self.tasks.ticks.abort();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.token.cancel();
        self.supervisor.abort();
        self.feeder.abort();
        self.tasks.pump.abort();
        self.tasks.ticks.abort();
    }
}

/// Logs a failing sub session at most as often as the main one (camera id, kind, attempt: no host or error text), and
/// records nothing for the API. A recovery does not reset the limit: the analysis may hold the session for days, and a
/// camera that comes and goes all the time must not write a line each time.
fn observer(camera: CameraId) -> impl FnMut(ConnectionNotice) + Send + 'static {
    let mut gate = LogGate::default();
    move |notice| {
        if let ConnectionNotice::Failed(note) = notice
            && let Some(held_back) = gate.admit(note.kind, note.at)
        {
            tracing::warn!(
                camera = %camera,
                stream = "sub",
                kind = kind_name(note.kind),
                attempt = note.attempt,
                held_back,
                "sub stream connection failed: retrying with backoff"
            );
        }
    }
}

/// The camera's actor: one session at a time, started by the first lease and stopped when the last one is
/// released, but not before `sub_linger_secs` after the last viewer left.
async fn run<S: StreamSource>(
    spec: SubSpec<S>,
    mut commands: mpsc::UnboundedReceiver<Cmd>,
    handle: mpsc::UnboundedSender<Cmd>,
    leases: Arc<AtomicUsize>,
) {
    let linger = std::time::Duration::from_secs(u64::from(spec.limits.sub_linger_secs()));
    let seed = spec.seed ^ SUB_SEED_SALT;
    let mut session: Option<Session> = None;
    let mut stop_at: Option<Instant> = None;
    let mut linger_until = Instant::now();
    // Whether a viewer had the session. The analysis starts and ends many on an unsteady camera, and says itself what is wrong.
    let mut had_viewer = false;
    loop {
        let linger_over = async {
            match stop_at {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = spec.cancel.cancelled() => break,
            () = linger_over => {
                stop_at = None;
                if let Some(s) = session.take() {
                    if std::mem::take(&mut had_viewer) {
                        tracing::info!(camera = %spec.id, "sub session stopped: nobody needs it");
                    } else {
                        tracing::debug!(camera = %spec.id, "sub session of the analysis stopped");
                    }
                    s.stop().await;
                }
            }
            cmd = commands.recv() => match cmd {
                None => break,
                Some(Cmd::Acquire(holder, reply)) => {
                    stop_at = None;
                    if holder == Holder::Viewer && !std::mem::replace(&mut had_viewer, true) {
                        tracing::info!(camera = %spec.id, joined = session.is_some(), "sub session has its first viewer");
                    }
                    if session.is_none() {
                        tracing::debug!(camera = %spec.id, first = ?holder, "sub session started");
                        let started = Session::start(&spec, seed);
                        #[cfg(test)]
                        if let Some(probe) = &spec.probe {
                            probe
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(started.hub.clone());
                        }
                        session = Some(started);
                    }
                    if let Some(s) = &session {
                        leases.fetch_add(1, Ordering::SeqCst);
                        // A requester that is gone drops the lease, which sends its release.
                        let _ = reply.send(SubLease {
                            hub: match holder {
                                Holder::Viewer => s.hub.clone(),
                                Holder::Analysis => s.hub.in_process(),
                            },
                            holder,
                            fault: s.fault.clone(),
                            release: handle.clone(),
                        });
                    }
                }
                Some(Cmd::Release(holder)) => {
                    let now = Instant::now();
                    if holder == Holder::Viewer {
                        linger_until = now.checked_add(linger).unwrap_or(now);
                    }
                    let left = leases.fetch_sub(1, Ordering::SeqCst).saturating_sub(1);
                    if left == 0 && session.is_some() {
                        stop_at = Some(linger_until.max(now));
                    }
                }
            },
        }
    }
    if let Some(s) = session {
        s.stop().await;
    }
}
