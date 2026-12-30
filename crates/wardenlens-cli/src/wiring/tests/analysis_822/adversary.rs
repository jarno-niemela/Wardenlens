//! Attacks on #822: cameras that change their mind at any moment, and viewers who come at any moment.
//! Paused time throughout. No child runs, so the times are exact: the
//! launcher cannot be started, which is a decoder that crashes all the time.

use tokio::sync::Semaphore;
use wardenlens_core::live::{LiveSource, Mode, Stream};

use super::*;

#[derive(Clone, Copy)]
pub(super) enum Answer {
    Video,
    /// Video, but the connection takes a moment, as on a network.
    LateVideo,
    Refuse(IngestError),
    /// Connects, or tries to, for ever.
    Hang,
}

type Plan = Arc<dyn Fn(Duration) -> Answer + Send + Sync>;

/// A camera that answers by the time since the test began. A running stream breaks when the plan is not `Video`.
struct Planned {
    plan: Plan,
    zero: Instant,
    turn: Option<Arc<Semaphore>>,
    opens: Arc<std::sync::Mutex<Vec<Duration>>>,
}

struct PlannedStream {
    plan: Plan,
    zero: Instant,
    turn: Option<Arc<Semaphore>>,
    next: u32,
}

impl StreamSource for Planned {
    type Stream = PlannedStream;

    async fn open(&mut self, _: Duration) -> Result<PlannedStream, IngestError> {
        let at = self.zero.elapsed();
        self.opens.lock().unwrap().push(at);
        let answer = (self.plan)(at);
        if matches!(answer, Answer::LateVideo) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        match answer {
            Answer::Video | Answer::LateVideo => Ok(PlannedStream {
                plan: Arc::clone(&self.plan),
                zero: self.zero,
                turn: self.turn.clone(),
                next: 0,
            }),
            Answer::Refuse(error) => Err(error),
            Answer::Hang => std::future::pending().await,
        }
    }
}

impl FrameSource for PlannedStream {
    async fn next_frame(&mut self) -> Result<Option<Frame>, IngestError> {
        // The first picture comes at once, then one each second or when the test says so.
        if self.next > 0 {
            match &self.turn {
                Some(turn) => turn.acquire().await.unwrap().forget(),
                None => tokio::time::sleep(secs(1)).await,
            }
        }
        if !matches!(
            (self.plan)(self.zero.elapsed()),
            Answer::Video | Answer::LateVideo
        ) {
            return Err(IngestError::StreamFailed);
        }
        self.next += 1;
        Ok(frames(self.next - 1, 1, base()).pop())
    }
}

pub(super) struct Rig {
    pub(super) bench: Bench,
    pub(super) zero: Instant,
    opens: Arc<std::sync::Mutex<Vec<Duration>>>,
}

pub(super) fn rig(
    tuning: &analysis::Tuning,
    plan: impl Fn(Duration) -> Answer + Send + Sync + 'static,
) -> Rig {
    rig_in_turn(tuning, plan, None)
}

/// With `turn`, each picture after the first of a connection waits for a permit and not for a second to pass. A decoder that is
/// a child then never falls behind the video, however busy the host is (#898).
pub(super) fn rig_in_turn(
    tuning: &analysis::Tuning,
    plan: impl Fn(Duration) -> Answer + Send + Sync + 'static,
    turn: Option<Arc<Semaphore>>,
) -> Rig {
    let (zero, opens) = (Instant::now(), Arc::default());
    let source = Planned {
        plan: Arc::new(plan),
        zero,
        turn,
        opens: Arc::clone(&opens),
    };
    let id = CameraId::new("cam-a").unwrap();
    let (cancel, sessions) = (
        CancelToken::new(),
        super::super::super::LiveProbe::default(),
    );
    let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
    let spec = SubSpec::new(
        id.clone(),
        source,
        limits,
        SupervisorConfig::default(),
        7,
        cancel.clone(),
    )
    .with_probe(Some(Arc::clone(&sessions)));
    let (sub, _actor) = SubCamera::spawn(spec);
    let (main, state) = watch::channel(DOWN);
    let input = Input {
        id,
        sub: Some(sub.clone()),
        main: state,
    };
    let pace = LivePace::default();
    let service = analysis::start([input], true, tuning, &pace, &cancel);
    let bench = Bench {
        main,
        sub,
        counters: Counters::default(),
        sessions,
        view: service.views[0].1.clone(),
        pace,
        service,
        cancel,
    };
    Rig { bench, zero, opens }
}

