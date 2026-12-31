//! #858 (ADR 0019 section 4): what is known when video is lost, from the camera to the verdict.

use wardenlens_core::events::EventSource;

use super::super::super::judge::tests::World;
use super::*;

/// The block of 3x3 cells that [`learned`](super::super::super::judge::tests::learned) knows.
const PLANT: &[u8] = include_bytes!("../../../../../wardenlens-decode/tests/fixtures/plant.mp4");

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The main stream is lost, so the analysis gives its session up. A viewer has the sub stream too, and it may go on.
///
/// On paused time: a busy host may need a second for what lies between the last video and the loss (#908).
#[test]
fn a_session_that_is_given_up_while_video_arrives_leaves_some_unseen() {
    guarded(true, || async {
        for is_silent in [false, true] {
            let still = StandStill::new();
            let decoder = FakeDecoder::new(LOCKSTEP);
            let mut camera = Lockstep::new(&decoder);
            camera.second().await;
            let _viewer = camera.bench.sub.acquire().await.unwrap();
            tokio::time::advance(ms(if is_silent { 1000 } else { 999 })).await;
            camera.bench.main.send_replace(DOWN);
            ended(&decoder.starts()[0]).await;
            drop(still);
            settle().await;
            let video = *camera.bench.view.reports.video().borrow();
            assert_eq!(video.frames, 5);
            assert_eq!(video.unseen_after.is_some(), !is_silent, "{video:?}");
            camera.bench.stop().await;
        }
    });
}

/// The first decoder gives frames without end, and the supervisor throws the one away that is ahead of the video. Whoever
/// counts the reports must not wait for it, or no loss of this camera would be complete again.
///
/// On paused time, and each decoder waits for its video: how soon a child gets its turn says nothing here (#908).
#[test]
fn a_loss_is_complete_again_after_a_decoder_that_gave_too_much() {
    guarded(true, || async {
        let still = StandStill::new();
        let flood = "[ $(wc -l < \"$dir/starts\") -gt 1 ] || exec cat /dev/zero";
        let body = LOCKSTEP.replace("then head", &format!("then {flood}; head"));
        let decoder = FakeDecoder::new(&body);
        let mut camera = Lockstep::new(&decoder);
        camera.send();
        // One second of video allows for frames up to one second after it.
        for n in 0..FLOOD {
            let read = camera.reader.next().await;
            assert!(matches!(read, Some(Read::Report(_))), "{n}: {read:?}");
        }
        ended(&decoder.starts()[0]).await;
        // The wait before the second decoder.
        tokio::time::advance(secs(1)).await;
        for _ in 0..3 {
            camera.second().await;
        }
        drop(still);
        tokio::time::sleep(ms(1100)).await;
        assert_eq!(decoder.starts().len(), 2);
        let video = *camera.bench.view.reports.video().borrow();
        assert_eq!(video.frames, FLOOD + 3 * 5);
        assert_eq!(camera.reader.silence(), Silence::Complete, "{video:?}");
        // The time also stands still while the second child is killed.
        let _still = StandStill::new();
        camera.bench.stop().await;
    });
}

/// The frames of the decoder that gives too much: those of its 1 s of video, and those of the second after it.
const FLOOD: u64 = 11;

/// How long the time may stand still for one picture or for the end of a child: a hang guard in real time.
const STILL: Duration = Duration::from_secs(60);

