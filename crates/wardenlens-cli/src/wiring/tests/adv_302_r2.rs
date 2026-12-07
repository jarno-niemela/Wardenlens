//! Adversary round 2 for #302: the on-demand sub session (`SubLease`, linger) under churn, floods, flaps, hub
//! refusals and B frames. Paused time throughout; fake sources only.

use std::sync::atomic::{AtomicUsize, Ordering};

use wardenlens_core::live::{LiveError, LiveLimits, LiveLimitsInput, LiveSource, Mode, Stream};
use wardenlens_ingest::{CancelToken, InstantClock, SupervisorConfig};

use super::super::live::{Hubs, SubCamera, SubSessions, SubSpec};
use super::*;

const LINGER: Duration = Duration::from_secs(10);

/// What every open of the adversarial source yields.
#[derive(Clone)]
enum Plan {
    /// `open` fails.
    Fails,
    /// An always-ready stream of keyframes, without end.
    Flood,
    /// These frames, then a connected, silent stream.
    Then(Vec<Frame>),
    /// The first open yields the first list, every later open the second (then silent).
    FirstThen(Vec<Frame>, Vec<Frame>),
}

struct R2Src {
    plan: Plan,
    opens: Arc<AtomicUsize>,
}

enum R2Stream {
    Flood(u32),
    Then(VecDeque<Frame>),
}

fn key(i: u32) -> Frame {
    let len: usize = 4096;
    let mut v = u32::try_from(len - 4).unwrap().to_be_bytes().to_vec();
    v.push(0x65);
    v.push(0x88);
    v.resize(len, 0xbb);
    Frame::new(
        v,
        true,
        i.wrapping_mul(9000),
        Timestamp::from_unix_millis(1_700_000_000_000 + i64::from(i) * 100),
        Some(H264Params::new(SPS.to_vec(), PPS.to_vec())),
        i == 0,
    )
}

/// A non-key frame whose slice header says `slice_type` 1 (B): `ue(v)` 0 then `ue(v)` 1 is bits `1 010`.
fn b_frame(i: u32) -> Frame {
    let len: usize = 100;
    let mut v = u32::try_from(len - 4).unwrap().to_be_bytes().to_vec();
    v.push(0x41);
    v.push(0xa0);
    v.resize(len, 0);
    Frame::new(
        v,
        false,
        i.wrapping_mul(9000),
        Timestamp::from_unix_millis(1_700_000_000_000 + i64::from(i) * 100),
        Some(H264Params::new(SPS.to_vec(), PPS.to_vec())),
        false,
    )
}

impl FrameSource for R2Stream {
    async fn next_frame(&mut self) -> Result<Option<Frame>, IngestError> {
        match self {
            Self::Flood(i) => {
                let f = key(*i);
                *i = i.wrapping_add(1);
                Ok(Some(f))
            }
            Self::Then(q) => match q.pop_front() {
                Some(f) => Ok(Some(f)),
                None => std::future::pending().await,
            },
        }
    }
}

impl StreamSource for R2Src {
    type Stream = R2Stream;

    fn open(
        &mut self,
        _idle: Duration,
    ) -> impl Future<Output = Result<R2Stream, IngestError>> + Send {
        self.opens.fetch_add(1, Ordering::SeqCst);
        let out = match &self.plan {
            Plan::Fails => Err(IngestError::OpenFailed),
            Plan::Flood => Ok(R2Stream::Flood(0)),
            Plan::Then(v) => Ok(R2Stream::Then(v.iter().cloned().collect())),
            Plan::FirstThen(first, later) => {
                let v = if self.opens.load(Ordering::SeqCst) == 1 {
                    first
                } else {
                    later
                };
                Ok(R2Stream::Then(v.iter().cloned().collect()))
            }
        };
        async move { out }
    }
}

async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

struct Fx {
    cam: SubCamera,
    actor: JoinHandle<()>,
    opens: Arc<AtomicUsize>,
    sessions: super::super::LiveProbe,
    cancel: CancelToken,
    limits: LiveLimits,
}

impl Fx {
    fn new(plan: Plan, input: LiveLimitsInput) -> Self {
        let opens = Arc::new(AtomicUsize::new(0));
        let src = R2Src {
            plan,
            opens: Arc::clone(&opens),
        };
        let limits = LiveLimits::new(LiveLimitsInput {
            sub_linger_secs: u32::try_from(LINGER.as_secs()).unwrap(),
            ..input
        })
        .unwrap();
        let mut config = SupervisorConfig::default();
        config.idle_timeout = Duration::from_hours(24);
        let cancel = CancelToken::new();
        let sessions: super::super::LiveProbe = Arc::default();
        let spec = SubSpec::new(
            CameraId::new("cam-r2").unwrap(),
            src,
            limits,
            config,
            11,
            cancel.clone(),
        )
        .with_probe(Some(Arc::clone(&sessions)));
        let (cam, actor) = SubCamera::spawn(spec);
        Self {
            cam,
            actor,
            opens,
            sessions,
            cancel,
            limits,
        }
    }