impl Rig {
    pub(super) async fn at(&self, second: u64) {
        tokio::time::sleep_until(self.zero + secs(second)).await;
    }

    /// A child may have to be reaped, and paused time would run the deadline out meanwhile.
    pub(super) async fn end(self) {
        tokio::time::resume();
        self.bench.stop().await;
        tokio::time::pause();
    }

    pub(super) fn opens_since(&self, second: u64) -> Vec<u64> {
        let opens = self.opens.lock().unwrap();
        opens
            .iter()
            .filter(|at| **at >= secs(second))
            .map(Duration::as_secs)
            .collect()
    }
}

pub(super) fn crashing() -> analysis::Tuning {
    analysis::Tuning {
        decoder: Some(DecoderCommand::new("/none/launcher", "/bin/true").unwrap()),
        ..analysis::Tuning::default()
    }
}

/// How long a viewer who comes at `arrives` waits for the video; `None` is the 503 after `live.sub_start_secs`.
async fn viewer_waits(
    with_analysis: bool,
    arrives: Duration,
    plan: impl Fn(Duration) -> Answer + Send + Sync + 'static,
) -> Option<Duration> {
    let rig = rig(&crashing(), plan);
    if with_analysis {
        rig.bench.main.send_replace(RUNS);
    }
    tokio::time::sleep_until(rig.zero + arrives).await;
    let came = Instant::now();
    let id = CameraId::new("cam-a").unwrap();
    let joined = tokio::time::timeout(secs(8), async {
        let lease = rig.bench.sub.acquire().await.unwrap();
        let video = LiveSource::subscribe(lease.hub(), &id, Stream::Sub, Mode::All)
            .await
            .unwrap();
        (lease, video)
    })
    .await;
    let waited = joined.is_ok().then(|| came.elapsed());
    rig.end().await;
    waited
}

