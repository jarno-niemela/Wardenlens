//! #822: the analysis of a camera from its sub stream to the reports, with fake cameras and fake decoders.
//!
//! Tests without a child run on paused time. A child needs real time, and paused time would run its deadlines out while it
//! works. There are two ways: most of those tests run on the real clock, and wait for what happens and for no time but the
//! restart delay of 1 s; where the time itself matters, paused time stands still while the child works ([`StandStill`]).
#![expect(
    clippy::print_stderr,
    reason = "tests: which decoder ran, or that there was none, must be seen"
)]

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

use wardenlens_core::connection::ConnectionState;
use wardenlens_core::events::{Arrival, EventSource, SourceItem};
use wardenlens_core::live::{LiveLimits, LiveLimitsInput};
use wardenlens_core::motion::Activity;
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{DECODER_ARGS, DecoderCommand};
use wardenlens_ingest::{CancelToken, InstantClock, SupervisorConfig};

use super::super::analysis::{self, Input, Read, Reader, Silence, State, View};
use super::super::live::{Holder, SubCamera, SubSpec};
use super::events_315::{Scripted, Ws, events_of, motion_starts};
use super::live_302::{
    Counters, GUARD, Script, Src, base, camera_with_sub, open_viewer, read_head,
};
use super::*;
use crate::test_support::{ThreadLog, guarded, guarded_for};

const RUNS: ConnectionState = ConnectionState::Streaming {
    since: MonoMs::from_millis(0),
    prior: None,
};
const DOWN: ConnectionState = ConnectionState::INITIAL;

/// The hang guard of the tests that need seconds of real time. The slowest run took 12 s, on a host with a load of 14 to 16.
const WHOLE_RUN: Duration = Duration::from_mins(5);

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// Lets everything run that can. On paused time this ends only when no blocking task runs either.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

/// While this lives, paused time moves only when the test moves it. Without it tokio moves the time on as soon as nothing
/// can run, also when a child process still works; so a child has as long as a busy host needs, and no time passes (#908).
struct StandStill {
    _until_dropped: std::sync::mpsc::Sender<()>,
    holds: tokio::task::JoinHandle<()>,
}

impl StandStill {
    fn new() -> Self {
        Self::at_most(Duration::MAX)
    }

    /// `limit` is real time: a hang guard for a wait that must say what it waited for.
    fn at_most(limit: Duration) -> Self {
        let (sender, dropped) = std::sync::mpsc::channel::<()>();
        // Tokio does not move paused time while a blocking task runs.
        let holds = tokio::task::spawn_blocking(move || {
            let _ = dropped.recv_timeout(limit);
        });
        Self {
            _until_dropped: sender,
            holds,
        }
    }

    /// Ends when the limit is over.
    async fn is_over(&mut self) {
        (&mut self.holds).await.unwrap();
    }
}

// ---- a decoder ----

/// A directory with a launcher that is a shell script. Each start adds its process id to `starts`.
struct FakeDecoder(TempDir);

/// Writes 5 frames for each fragment, for a test that sends the next one only after them.
const LOCKSTEP: &str = r#"while dd bs=65536 count=1 of="$dir/chunk.$$" 2>/dev/null && [ -s "$dir/chunk.$$" ]; do
  if grep -aq moof "$dir/chunk.$$"; then head -c 576000 /dev/zero; fi
done"#;

impl FakeDecoder {
    fn new(body: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("launcher");
        let text = format!(
            "#!/bin/sh\ndir='{}'\necho $$ >> \"$dir/starts\"\n{body}\n",
            dir.path().display()
        );
        // Written by a child: see #697.
        let mut writer = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = writer.stdin.take().unwrap();
        stdin.write_all(text.as_bytes()).unwrap();
        drop(stdin);
        assert!(writer.wait().unwrap().success());
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// `program` is only looked for; the fake launcher does not start it.
    fn tuning(&self, program: &Path) -> analysis::Tuning {
        analysis::Tuning {
            decoder: Some(DecoderCommand::new(self.path("launcher"), program).unwrap()),
            settled: Duration::ZERO,
        }
    }

    fn starts(&self) -> Vec<String> {
        let text = fs::read_to_string(self.path("starts")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// No child is left, not even a zombie.
    fn assert_reaped(&self) {
        for pid in self.starts() {
            assert!(
                !Path::new("/proc").join(&pid).exists(),
                "child {pid} is left"
            );
        }
    }
}

/// Every look is one second later, as if a camera had just sent the next second of video.
#[derive(Clone, Default)]
struct LivePace(Arc<AtomicU64>);

impl MonotonicClock for LivePace {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.fetch_add(1000, Ordering::SeqCst))
    }
}

// ---- the analysis of one camera ----

struct Bench {
    main: watch::Sender<ConnectionState>,
    sub: SubCamera,
    counters: Counters,
    /// The hub of every session.
    sessions: super::super::LiveProbe,
    view: View,
    pace: LivePace,
    service: analysis::Service,
    cancel: CancelToken,
}

impl Bench {
    fn new(script: Script, tuning: &analysis::Tuning) -> Self {
        let (src, counters) = Src::new(script);
        let id = CameraId::new("cam-a").unwrap();
        let (cancel, sessions) = (CancelToken::new(), super::super::LiveProbe::default());
        let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
        let config = SupervisorConfig::default();
        let spec = SubSpec::new(id.clone(), src, limits, config, 7, cancel.clone())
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
        Self {
            main,
            sub,
            counters,
            sessions,
            view: service.views[0].1.clone(),
            pace,
            service,
            cancel,
        }
    }