    fn started(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    fn open_sessions(&self) -> usize {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .filter(|h| h.closed_reason().is_none())
            .count()
    }

    /// The router's source over this camera, with a main hub that never gets a frame.
    fn hubs(&self) -> (Hubs, wardenlens_live::LiveHub<InstantClock>) {
        let id = CameraId::new("cam-r2").unwrap();
        let main = wardenlens_live::LiveHub::new(
            id.clone(),
            wardenlens_core::catalogue::StreamRole::Main,
            self.limits,
            InstantClock::new(),
        );
        let hubs = Hubs::new(
            [(id.clone(), main.handle())],
            SubSessions::new([(id, self.cam.clone())]),
        );
        (hubs, main)
    }
}

/// Lets the actor finish whatever it is doing (a flood never lets the runtime go idle, so a fixed number of
/// yields is not enough): bounded by a count of yields, not by a clock.
async fn until(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..200_000 {
        if done() {
            return true;
        }
        tokio::task::yield_now().await;
    }
    done()
}

/// Churn: many viewers acquire, give up before the reply, hold and release, interleaved with clock steps around
/// the linger. At no point do two sessions run at once, a lease always carries an open hub, and at the end no
/// lease is counted and the last session lingers out.
#[tokio::test(start_paused = true)]
async fn lease_churn_never_runs_two_sessions_and_leaks_nothing() {
    let f = Fx::new(Plan::Then(Vec::new()), LiveLimitsInput::default());
    let mut held = Vec::new();
    // A deterministic pseudo-random walk.
    let mut s: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s
    };
    for round in 0..400 {
        match next() % 6 {
            0 | 1 => {
                let l = f.cam.acquire().await.unwrap();
                assert!(
                    l.hub().closed_reason().is_none(),
                    "round {round}: a lease on a stopped session"
                );
                held.push(l);
            }
            2 => {
                let _ = tokio::time::timeout(Duration::ZERO, f.cam.acquire()).await;
            }
            3 => {
                if !held.is_empty() {
                    let i = usize::try_from(next() % u64::try_from(held.len()).unwrap()).unwrap();
                    drop(held.swap_remove(i));
                }
            }
            4 => {
                let ms = next() % (u64::try_from(LINGER.as_millis()).unwrap() * 2);
                tokio::time::advance(Duration::from_millis(ms)).await;
            }
            _ => {
                // Many at once, from tasks.
                let n = next() % 8;
                let mut tasks = Vec::new();
                for _ in 0..n {
                    let c = f.cam.clone();
                    tasks.push(tokio::spawn(async move { c.acquire().await }));
                }
                if next() % 2 == 0 {
                    tokio::time::advance(LINGER).await;
                }
                for t in tasks {
                    let l = t.await.unwrap().unwrap();
                    assert!(l.hub().closed_reason().is_none(), "round {round}");
                    if next() % 2 == 0 {
                        held.push(l);
                    }
                }
            }
        }
        settle().await;
        assert!(f.open_sessions() <= 1, "round {round}: two sessions");
        assert_eq!(f.cam.leases(), held.len(), "round {round}: lease count");
        if !held.is_empty() {
            assert_eq!(
                f.open_sessions(),
                1,
                "round {round}: a held lease without a session"
            );
        }
    }
    drop(held);
    settle().await;
    assert_eq!(f.cam.leases(), 0);
    tokio::time::advance(LINGER).await;
    settle().await;
    assert_eq!(f.open_sessions(), 0, "the last session did not linger out");
    assert_eq!(f.opens.load(Ordering::SeqCst), f.started());
}

/// A viewer that arrives at the very instant the linger ends gets an open hub (a new session), never the hub of
/// the session being stopped.
#[tokio::test(start_paused = true)]
async fn a_viewer_at_the_linger_instant_never_gets_a_stopped_hub() {
    let f = Fx::new(Plan::Then(Vec::new()), LiveLimitsInput::default());
    drop(f.cam.acquire().await.unwrap());
    settle().await;
    tokio::time::advance(LINGER.checked_sub(Duration::from_millis(1)).unwrap()).await;
    let c = f.cam.clone();
    let viewer = tokio::spawn(async move { c.acquire().await });
    tokio::time::advance(Duration::from_millis(1)).await;
    let lease = viewer.await.unwrap().unwrap();
    settle().await;
    assert!(
        lease.hub().closed_reason().is_none(),
        "a stopped hub was handed out"
    );
    assert!(f.open_sessions() <= 1);
}