/// The camera is well again when the viewer comes. Only the attempt of the analysis is old.
#[tokio::test(start_paused = true)]
async fn a_viewer_gets_video_as_soon_as_without_the_analysis() {
    let mut found = Vec::new();
    for (name, bad) in [
        (
            "camera refuses connections",
            Answer::Refuse(IngestError::OpenFailed),
        ),
        ("camera does not answer", Answer::Hang),
    ] {
        let mut waits = Vec::new();
        for quarter in 41..160_u64 {
            let arrives = Duration::from_millis(quarter * 250);
            let plan = move |at: Duration| if at < arrives { bad } else { Answer::Video };
            let alone = viewer_waits(false, arrives, plan).await;
            assert!(alone.is_some_and(|alone| alone <= secs(1)), "{alone:?}");
            waits.push(viewer_waits(true, arrives, plan).await);
        }
        let refused = waits.iter().filter(|wait| wait.is_none()).count();
        let longest = waits.iter().flatten().max().unwrap();
        let slow = waits
            .iter()
            .flatten()
            .filter(|wait| **wait > secs(1))
            .count();
        if refused + slow > 0 {
            found.push(format!(
                "{name}: of {} viewers {refused} get no video in 8 s, {slow} wait up to {longest:?}",
                waits.len()
            ));
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

/// The password of the camera changes while its main session goes on. The sub session breaks, and each reconnect is a
/// refused login.
#[tokio::test(start_paused = true)]
async fn a_login_refused_after_a_break_is_not_tried_again_and_again() {
    let mut seen = Vec::new();
    for breaks in 300..375_u64 {
        let rig = rig(&crashing(), move |at| {
            if at < secs(breaks) {
                Answer::Video
            } else {
                Answer::Refuse(IngestError::AuthRejected)
            }
        });
        rig.bench.main.send_replace(RUNS);
        rig.at(breaks + 600).await;
        seen.push(rig.opens_since(breaks).len());
        rig.end().await;
    }
    let most = seen.iter().max().unwrap();
    assert!(*most <= 1, "refused logins in 10 minutes: {seen:?}");
}

/// The program of the decoder goes away while the camera is analysed. Its video is of no use then.
#[tokio::test(start_paused = true)]
async fn a_decoder_that_goes_away_gives_the_session_back() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("ffmpeg");
    fs::write(&program, "").unwrap();
    let tuning = analysis::Tuning {
        decoder: Some(DecoderCommand::new("/none/launcher", &program).unwrap()),
        ..analysis::Tuning::default()
    };
    let rig = rig(&tuning, |at| {
        if at < secs(400) {
            Answer::Video
        } else {
            Answer::Refuse(IngestError::AuthRejected)
        }
    });
    rig.bench.main.send_replace(RUNS);
    rig.at(100).await;
    assert_eq!(rig.bench.sub.leases(), 1);
    fs::remove_file(&program).unwrap();
    rig.at(4000).await;
    assert_eq!(rig.bench.state(), State::DecoderMissing);
    let refused = rig.opens_since(400).len();
    assert_eq!(
        (rig.bench.sub.leases(), refused),
        (0, 0),
        "leases, refused logins in an hour"
    );
}

/// The main stream is lost at any moment around the start of the decoder.
#[tokio::test(start_paused = true)]
async fn a_main_stream_lost_at_any_moment_frees_the_session() {
    for tenth in 95..200_u64 {
        let rig = rig(&crashing(), |_| Answer::Video);
        rig.bench.main.send_replace(RUNS);
        tokio::time::sleep(Duration::from_millis(tenth * 100)).await;
        rig.bench.main.send_replace(DOWN);
        settle().await;
        assert_eq!(rig.bench.sub.leases(), 0, "{tenth}");
        assert!(rig.bench.sessions() == 0 || rig.bench.is_over(), "{tenth}");
        rig.bench.main.send_replace(RUNS);
        let before = rig.bench.sessions();
        tokio::time::sleep(Duration::from_millis(9900)).await;
        assert_eq!(rig.bench.sessions(), before, "asked too early: {tenth}");
        rig.end().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_stop_at_any_moment_ends_in_time() {
    for bad in [
        Answer::Video,
        Answer::Hang,
        Answer::Refuse(IngestError::AuthRejected),
    ] {
        for tenth in (90..450_u64).step_by(7) {
            let rig = rig(
                &crashing(),
                move |at| if at < secs(20) { Answer::Video } else { bad },
            );
            rig.bench.main.send_replace(RUNS);
            tokio::time::sleep(Duration::from_millis(tenth * 100)).await;
            // It asserts that the task ends inside the deadline.
            rig.end().await;
        }
    }
}

/// Six hours: the camera flaps, the main stream flaps, viewers come and go. Whoever has a lease has an open session, the
/// sub stream comes back for him, and nothing is left at the end.
#[tokio::test(start_paused = true)]
async fn viewers_who_come_and_go_for_hours_keep_their_sessions() {
    let mut random = 0x9E37_79B9_u64;
    let mut roll = move |n: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % n
    };
    let rig = rig(&crashing(), |at| match at.as_secs() % 97 {
        0..70 => Answer::Video,
        70..80 => Answer::Refuse(IngestError::Rejected(453)),
        80..88 => Answer::Hang,
        _ => Answer::Refuse(IngestError::OpenFailed),
    });
    let (mut viewers, mut joined) = (Vec::new(), 0);
    while rig.zero.elapsed() < secs(6 * 3600) {
        match roll(6) {
            0 => drop(rig.bench.main.send_replace(DOWN)),
            1..3 => drop(rig.bench.main.send_replace(RUNS)),
            3 => {
                let lease = tokio::time::timeout(secs(1), rig.bench.sub.acquire()).await;
                viewers.push(lease.expect("a viewer waits for the analysis").unwrap());
                joined += 1;
            }
            _ if !viewers.is_empty() => {
                let gone = usize::try_from(roll(100)).unwrap() % viewers.len();
                drop(viewers.swap_remove(gone));
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(roll(25_000))).await;
        for viewer in &viewers {
            assert!(viewer.hub().closed_reason().is_none(), "cut off");
        }
        assert!(rig.bench.sub.leases() <= viewers.len() + 1);
    }
    assert!(joined > 100);
    rig.bench.main.send_replace(DOWN);
    viewers.clear();
    tokio::time::sleep(secs(31)).await;
    assert_eq!((rig.bench.sub.leases(), rig.bench.is_over()), (0, true));
    rig.end().await;
}
