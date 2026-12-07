//! #302: the on-demand sub session's lease (ADR 0008 section 1), on paused time. The session starts at the first
//! lease, is kept while any lease lives, stops `live.sub_linger_secs` after the last release, and a lease
//! taken during the linger cancels the stop. Nothing here sleeps: the clock is the runtime's paused one.

use std::sync::atomic::Ordering;

use wardenlens_core::live::{
    LiveError, LiveLimits, LiveLimitsInput, LiveSource, Mode, Stream, SubSessionError,
};
use wardenlens_ingest::{CancelToken, InstantClock, SupervisorConfig};

use super::super::live::{Hubs, SubCamera, SubSessions, SubSpec, end_sub};
use super::live_302::{Counters, Script, Src};
use super::*;

const LINGER: Duration = Duration::from_secs(10);

/// Lets every ready task run, without moving the clock.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

struct Fixture {
    cam: SubCamera,
    actor: JoinHandle<()>,
    counters: Counters,
    /// Every session's hub, in order of starting.
    sessions: super::super::LiveProbe,
    cancel: CancelToken,
}

impl Fixture {
    fn new(script: Script) -> Self {
        let (src, counters) = Src::new(script);
        let limits = LiveLimits::new(LiveLimitsInput {
            sub_linger_secs: u32::try_from(LINGER.as_secs()).unwrap(),
            ..LiveLimitsInput::default()
        })
        .unwrap();
        let mut config = SupervisorConfig::default();
        // Far beyond every advance below: the idle reconnect never fires.
        config.idle_timeout = Duration::from_hours(24);
        let cancel = CancelToken::new();
        let sessions: super::super::LiveProbe = Arc::default();
        let spec = SubSpec::new(
            CameraId::new("cam-ok").unwrap(),
            src,
            limits,
            config,
            7,
            cancel.clone(),
        )
        .with_probe(Some(Arc::clone(&sessions)));
        let (cam, actor) = SubCamera::spawn(spec);
        Self {
            cam,
            actor,
            counters,
            sessions,
            cancel,
        }
    }

    fn opens(&self) -> usize {
        self.counters.opens.load(Ordering::SeqCst)
    }