/// The plant moves for 14 s in front of a camera, and then the connection breaks. The analysis alone reports it. Returns
/// the verdict from before the last two pictures, and from 7 s after the loss, when the lease has run out.
///
/// On paused time, which stands still while the decoder works: how fast the host is says nothing about the video (#908).
async fn verdicts_of(is_damaged: bool) -> Option<(String, String)> {
    let (decoder, program) = real_decoder()?;
    let (camera, frames) = mpsc::unbounded_channel();
    let bench = Bench::new(Script::Hangs, &decoder.tuning(Path::new("/none")));
    let script = Script::FramesThen(Some(frames), IngestError::OpenFailed);
    let (src, _counters) = Src::new(script);
    let id = CameraId::new("cam-a").unwrap();
    let limits = LiveLimits::new(LiveLimitsInput::default()).unwrap();
    let config = SupervisorConfig::default();
    let spec = SubSpec::new(id.clone(), src, limits, config, 7, bench.cancel.clone());
    let (_main, main) = watch::channel(RUNS);
    let input = Input {
        id,
        sub: Some(SubCamera::spawn(spec).0),
        main,
    };
    let (clock, tuning) = (InstantClock::new(), decoder.tuning(&program));
    let service = analysis::start([input], true, &tuning, &clock, &bench.cancel);
    let mut view = service.views[0].1.clone();
    let mut video = view.reports.video();
    let mut world = World::watching(view.clone(), clock).await;
    let mut before = String::new();
    for n in 0..140 {
        if n == 138 {
            // Before the damaged picture: the decoder may complain of it sooner than it gives the frames before it.
            before = world.verdict(1).await;
        }
        let mut frame = picture_of(PLANT, n);
        // The hub keeps the last picture, so this is the last one that the decoder gets.
        if is_damaged && n == 138 {
            frame = damaged(frame);
        }
        let mut still = StandStill::at_most(STILL);
        camera.send(frame).unwrap();
        if n == 90 {
            world.moves(&[EventSource::Analysis]);
        }
        // ffmpeg gives its first frames for picture 22, and from then on one for every second picture. It holds back 6 to
        // 8 pictures; 2 more are allowed here.
        let due = if n < 24 { 0 } else { (n - 10) / 2 };
        let failed = tokio::select! {
            biased;
            came = video.wait_for(|v| v.frames >= u64::from(due)) => came.err().map(|_| "the analysis has ended"),
            () = still.is_over() => Some("they did not come"),
        };
        if let Some(why) = failed {
            let seen = video.borrow().frames;
            panic!("picture {n}: {due} frames are due, {seen} were seen: {why}");
        }
        drop(still);
        tokio::time::sleep(ms(100)).await;
    }
    drop(camera);
    let lost = Instant::now();
    // The analysis gives the lease up after two connections that failed. The decoder then puts out what it held back.
    let given_up = view.state.wait_for(|s| *s == State::SourceDown).await;
    assert!(given_up.is_ok(), "the analysis has ended");
    drop(given_up);
    ended(&decoder.starts()[0]).await;
    tokio::time::sleep_until(lost + secs(7)).await;
    let after = world.stored_verdict(1).await;
    bench.cancel.cancel();
    assert!(service.stop(Instant::now() + secs(10)).await);
    world.stop().await;
    decoder.assert_reaped();
    Some((before, after))
}

/// Waits for the end of the child `pid`, while the time stands still.
async fn ended(pid: &str) {
    let child = Path::new("/proc").join(pid);
    let waits = move || {
        let begin = std::time::Instant::now();
        while child.exists() {
            assert!(
                begin.elapsed() < STILL,
                "{} is still there",
                child.display()
            );
            std::thread::sleep(ms(5));
        }
    };
    tokio::task::spawn_blocking(waits).await.unwrap();
}

/// The same picture without its content: every byte after the head of the NAL unit is zero.
fn damaged(mut frame: Frame) -> Frame {
    frame.data[5..].fill(0);
    frame
}

/// A real decoder, the analysis, the judge and the engine in one piece: 14 s of video, and what is left of the event.
fn is_left(is_damaged: bool, expected: &'static str) {
    guarded_for(WHOLE_RUN, true, move || async move {
        if let Some((before, after)) = Box::pin(verdicts_of(is_damaged)).await {
            assert_eq!(
                (before.as_str(), after.as_str()),
                ("filtered usual_motion", expected)
            );
        }
    });
}

#[test]
fn an_event_stays_filtered_when_the_last_picture_before_a_loss_is_sound() {
    is_left(false, "filtered");
}

#[test]
fn an_event_is_shown_when_the_last_picture_before_a_loss_is_damaged() {
    is_left(true, "none");
}