    /// With the waits of the product, and a decoder that cannot be started: paused time does not wait for a child.
    fn paused(script: Script) -> Self {
        let decoder = Some(DecoderCommand::new("/none/launcher", "/bin/true").unwrap());
        let tuning = analysis::Tuning {
            decoder,
            ..analysis::Tuning::default()
        };
        Self::new(script, &tuning)
    }

    fn opens(&self) -> usize {
        self.counters.opens.load(Ordering::SeqCst)
    }

    fn sessions(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// Whether the latest session has ended.
    fn is_over(&self) -> bool {
        let sessions = self.sessions.lock().unwrap();
        sessions.last().unwrap().closed_reason().is_some()
    }

    fn state(&self) -> State {
        *self.view.state.borrow()
    }

    async fn until(&mut self, state: State) {
        let changed = self.view.state.wait_for(|s| *s == state);
        let seen = tokio::time::timeout(GUARD, changed).await;
        assert!(seen.is_ok_and(|s| s.is_ok()), "never {state:?}");
    }

    async fn stop(self) {
        self.cancel.cancel();
        assert!(self.service.stop(Instant::now() + secs(10)).await);
    }

    /// The seconds, from now on, at which a session starts.
    async fn session_starts(&self, for_secs: u64) -> Vec<u64> {
        let mut starts = Vec::new();
        for second in 0..for_secs {
            settle().await;
            if self.sessions() > starts.len() {
                starts.push(second);
            }
            tokio::time::sleep(Duration::from_millis(999)).await;
        }
        starts
    }
}

// ---- when the camera is asked ----

/// Recording comes first: a camera with room for one session gives it to the main stream.
#[tokio::test(start_paused = true)]
async fn the_sub_stream_is_asked_for_when_the_main_stream_has_run_for_10_s() {
    let bench = Bench::paused(Script::Idle);
    tokio::time::sleep(secs(3600)).await;
    assert_eq!((bench.sessions(), bench.state()), (0, State::SourceDown));
    bench.main.send_replace(RUNS);
    tokio::time::sleep(Duration::from_millis(9900)).await;
    bench.main.send_replace(DOWN);
    settle().await;
    bench.main.send_replace(RUNS);
    tokio::time::sleep(Duration::from_millis(9900)).await;
    assert_eq!(bench.sessions(), 0, "the time counts from the last loss");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(bench.sessions(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_lost_main_stream_ends_the_sub_session_at_once() {
    let log = ThreadLog::start();
    let bench = Bench::paused(Script::Idle);
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(15)).await;
    assert!(bench.sessions() == 1 && !bench.is_over());
    bench.main.send_replace(DOWN);
    settle().await;
    assert!(bench.is_over(), "the sub stream still holds a session");
    let lines = log.matching(&["WARN", "\"source_down\"", "the main stream was lost"]);
    assert_eq!(lines.len(), 1, "{}", log.text());
    assert_eq!(bench.counters.streams_dropped.load(Ordering::SeqCst), 1);
    assert_eq!(bench.sub.leases(), 0);
    // The next attempt is a minute after the loss, although the main stream is back at once.
    bench.main.send_replace(RUNS);
    let starts = bench.session_starts(120).await;
    assert_eq!(
        starts,
        [0, 60],
        "the first entry is the session that is over"
    );
}

/// The supervisor of the main stream ends first when the service stops, and its last state is `Streaming`.
#[test]
fn the_end_of_the_main_supervisor_ends_the_sub_session_and_nothing_spins() {
    guarded(true, || async {
        let mut bench = Bench::paused(Script::Idle);
        bench.main.send_replace(RUNS);
        tokio::time::sleep(secs(15)).await;
        assert_eq!(bench.sub.leases(), 1);
        bench.main = watch::Sender::new(DOWN);
        tokio::time::sleep(secs(3600)).await;
        assert_eq!((bench.sub.leases(), bench.sessions()), (0, 1));
        bench.stop().await;
    });
}

/// The decoder crashes all the time here (it cannot be started). That is not the fault of the camera: its session goes
/// on. After a loss of the main stream only an hour with both streams makes the next rest the shortest again.
#[tokio::test(start_paused = true)]
async fn an_hour_with_both_streams_makes_the_next_rest_short_whatever_the_decoder_does() {
    let bench = Bench::paused(Script::Endless);
    bench.main.send_replace(RUNS);
    // The restart delay of the decoder, up to 60 s, may come on top of a rest.
    for (number, (rest, video)) in [(10, 100), (60, 310), (120, 3700), (60, 0)]
        .into_iter()
        .enumerate()
    {
        let asked = Instant::now();
        while bench.sessions() == number {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let waited = asked.elapsed().as_secs();
        assert!(
            (rest..=rest + 61).contains(&waited),
            "session {number}: {waited} s"
        );
        tokio::time::sleep(secs(video)).await;
        assert_eq!((bench.sessions(), bench.is_over()), (number + 1, false));
        bench.main.send_replace(DOWN);
        settle().await;
        bench.main.send_replace(RUNS);
    }
}

/// A camera whose video always makes the decoder complain never gets a result, and an operator has to know. The time stands
/// still while the decoder works, so the minute is one of the video alone.
#[test]
fn a_warm_up_that_does_not_end_is_logged_after_a_minute() {
    guarded_for(WHOLE_RUN, true, || async {
        let _still = StandStill::new();
        let log = ThreadLog::start();
        let body = LOCKSTEP.replace("then head", "then echo damaged >&2; head");
        let decoder = FakeDecoder::new(&body);
        let mut camera = Lockstep::new(&decoder);
        // Each step is shorter than any wait for a silent camera.
        for step in 0..14 {
            assert_eq!(camera.second().await, [false; 5]);
            let lines = log.matching(&["WARN", "\"warming_up\"", "damage in the video"]);
            assert_eq!(lines.len(), usize::from(step >= 12), "after {} s", step * 5);
            tokio::time::advance(secs(5)).await;
        }
        camera.bench.stop().await;
    });
}

/// What the camera answers decides how soon it is asked again; one session is one connection attempt.
#[tokio::test(start_paused = true)]
async fn a_camera_that_refuses_is_asked_less_and_less_often() {
    let growing: &[u64] = &[10, 70, 190, 430, 910, 1810, 2710];
    let longest: &[u64] = &[10, 910, 1810, 2710];
    for (error, state, expected) in [
        // 453, not enough bandwidth: no room for a second session.
        (IngestError::Rejected(453), State::SourceDown, growing),
        (IngestError::AuthRejected, State::SourceDown, longest),
        (IngestError::BasicAuthRefused, State::SourceDown, longest),
        (
            IngestError::UnsupportedCodec,
            State::CodecUnsupported,
            longest,
        ),
    ] {
        let bench = Bench::paused(Script::Refuses(error));
        bench.main.send_replace(RUNS);
        assert_eq!(bench.session_starts(3000).await, expected, "{error:?}");
        assert_eq!(
            bench.opens(),
            expected.len(),
            "{error:?}: one connection each"
        );
        assert_eq!((bench.state(), bench.sub.leases()), (state, 0), "{error:?}");
        assert!(bench.is_over());
    }
}

/// A camera that connects and sends nothing is given 30 s.
#[tokio::test(start_paused = true)]
async fn a_silent_camera_is_given_30_s_and_then_left_alone() {
    let bench = Bench::paused(Script::Idle);
    bench.main.send_replace(RUNS);
    assert_eq!(bench.session_starts(260).await, [10, 100, 250]);
    assert_eq!(bench.state(), State::SourceDown);
}

#[tokio::test(start_paused = true)]
async fn a_day_of_refusals_is_a_few_lines_without_an_address() {
    let log = ThreadLog::start();
    let bench = Bench::paused(Script::Refuses(IngestError::Rejected(453)));
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(24 * 3600)).await;
    let about = |what: &str| log.matching(&["WARN", "camera=cam-a ", what]).len();
    assert_eq!(
        about("the camera refused the sub stream"),
        1,
        "{}",
        log.text()
    );
    assert_eq!(
        about("sub stream connection failed"),
        0,
        "no viewer is there"
    );
    assert!((95..=100).contains(&bench.opens()), "{}", bench.opens());
    for private in ["192.0.2.", "rtsp", "/stream2"] {
        assert_eq!(log.matching(&["cam-a", private]), [""; 0]);
    }
}

/// The camera is not even asked for video that nobody could decode.
#[tokio::test(start_paused = true)]
async fn without_the_decoders_program_no_camera_is_asked() {
    let decoder = FakeDecoder::new("exit 1");
    let program = decoder.path("ffmpeg");
    let bench = Bench::new(Script::Idle, &decoder.tuning(&program));
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(3600)).await;
    assert_eq!(
        (bench.sessions(), bench.state()),
        (0, State::DecoderMissing)
    );
    fs::write(&program, "").unwrap();
    tokio::time::sleep(secs(61)).await;
    assert_eq!(bench.sessions(), 1, "it is looked for again");
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_analysed_starts_nothing_and_says_why() {
    let (known, unknown) = (
        FakeDecoder::new("exit 1").tuning(Path::new("/bin/true")),
        analysis::Tuning::default(),
    );
    for (enabled, has_sub, tuning, expected) in [
        (false, true, &known, State::Disabled),
        (false, false, &unknown, State::Disabled),
        (true, false, &known, State::NoSubStream),
        (true, true, &unknown, State::DecoderMissing),
    ] {
        let bench = Bench::paused(Script::Idle);
        let (_main, state) = watch::channel(RUNS);
        let input = Input {
            id: CameraId::new("cam-b").unwrap(),
            sub: has_sub.then(|| bench.sub.clone()),
            main: state,
        };
        let service = analysis::start([input], enabled, tuning, &bench.pace, &bench.cancel);
        tokio::time::sleep(secs(3600)).await;
        assert_eq!(*service.views[0].1.state.borrow(), expected);
        assert_eq!(bench.sessions(), 0, "{expected:?}");
        assert!(service.stop(Instant::now()).await, "no task was started");
    }
}

// ---- viewers of the same stream ----

/// A viewer is not made to wait for the rest of the analysis.
#[tokio::test(start_paused = true)]
async fn a_viewer_starts_a_session_while_the_analysis_rests() {
    let log = ThreadLog::start();
    // What an operator sees of the sub sessions: those of viewers, and not each attempt of the analysis.
    let logged = || {
        log.matching(&["INFO", "camera=cam-a ", "sub session"])
            .len()
    };
    let bench = Bench::paused(Script::Refuses(IngestError::Rejected(453)));
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(12)).await;
    assert_eq!((bench.opens(), bench.is_over(), logged()), (1, true, 0));
    let viewer = bench.sub.acquire().await.unwrap();
    settle().await;
    // One line of the viewer and one of his refused connection.
    assert_eq!((bench.opens(), bench.is_over(), logged()), (2, false, 1));
    assert_eq!(
        log.matching(&["WARN", "sub stream connection failed"])
            .len(),
        1
    );
    drop(viewer);
    tokio::time::sleep(secs(31)).await;
    assert_eq!((bench.is_over(), logged()), (true, 2));
}

/// The analysis may leave at any time without ending the stream of a viewer, or of one who comes right back.
#[tokio::test(start_paused = true)]
async fn the_analysis_leaves_a_viewer_and_his_linger_time_alone() {
    let bench = Bench::paused(Script::Endless);
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(15)).await;
    let viewer = bench.sub.acquire().await.unwrap();
    bench.main.send_replace(DOWN);
    tokio::time::sleep(secs(100)).await;
    assert_eq!((bench.sessions(), bench.sub.leases()), (1, 1));
    assert!(!bench.is_over(), "the viewer lost his stream");
    // Now the viewer goes first: 30 s from then, and not from the end of the analysis.
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(15)).await;
    assert_eq!(bench.sub.leases(), 2);
    drop(viewer);
    tokio::time::sleep(secs(10)).await;
    bench.main.send_replace(DOWN);
    settle().await;
    assert_eq!(bench.sub.leases(), 0);
    tokio::time::sleep(Duration::from_millis(19_900)).await;
    assert!(!bench.is_over(), "the linger time was cut");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(bench.is_over());
}

/// The camera had no room when the viewer came, and has now.
#[tokio::test(start_paused = true)]
async fn a_refusal_that_is_over_does_not_stop_the_analysis() {
    let bench = Bench::paused(Script::RefusesFirst(IngestError::Rejected(453)));
    let viewer = bench.sub.acquire().await.unwrap();
    tokio::time::sleep(secs(60)).await;
    assert_eq!(bench.opens(), 2);
    bench.main.send_replace(RUNS);
    tokio::time::sleep(secs(60)).await;
    // It has the lease still, so it has the video; the decoder is another matter.
    assert_eq!((bench.sub.leases(), bench.sessions()), (2, 1));
    drop(viewer);
}

/// The analysis is no viewer: it takes none of the places of `live.max_streams`.
#[tokio::test(start_paused = true)]
async fn the_analysis_takes_no_place_of_a_viewer() {
    let (camera, frames_of_it) = mpsc::unbounded_channel();
    let bench = Bench::paused(Script::Frames(Some(frames_of_it)));
    let most = LiveLimits::new(LiveLimitsInput::default())
        .unwrap()
        .max_streams();
    let as_analysis = bench.sub.acquire_for(Holder::Analysis).await.unwrap();
    for f in frames(0, 3, base()) {
        camera.send(f).unwrap();
    }
    settle().await;
    let _analysis = as_analysis.hub().subscribe().unwrap();
    let viewer = bench.sub.acquire().await.unwrap();
    let viewers: Vec<_> = (0..most)
        .map(|_| viewer.hub().subscribe().unwrap())
        .collect();
    assert!(viewer.hub().subscribe().is_err());
    drop(viewers);
}

// ---- with a decoder ----

/// A camera whose video the test sends, and the decoder of [`LOCKSTEP`] or a variant.
struct Lockstep {
    bench: Bench,
    camera: mpsc::UnboundedSender<Frame>,
    reader: Reader,
    sent: u32,
}

impl Lockstep {
    fn new(decoder: &FakeDecoder) -> Self {
        Self::then_refused(decoder, IngestError::OpenFailed)
    }