    fn started(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// Whether the session number `n` (from 0) has been stopped: its hub closed when its pump ended.
    fn stopped(&self, n: usize) -> bool {
        self.sessions.lock().unwrap()[n].closed_reason().is_some()
    }
}

/// Not opened while nobody watches, however long that is.
#[tokio::test(start_paused = true)]
async fn nothing_is_opened_while_nobody_watches() {
    let f = Fixture::new(Script::Idle);
    settle().await;
    tokio::time::advance(Duration::from_secs(3600)).await;
    settle().await;
    assert_eq!((f.opens(), f.started()), (0, 0));
    assert_eq!(f.cam.leases(), 0);
}

/// The first viewer opens the session; a second one joins it (one open, one hub, two leases).
#[tokio::test(start_paused = true)]
async fn the_first_viewer_opens_the_session_and_the_next_joins_it() {
    let f = Fixture::new(Script::Idle);
    let a = f.cam.acquire().await.unwrap();
    settle().await;
    assert_eq!((f.opens(), f.started(), f.cam.leases()), (1, 1, 1));
    let b = f.cam.acquire().await.unwrap();
    settle().await;
    assert_eq!((f.opens(), f.started(), f.cam.leases()), (1, 1, 2));
    drop((a, b));
}

/// The session is kept while any lease lives, however long, and stops exactly `LINGER` after the last release:
/// not a millisecond before.
#[tokio::test(start_paused = true)]
async fn the_session_stops_exactly_at_the_linger_after_the_last_release() {
    let f = Fixture::new(Script::Idle);
    let a = f.cam.acquire().await.unwrap();
    let b = f.cam.acquire().await.unwrap();
    settle().await;
    drop(a);
    settle().await;
    // One lease left: far past the linger, still up.
    tokio::time::advance(LINGER * 5).await;
    settle().await;
    assert!(!f.stopped(0), "stopped with a lease still held");
    assert_eq!(f.cam.leases(), 1);
    drop(b);
    settle().await;
    assert_eq!(f.cam.leases(), 0);
    tokio::time::advance(LINGER.checked_sub(Duration::from_millis(1)).unwrap()).await;
    settle().await;
    assert!(!f.stopped(0), "stopped a millisecond before the linger");
    assert_eq!(f.counters.streams_dropped.load(Ordering::SeqCst), 0);
    tokio::time::advance(Duration::from_millis(1)).await;
    settle().await;
    assert!(f.stopped(0), "not stopped at the linger");
    assert_eq!(f.counters.streams_dropped.load(Ordering::SeqCst), 1);
}

/// A viewer during the linger cancels the stop: the same session, still one open; the linger then runs from the
/// new last release, not from the first.
#[tokio::test(start_paused = true)]
async fn a_viewer_during_the_linger_cancels_the_stop() {
    let f = Fixture::new(Script::Idle);
    drop(f.cam.acquire().await.unwrap());
    settle().await;
    tokio::time::advance(LINGER.checked_sub(Duration::from_secs(1)).unwrap()).await;
    settle().await;
    let again = f.cam.acquire().await.unwrap();
    settle().await;
    // Past the first linger's end, and well past: the session lives.
    tokio::time::advance(LINGER * 3).await;
    settle().await;
    assert!(!f.stopped(0));
    assert_eq!((f.opens(), f.started()), (1, 1), "the same session");
    drop(again);
    settle().await;
    tokio::time::advance(LINGER.checked_sub(Duration::from_millis(1)).unwrap()).await;
    settle().await;
    assert!(!f.stopped(0), "the linger restarted from the last release");
    tokio::time::advance(Duration::from_millis(1)).await;
    settle().await;
    assert!(f.stopped(0));
}

/// After a stop the next viewer starts a new session with a new hub (no stale window is served).
#[tokio::test(start_paused = true)]
async fn a_viewer_after_the_stop_starts_a_new_session_and_hub() {
    let f = Fixture::new(Script::Idle);
    drop(f.cam.acquire().await.unwrap());
    settle().await;
    tokio::time::advance(LINGER).await;
    settle().await;
    assert!(f.stopped(0));
    let lease = f.cam.acquire().await.unwrap();
    settle().await;
    assert_eq!((f.opens(), f.started()), (2, 2));
    assert!(f.stopped(0) && !f.stopped(1), "the old hub stays closed");
    assert!(lease.hub().closed_reason().is_none());
}

/// A requester that gives up before the reply (zero wait) leaks nothing: the lease in the reply is dropped
/// with it, the count returns to zero and the linger stops the session.
#[tokio::test(start_paused = true)]
async fn an_acquire_that_is_given_up_leaks_no_lease() {
    let f = Fixture::new(Script::Idle);
    let given_up = tokio::time::timeout(Duration::ZERO, f.cam.acquire()).await;
    assert!(given_up.is_err(), "the wait must run out before the reply");
    settle().await;
    assert_eq!(f.cam.leases(), 0, "a lease leaked");
    tokio::time::advance(LINGER).await;
    settle().await;
    assert!(f.stopped(0));
}

/// A viewer whose wait for media runs out (the camera never connects) drops its lease with its subscribe
/// future: through the real `Hubs`, the count is back to zero and the session lingers out.
#[tokio::test(start_paused = true)]
async fn a_failing_open_leaks_no_lease() {
    let f = Fixture::new(Script::Fails);
    let id = CameraId::new("cam-ok").unwrap();
    let (main, _rx) = {
        let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
        let hub = wardenlens_live::LiveHub::new(
            id.clone(),
            wardenlens_core::catalogue::StreamRole::Main,
            limits,
            InstantClock::new(),
        );
        (hub.handle(), hub)
    };
    let hubs = Hubs::new(
        [(id.clone(), main)],
        SubSessions::new([(id.clone(), f.cam.clone())]),
    );
    let waited = tokio::time::timeout(
        Duration::from_secs(8),
        LiveSource::subscribe(&hubs, &id, Stream::Sub, Mode::All),
    )
    .await;
    assert!(
        waited.is_err(),
        "the camera never delivers: the wait runs out"
    );
    settle().await;
    assert!(f.opens() >= 1, "the session was tried");
    assert_eq!(f.cam.leases(), 0, "a lease leaked");
    tokio::time::advance(LINGER).await;
    settle().await;
    assert!(f.stopped(0), "the idle session was left running");
}

/// The camera's sub control through the core port: a camera with no sub session is `NotConfigured`.
#[tokio::test(start_paused = true)]
async fn the_port_refuses_a_camera_without_a_sub_session() {
    use wardenlens_core::live::SubSessionControl;
    let f = Fixture::new(Script::Idle);
    let sessions = SubSessions::new([(CameraId::new("cam-ok").unwrap(), f.cam.clone())]);
    let plain = CameraId::new("plain").unwrap();
    assert_eq!(
        sessions.acquire(&plain).await.err(),
        Some(SubSessionError::NotConfigured)
    );
    assert!(
        sessions
            .acquire(&CameraId::new("cam-ok").unwrap())
            .await
            .is_ok()
    );
    // And through the source: an unknown camera is `NoSuchCamera`, a camera without a sub is `NoSuchStream`.
    let hubs = Hubs::new(std::iter::empty(), sessions);
    assert_eq!(
        LiveSource::subscribe(&hubs, &plain, Stream::Sub, Mode::All)
            .await
            .err(),
        Some(LiveError::NoSuchCamera)
    );
}

/// Shutdown ends the session wherever the actor is: connecting (the open never completes), streaming and
/// lingering. In each the actor ends, the session's hub is closed, and the source (with its credential) is
/// dropped.
#[tokio::test(start_paused = true)]
async fn shutdown_ends_the_session_while_connecting_streaming_and_lingering() {
    for phase in ["connecting", "streaming", "lingering"] {
        let f = Fixture::new(if phase == "connecting" {
            Script::Hangs
        } else {
            Script::Idle
        });
        let lease = f.cam.acquire().await.unwrap();
        settle().await;
        assert_eq!(f.opens(), 1, "{phase}");
        let held = (phase != "lingering").then_some(lease);
        settle().await;
        assert!(!f.actor.is_finished(), "{phase}: running");
        f.cancel.cancel();
        settle().await;
        assert!(f.actor.is_finished(), "{phase}: the actor did not end");
        assert!(f.stopped(0), "{phase}: the session's hub is still open");
        assert!(
            f.counters.dropped.load(Ordering::SeqCst),
            "{phase}: the source was kept"
        );
        // After the stop a viewer is refused, not queued.
        assert_eq!(
            f.cam.acquire().await.err(),
            Some(SubSessionError::ShuttingDown),
            "{phase}"
        );
        drop(held);
    }
}

/// `end_sub` reports an actor that did not end by the deadline (and aborts it), and an actor that did as on
/// time. The verdict is the shutdown's: an overrun sub session fails it.
#[tokio::test(start_paused = true)]
async fn end_sub_reports_and_aborts_an_actor_that_overran_the_deadline() {
    let id = CameraId::new("cam-ok").unwrap();
    for stuck in [true, false] {
        let actor = if stuck {
            tokio::spawn(std::future::pending::<()>())
        } else {
            tokio::spawn(async {})
        };
        let probe = actor.abort_handle();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        assert_eq!(
            end_sub(deadline, &id, actor).await,
            !stuck,
            "stuck = {stuck}"
        );
        tokio::task::yield_now().await;
        assert!(
            probe.is_finished(),
            "stuck = {stuck}: the actor was left running"
        );
    }
}