/// A sub stream that floods frames as fast as it is polled does not keep its session (and its RTSP session)
/// up past the linger: the stop completes.
#[tokio::test(start_paused = true)]
async fn a_flooding_sub_session_still_stops_at_the_linger() {
    let f = Fx::new(Plan::Flood, LiveLimitsInput::default());
    let lease = f.cam.acquire().await.unwrap();
    settle().await;
    assert!(lease.hub().subscribe().is_ok(), "the flood reached the hub");
    drop(lease);
    settle().await;
    tokio::time::advance(LINGER).await;
    assert!(
        until(|| f.open_sessions() == 0).await,
        "the flooding session was not stopped"
    );
    f.cancel.cancel();
    assert!(until(|| f.actor.is_finished()).await);
}

/// A sub stream that refuses every open, with a viewer holding a lease for ten minutes, is retried with the
/// backoff (2 s base): never more often than every 2 s minus jitter, so at most one attempt per second.
#[tokio::test(start_paused = true)]
async fn a_failing_sub_session_held_open_retries_with_backoff() {
    let f = Fx::new(Plan::Fails, LiveLimitsInput::default());
    let lease = f.cam.acquire().await.unwrap();
    for _ in 0..6000 {
        tokio::time::advance(Duration::from_millis(100)).await;
    }
    settle().await;
    let opens = f.opens.load(Ordering::SeqCst);
    assert!(opens >= 2, "retried at all ({opens})");
    assert!(
        opens <= 600,
        "a tight reconnect loop: {opens} opens in 600 s"
    );
    drop(lease);
}

/// A subscriber the sub hub refuses (its subscriber cap) answers `SourceUnavailable` and does not keep a lease:
/// the session lingers out once the admitted viewer leaves.
#[tokio::test(start_paused = true)]
async fn a_viewer_refused_by_the_hub_cap_releases_its_lease() {
    let input = LiveLimitsInput {
        max_streams: 1,
        max_streams_per_principal: 1,
        remote_streams: 1,
        remote_streams_per_principal: 1,
        ..LiveLimitsInput::default()
    };
    LiveLimits::new(input).expect("a cap of one is valid");
    let f = Fx::new(Plan::Then(vec![key(0), key(1)]), input);
    let (hubs, _main) = f.hubs();
    let id = CameraId::new("cam-r2").unwrap();
    let first = LiveSource::subscribe(&hubs, &id, Stream::Sub, Mode::All)
        .await
        .unwrap_or_else(|e| panic!("first viewer: {e:?}"));
    let second = LiveSource::subscribe(&hubs, &id, Stream::Sub, Mode::All).await;
    assert_eq!(second.err(), Some(LiveError::SourceUnavailable));
    settle().await;
    assert_eq!(f.cam.leases(), 1, "the refused viewer kept a lease");
    drop(first);
    settle().await;
    assert_eq!(f.cam.leases(), 0);
    tokio::time::advance(LINGER).await;
    settle().await;
    assert_eq!(f.open_sessions(), 0);
}

/// ADR 0008 section 1: a B slice is sticky, "the hub refuses to publish until the process restarts", and new
/// requests are answered `b_frames_unsupported`. On-demand sessions must not turn that into "until the linger
/// runs out": a sub stream known to carry B frames must not be re-opened and re-served to the next viewer.
#[tokio::test(start_paused = true)]
#[ignore = "fails until #562: B-frame refusal must survive the sub linger (ADR 0008 section 1)"]
async fn b_frames_on_the_sub_stream_stay_refused_after_the_linger() {
    let f = Fx::new(
        // The camera's B slices come after its keyframe: on a re-open the first frames a viewer sees are clean.
        Plan::FirstThen(vec![key(0), b_frame(1), key(2), key(3)], vec![key(0)]),
        LiveLimitsInput::default(),
    );
    let (hubs, _main) = f.hubs();
    let id = CameraId::new("cam-r2").unwrap();
    let first = tokio::time::timeout(
        Duration::from_secs(8),
        LiveSource::subscribe(&hubs, &id, Stream::Sub, Mode::All),
    )
    .await;
    // Whether the first viewer got in before the B slice or not, it is now refused.
    drop(first);
    settle().await;
    let again = tokio::time::timeout(
        Duration::from_secs(8),
        LiveSource::subscribe(&hubs, &id, Stream::Sub, Mode::All),
    )
    .await;
    assert_eq!(
        again.ok().and_then(Result::err),
        Some(LiveError::BFramesUnsupported),
        "inside the linger"
    );
    settle().await;
    tokio::time::advance(LINGER).await;
    settle().await;
    assert_eq!(f.open_sessions(), 0);
    let after = tokio::time::timeout(
        Duration::from_secs(8),
        LiveSource::subscribe(&hubs, &id, Stream::Sub, Mode::All),
    )
    .await;
    assert_eq!(
        after.ok().and_then(Result::err),
        Some(LiveError::BFramesUnsupported),
        "after the linger the B-frame stream was re-opened ({} opens) and served again",
        f.opens.load(Ordering::SeqCst)
    );
}