    /// After the first connection, each one fails with `error`.
    fn then_refused(decoder: &FakeDecoder, error: IngestError) -> Self {
        let (camera, frames) = mpsc::unbounded_channel();
        let tuning = decoder.tuning(Path::new("/bin/true"));
        let bench = Bench::new(Script::FramesThen(Some(frames), error), &tuning);
        bench.main.send_replace(RUNS);
        let mut me = Self {
            reader: bench.view.reports.reader(),
            bench,
            camera,
            sent: 0,
        };
        // The hub gives a picture out when the next one tells how long it lasts.
        me.send();
        me
    }

    /// One more second of video.
    fn send(&mut self) {
        let frame = frames(self.sent, 1, base()).remove(0);
        self.sent += 1;
        self.camera.send(frame).unwrap();
    }

    /// The connection breaks off.
    fn end_stream(&mut self) {
        self.camera = mpsc::unbounded_channel().0;
    }

    /// One more second of video, and what the 5 reports about it say: whether there is a result.
    async fn second(&mut self) -> [bool; 5] {
        self.send();
        let mut valid = [false; 5];
        for valid in &mut valid {
            let read = tokio::time::timeout(GUARD, self.reader.next()).await;
            let Ok(Some(Read::Report(arrived))) = read else {
                panic!("no report: {read:?}, {:?}", self.bench.state());
            };
            assert!(arrived.at.as_millis() < self.bench.pace.0.load(Ordering::SeqCst));
            *valid = !matches!(arrived.report.report().activity, Activity::WarmingUp);
        }
        valid
    }
}

#[tokio::test]
async fn the_video_of_a_camera_becomes_reports_after_a_warm_up_of_5_s() {
    let decoder = FakeDecoder::new(LOCKSTEP);
    let mut camera = Lockstep::new(&decoder);
    for second in 0..5 {
        assert_eq!(camera.second().await, [false; 5], "second {second}");
        assert_eq!(camera.bench.state(), State::WarmingUp);
    }
    for _ in 0..2 {
        assert_eq!(camera.second().await, [true; 5]);
    }
    camera.bench.until(State::Analysing).await;
    // A gap of 10 s in the arrivals.
    camera.bench.pace.0.fetch_add(10_000, Ordering::SeqCst);
    for _ in 0..5 {
        assert_eq!(camera.second().await, [false; 5]);
    }
    assert_eq!(camera.second().await, [true; 5]);
    assert_eq!((decoder.starts().len(), camera.bench.sessions()), (1, 1));
    camera.bench.stop().await;
    decoder.assert_reaped();
}

/// The camera sends nothing more. Whether that is all depends on what the decoder made of its last video.
#[tokio::test]
async fn a_silent_camera_is_told_from_a_decoder_that_gives_nothing() {
    let mute = LOCKSTEP.replace(
        "then head -c 576000 /dev/zero",
        "then n=$((n+1)); [ $n -gt 3 ] || head -c 576000 /dev/zero",
    );
    for (body, more, expected) in [
        (LOCKSTEP, 0, Silence::Complete),
        (&mute, 0, Silence::Complete),
        (&mute, 3, Silence::Doubt),
    ] {
        let decoder = FakeDecoder::new(body);
        let mut camera = Lockstep::new(&decoder);
        for _ in 0..3 {
            camera.second().await;
        }
        let silence = camera.reader.silence();
        assert!(matches!(silence, Silence::LookAgain(_)), "{silence:?}");
        for _ in 0..more {
            camera.send();
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(camera.reader.silence(), expected, "{more}");
        camera.bench.stop().await;
    }
}

/// The decoder says that a picture is damaged, on time and without a gap. Only the mark on the frame shows it.
#[tokio::test]
async fn damaged_video_starts_the_warm_up_again() {
    let body = LOCKSTEP.replace(
        "then head",
        r"then n=$((n+1)); if [ $n = 7 ]; then echo damaged >&2; fi; head",
    );
    let decoder = FakeDecoder::new(&body);
    let mut camera = Lockstep::new(&decoder);
    for _ in 0..5 {
        assert_eq!(camera.second().await, [false; 5]);
    }
    assert_eq!(camera.second().await, [true; 5]);
    // The 7th second is damaged. After its last marked frame 25 more have no result.
    let mut without = 0;
    for _ in 0..8 {
        without += camera
            .second()
            .await
            .iter()
            .filter(|valid| !**valid)
            .count();
    }
    assert!((25..=35).contains(&without), "{without}");
    assert_eq!(camera.second().await, [true; 5]);
    camera.bench.stop().await;
}

#[tokio::test]
async fn a_crashing_decoder_is_started_again_in_the_same_session_and_logged_once() {
    let log = ThreadLog::start();
    let decoder = FakeDecoder::new("head -c 100 >/dev/null; echo broken >&2; exit 3");
    let mut camera = Lockstep::new(&decoder);
    camera.send();
    camera.bench.until(State::DecoderFailed).await;
    assert_eq!(camera.bench.sub.leases(), 1, "the session is kept");
    // 1 s, then 2 s.
    eventually("three starts", || async { decoder.starts().len() == 3 }).await;
    assert_eq!((camera.bench.sessions(), camera.bench.opens()), (1, 1));
    let lines = log.matching(&["WARN", "camera=cam-a ", "\"decoder_failed\""]);
    assert_eq!(lines.len(), 1, "{}", log.text());
    assert!(lines[0].contains("exited with code 3; it wrote: broken"));
    camera.bench.stop().await;
    decoder.assert_reaped();
}

/// The video is of no use then, so the camera gets its session back, and is not asked again after 1 s.
#[tokio::test]
async fn a_decoder_that_cannot_be_started_gives_the_session_back() {
    for (code, message, state) in [
        (120, "sandbox unavailable", State::SandboxUnavailable),
        // The file is there, but its loader is not.
        (121, "program missing", State::DecoderMissing),
    ] {
        let body = format!("echo 'decode-child: {message}: test' >&2; exit {code}");
        let decoder = FakeDecoder::new(&body);
        let mut camera = Lockstep::new(&decoder);
        camera.send();
        camera.bench.until(state).await;
        eventually("the session ends", || async { camera.bench.is_over() }).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(camera.bench.sub.leases(), 0);
        assert_eq!((camera.bench.sessions(), decoder.starts().len()), (1, 1));
        camera.bench.stop().await;
    }
}

/// The main stream is lost while frames come: the decoder ends, and so does the session, unless a viewer has it.
#[tokio::test]
async fn a_lost_main_stream_ends_a_running_analysis() {
    for with_viewer in [false, true] {
        let log = ThreadLog::start();
        let decoder = FakeDecoder::new(LOCKSTEP);
        let mut camera = Lockstep::new(&decoder);
        camera.second().await;
        let viewer = if with_viewer {
            Some(camera.bench.sub.acquire().await.unwrap())
        } else {
            None
        };
        camera.bench.main.send_replace(DOWN);
        camera.bench.until(State::SourceDown).await;
        // The video goes on, so the end of the video is not what ends the child.
        let child = Path::new("/proc").join(&decoder.starts()[0]);
        for _ in 0..100 {
            let _ = camera.camera.send(frames(camera.sent, 1, base()).remove(0));
            camera.sent += 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
            if !child.exists() {
                break;
            }
        }
        assert!(!child.exists(), "it still decodes");
        eventually("the lease ends", || async {
            camera.bench.sub.leases() == usize::from(with_viewer)
        })
        .await;
        if !with_viewer {
            eventually("the session ends", || async { camera.bench.is_over() }).await;
        }
        assert_eq!(camera.bench.is_over(), !with_viewer);
        // The end of the video is no reason of its own.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let lines = log.matching(&["WARN", "\"source_down\""]);
        assert_eq!(lines.len(), 1, "{lines:?}");
        drop(viewer);
        camera.bench.stop().await;
    }
}

/// The stop of a decoder that hears nothing.
#[tokio::test]
async fn a_stop_kills_and_reaps_a_decoder_that_hangs() {
    let decoder = FakeDecoder::new("exec sleep 600");
    let mut camera = Lockstep::new(&decoder);
    camera.send();
    eventually("the child runs", || async { !decoder.starts().is_empty() }).await;
    camera.bench.stop().await;
    decoder.assert_reaped();
}

/// One camera whose decoder crashes all the time beside one that works.
#[tokio::test]
async fn a_crashing_camera_does_not_disturb_another_one() {
    let (bad, good) = (FakeDecoder::new("exit 1"), FakeDecoder::new(LOCKSTEP));
    let (mut first, mut second) = (Lockstep::new(&bad), Lockstep::new(&good));
    first.send();
    first.bench.until(State::DecoderFailed).await;
    for _ in 0..6 {
        second.second().await;
    }
    second.bench.until(State::Analysing).await;
    assert_eq!((good.starts().len(), second.bench.sessions()), (1, 1));
    first.bench.stop().await;
    second.bench.stop().await;
}

// ---- in the service ----

/// A site whose analysis is on; [`Site::new`] has it off.
fn site(enabled: bool) -> Site {
    let mut site = Site::new();
    let on = format!("{}\n[analysis]\nenabled = {enabled}\n", site.text);
    site.config = Config::from_toml_str(&on).unwrap();
    site
}

fn views(tuning: &mut Tuning) -> super::super::AnalysisProbe {
    let probe = super::super::AnalysisProbe::default();
    tuning.analysis_probe = Some(Arc::clone(&probe));
    probe
}

/// Records `cam-ok` with a sub stream and an event source of its own; `decoder` is what the analysis starts.
async fn record(decoder: &FakeDecoder, enabled: bool) {
    let log = ThreadLog::start();
    let site = site(enabled);
    let (tx, rx) = mpsc::unbounded_channel();
    let (sub_tx, sub_rx) = mpsc::unbounded_channel();
    let (sub, counters) = Src::new(Script::Frames(Some(sub_rx)));
    let mut tuning = quick();
    tuning.analysis = decoder.tuning(Path::new("/bin/true"));
    let probe = views(&mut tuning);
    let input = CameraInput {
        registration: None,
        camera: camera_with_sub("cam-ok"),
        source: Src::live(rx),
        sub: Some(sub),
    };
    let (motion, source) = mpsc::unbounded_channel();
    let (wall, mono) = (Arc::new(AtomicI64::new(now_ms())), InstantClock::new());
    let events = events_of(mono, &wall, vec![("cam-ok", Scripted(source))]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = site.start_events(vec![input], events, tuning, listener, addr, StatvfsUsage);
    for f in frames(0, 21, base()) {
        tx.send(f).unwrap();
    }
    for f in frames(0, 12, base() + 500) {
        sub_tx.send(f).unwrap();
    }
    let opens = || counters.opens.load(Ordering::SeqCst);
    if enabled {
        eventually("a decoder runs", || async { !decoder.starts().is_empty() }).await;
        assert_eq!(opens(), 1);
    }
    eventually("two segments closed", || async {
        let (_, body) = svc.get("/api/v1/recordings?camera=cam-ok").await;
        body["segments"].as_array().is_some_and(|s| s.len() == 2)
    })
    .await;
    if !enabled {
        assert_eq!((opens(), decoder.starts().len()), (0, 0), "switched off");
        assert_eq!(*probe.lock().unwrap()[0].1.state.borrow(), State::Disabled);
    }
    // The event is told, stored and served while the decoder does what it does.
    let mut ws = Ws::connect(svc.addr, &svc.token).await;
    let snapshot = ws.until("snapshot").await;
    assert_eq!(snapshot["events"].as_array().unwrap().len(), 0);
    let at = wall.load(Ordering::SeqCst);
    motion.send(Ok(motion_starts("cam-ok", at, &mono))).unwrap();
    let told = ws.until("event").await;
    assert_eq!(
        (&told["change"], &told["event"]["started_at"]),
        (&"opened".into(), &at.into())
    );
    eventually("the event is stored", || async {
        let (_, body) = svc.get("/api/v1/events?camera=cam-ok").await;
        body["events"]
            .as_array()
            .is_some_and(|e| e.len() == 1 && e[0]["started_at"] == at)
    })
    .await;
    // The viewer of the same stream joins the session that is there, or starts it.
    let mut viewer = open_viewer(svc.addr, &svc.token, "?stream=sub").await;
    assert_eq!(read_head(&mut viewer).await.0, 200);
    assert_eq!(opens(), 1, "the camera has a second sub session");
    let (_, c) = svc.get("/api/v1/cameras/cam-ok").await;
    assert_eq!(c["connection"]["state"], "streaming");
    assert!(c["connection"]["last_failure"].is_null(), "{c}");
    let (took, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    assert!(took < secs(10), "{took:?}");
    assert_eq!(site.files(".mp4"), 3, "the recording is complete");
    decoder.assert_reaped();
    assert!(counters.dropped.load(Ordering::SeqCst), "released");
    assert!(!log.text().contains("192.0.2."), "{}", log.text());
    let judge_ended = log.matching(&["judge of the motion events has ended"]);
    assert_eq!(judge_ended, [""; 0], "a clean stop, or no analysis at all");
}

/// Whatever the decoder does, the camera records, its events come, its live view starts, and one sub session serves both.
#[tokio::test]
async fn analysis_and_viewer_share_one_session_and_no_decoder_disturbs_the_camera() {
    for body in [
        // Good, crashing, hanging and flooding.
        "cat >/dev/null",
        "exit 3",
        "exec sleep 600",
        "head -c 4000000 /dev/zero >&2",
    ] {
        record(&FakeDecoder::new(body), true).await;
    }
}

#[tokio::test]
async fn with_the_analysis_off_no_session_and_no_child_is_started() {
    record(&FakeDecoder::new("cat >/dev/null"), false).await;
}

/// `serve` joins the analysis, the judges and the engine (#824): once the camera has a result, a motion event is told as
/// being judged. The video has its own clock, one second per fragment, and each second is sent when the reports of the
/// last one are there, so the host's speed does not matter.
#[tokio::test]
async fn an_event_of_an_analysed_camera_waits_for_its_verdict() {
    let site = site(true);
    let decoder = FakeDecoder::new(LOCKSTEP);
    let (main, rx) = mpsc::unbounded_channel();
    let (video, sub) = mpsc::unbounded_channel();
    let mut tuning = quick();
    tuning.analysis = decoder.tuning(Path::new("/bin/true"));
    tuning.analysis_clock = Some(super::super::TestClock(Arc::new(LivePace::default())));
    let probe = views(&mut tuning);
    let input = CameraInput {
        registration: None,
        camera: camera_with_sub("cam-ok"),
        source: Src::live(rx),
        sub: Some(Src::new(Script::Frames(Some(sub))).0),
    };
    let (motion, source) = mpsc::unbounded_channel();
    let (wall, mono) = (Arc::new(AtomicI64::new(now_ms())), InstantClock::new());
    let events = events_of(mono, &wall, vec![("cam-ok", Scripted(source))]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = site.start_events(vec![input], events, tuning, listener, addr, StatvfsUsage);
    let mut ws = Ws::connect(svc.addr, &svc.token).await;
    ws.until("snapshot").await;
    let mut reader = probe.lock().unwrap()[0].1.reports.reader();
    let send = |n: u32| {
        for to in [&main, &video] {
            to.send(frames(n, 1, base()).remove(0)).unwrap();
        }
    };
    let until_pending = async {
        // The hub gives a picture out when the next one tells how long it lasts.
        send(0);
        for n in 1.. {
            send(n);
            let mut is_valid = false;
            for _ in 0..5 {
                let Some(Read::Report(arrived)) = reader.next().await else {
                    panic!("the reports ended or were missed");
                };
                is_valid = !matches!(arrived.report.report().activity, Activity::WarmingUp);
            }
            if !is_valid {
                continue;
            }
            // The lease may still be on its way to the engine; then the next event is the one.
            let at = wall.load(Ordering::SeqCst);
            motion.send(Ok(motion_starts("cam-ok", at, &mono))).unwrap();
            if ws.until("event").await["event"]["verdict"] == "pending" {
                return;
            }
            let lost = SourceItem::Lost {
                camera: CameraId::new("cam-ok").unwrap(),
                source: EventSource::Onvif,
                at: Arrival {
                    wall: UnixMs::new(at).unwrap(),
                    mono: mono.now(),
                },
            };
            motion.send(Ok(lost)).unwrap();
            while ws.until("event").await["change"] != "closed" {}
        }
    };
    tokio::time::timeout(2 * GUARD, until_pending)
        .await
        .expect("no event waited for a verdict");
    let (_, result) = svc.shutdown().await;
    assert_eq!(result.unwrap(), Stopped::Clean);
    decoder.assert_reaped();
}

// ---- a real decoder ----

const CLIP: &[u8] = include_bytes!("../../../../wardenlens-decode/tests/fixtures/moving.mp4");

/// The payload of every box of this kind; `avcC` lies deep in the header, so it is searched for by name.
fn payloads(clip: &[u8], kind: [u8; 4]) -> Vec<&[u8]> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(next) = clip[at..].windows(4).position(|w| *w == kind) {
        let name = at + next;
        let size = u32::from_be_bytes(clip[name - 4..name].try_into().unwrap());
        let end = name - 4 + usize::try_from(size).unwrap();
        found.push(&clip[name + 4..end]);
        at = end;
    }
    found
}

/// Picture `n` of the clip, played again and again, 10 per second.
fn picture(n: u32) -> Frame {
    picture_of(CLIP, n)
}

/// The same of another clip whose every tenth picture is a keyframe.
fn picture_of(clip: &[u8], n: u32) -> Frame {
    let samples = payloads(clip, *b"mdat");
    let params = (n == 0).then(|| {
        // One SPS after 6 bytes, then the number of PPSs and one PPS, each with its length.
        let avcc = payloads(clip, *b"avcC")[0];
        let unit = |at: usize| {
            let len = usize::from(u16::from_be_bytes([avcc[at], avcc[at + 1]]));
            avcc[at + 2..at + 2 + len].to_vec()
        };
        let sps = unit(6);
        let pps = unit(6 + 2 + sps.len() + 1);
        H264Params::new(sps, pps)
    });
    Frame::new(
        samples[usize::try_from(n).unwrap() % samples.len()].to_vec(),
        n.is_multiple_of(10),
        n * 9000,
        Timestamp::from_unix_millis(base() + i64::from(n) * 100),
        params,
        n == 0,
    )
}

/// The product's launcher with its sandbox if `WARDENLENS_TEST_DECODER` names a static ffmpeg (absolute path, built as
/// ADR 0017 section 2 says; run `cargo build -p wardenlens-cli` before),
/// else the system's ffmpeg without the sandbox, as in `wardenlens-decode/tests/real_decoder.rs`.
fn real_decoder() -> Option<(FakeDecoder, PathBuf)> {
    let program = std::env::var_os("WARDENLENS_TEST_DECODER").map(PathBuf::from);
    if let Some(program) = program {
        let test = std::env::current_exe().unwrap();
        let mut above = test.ancestors().skip(1).map(|dir| dir.join("wardenlens"));
        let binary = above
            .find(|path| path.is_file())
            .expect("run `cargo build -p wardenlens-cli` first");
        // The test runner may leave descriptors open, which the launcher refuses.
        let script = format!(
            "for f in /proc/$$/fd/*; do n=${{f##*/}}; [ $n -gt 2 ] && [ $n -lt 10 ] && eval \"exec $n>&-\"; done\nexec '{}' \"$@\"",
            binary.display()
        );
        eprintln!("the decoder runs in the sandbox");
        return Some((FakeDecoder::new(&script), program));
    }
    let found = Command::new("ffmpeg").arg("-version").output();
    if !found.is_ok_and(|o| o.status.success()) {
        let required = std::env::var_os("WARDENLENS_REQUIRE_DECODER").is_some_and(|v| v == "1");
        assert!(
            !required,
            "WARDENLENS_REQUIRE_DECODER=1, but there is no ffmpeg"
        );
        eprintln!("SKIPPED: there is no ffmpeg");
        return None;
    }
    let path = std::env::var("PATH").unwrap();
    let args: Vec<_> = DECODER_ARGS.iter().map(|a| format!("'{a}'")).collect();
    let script = format!("PATH='{path}' exec ffmpeg {}", args.join(" "));
    eprintln!("the decoder runs without the sandbox");
    Some((FakeDecoder::new(&script), PathBuf::from("/bin/true")))
}

/// The time of the camera, which the test sets.
#[derive(Clone, Default)]
struct SetByHand(Arc<AtomicU64>);

impl MonotonicClock for SetByHand {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(self.0.load(Ordering::SeqCst))
    }
}

/// Synthetic video through the hub, the real decoder and the analyser: after the warm-up the moving parts are seen.
#[tokio::test]
async fn a_real_decoder_shows_what_moves() {
    let Some((decoder, program)) = real_decoder() else {
        return;
    };
    let (camera, frames) = mpsc::unbounded_channel();
    let bench = Bench::new(Script::Hangs, &decoder.tuning(Path::new("/none")));
    let (src, _counters) = Src::new(Script::Frames(Some(frames)));
    let id = CameraId::new("cam-real").unwrap();
    let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
    let config = SupervisorConfig::default();
    let spec = SubSpec::new(id.clone(), src, limits, config, 7, bench.cancel.clone());
    let (_main, main) = watch::channel(RUNS);
    let input = Input {
        id,
        sub: Some(SubCamera::spawn(spec).0),
        main,
    };
    let clock = SetByHand::default();
    let tuning = decoder.tuning(&program);
    let service = analysis::start([input], true, &tuning, &clock, &bench.cancel);
    let view = service.views[0].1.clone();
    let mut reader = view.reports.reader();
    let (mut reports, mut valid, mut moving) = (0_u32, 0, 0);
    for n in 0..90 {
        clock.0.store(u64::from(n) * 100, Ordering::SeqCst);
        camera.send(picture(n)).unwrap();
        // The pace of a camera: ffmpeg holds up to a second of video back. The time limit only keeps the video going
        // when it holds back more.
        let due = (n / 2).saturating_sub(4);
        while reports < due {
            let next = tokio::time::timeout(Duration::from_millis(500), reader.next()).await;
            let Ok(Some(read)) = next else { break };
            let Read::Report(arrived) = read else {
                panic!("{read:?}")
            };
            reports += 1;
            if let Activity::Valid(frame) = arrived.report.report().activity {
                valid += 1;
                moving += u32::from(!frame.cells().is_empty());
            }
        }
    }
    bench.cancel.cancel();
    assert!(service.stop(Instant::now() + secs(10)).await);
    decoder.assert_reaped();
    eprintln!("{reports} reports, {valid} with a result, {moving} with movement");
    assert_eq!(decoder.starts().len(), 1, "{:?}", view.state.borrow());
    assert!(reports >= 35 && valid >= 8, "{reports}, {valid}");
    assert!(moving * 2 > valid, "{moving} of {valid}");
}

mod adversary;
mod adversary_908;
mod adversary_r2;
mod adversary_r3;
mod lost_video_858;
mod refusals;
mod restart_827;
