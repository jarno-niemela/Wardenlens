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
#[tokio::test]
async fn a_session_that_is_given_up_while_video_arrives_leaves_some_unseen() {
    for is_silent in [false, true] {
        let decoder = FakeDecoder::new(LOCKSTEP);
        let mut camera = Lockstep::new(&decoder);
        camera.second().await;
        let _viewer = camera.bench.sub.acquire().await.unwrap();
        if is_silent {
            tokio::time::sleep(ms(1100)).await;
        }
        let child = Path::new("/proc").join(&decoder.starts()[0]);
        camera.bench.main.send_replace(DOWN);
        eventually("the child ends", || async { !child.exists() }).await;
        tokio::time::sleep(ms(100)).await;
        let video = *camera.bench.view.reports.video().borrow();
        assert_eq!(video.frames, 5);
        assert_eq!(video.unseen_after.is_some(), !is_silent, "{video:?}");
        camera.bench.stop().await;
    }
}

/// The first decoder gives frames without end, and the supervisor throws the one away that is ahead of the video. Whoever
/// counts the reports must not wait for it, or no loss of this camera would be complete again.
#[tokio::test]
async fn a_loss_is_complete_again_after_a_decoder_that_gave_too_much() {
    let body = format!("[ $(wc -l < \"$dir/starts\") -gt 1 ] || exec cat /dev/zero\n{LOCKSTEP}");
    let decoder = FakeDecoder::new(&body);
    let mut camera = Lockstep::new(&decoder);
    camera.send();
    eventually("the second decoder starts", || async {
        decoder.starts().len() == 2
    })
    .await;
    let mut reports = 0;
    for _ in 0..3 {
        camera.send();
        while let Ok(read) = tokio::time::timeout(ms(400), camera.reader.next()).await {
            assert!(matches!(read, Some(Read::Report(_))), "{read:?}");
            reports += 1;
        }
    }
    assert!(reports > 15, "{reports}: those of the first decoder too");
    tokio::time::sleep(ms(1100)).await;
    let video = *camera.bench.view.reports.video().borrow();
    assert_eq!(video.frames, reports);
    assert_eq!(camera.reader.silence(), Silence::Complete, "{video:?}");
    camera.bench.stop().await;
}

/// The plant moves for 14 s in front of a camera, and then the connection breaks. The analysis alone reports it. Returns
/// the verdict from before that and from 7 s after it, when the lease has run out.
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
    let mut world = World::watching(service.views[0].1.clone(), clock).await;
    let begin = Instant::now();
    for n in 0..140 {
        tokio::time::sleep_until(begin + ms(100) * n).await;
        let mut frame = picture_of(PLANT, n);
        // The hub keeps the last picture, so this is the last one that the decoder gets.
        if is_damaged && n == 138 {
            frame = damaged(frame);
        }
        camera.send(frame).unwrap();
        if n == 90 {
            world.moves(&[EventSource::Analysis]);
        }
    }
    let before = world.verdict(1).await;
    drop(camera);
    world.nothing(7_000).await;
    let after = world.stored_verdict(1).await;
    bench.cancel.cancel();
    assert!(service.stop(Instant::now() + secs(10)).await);
    world.stop().await;
    decoder.assert_reaped();
    Some((before, after))
}

/// The same picture without its content: every byte after the head of the NAL unit is zero.
fn damaged(mut frame: Frame) -> Frame {
    frame.data[5..].fill(0);
    frame
}

/// A real decoder, the analysis, the judge and the engine in one piece.
#[tokio::test]
async fn the_last_picture_before_a_loss_decides_whether_the_event_stays_filtered() {
    let (sound, corrupt) = tokio::join!(verdicts_of(false), verdicts_of(true));
    let (Some(sound), Some(corrupt)) = (sound, corrupt) else {
        return;
    };
    let words = |before: &str, after: &str| (before.to_owned(), after.to_owned());
    assert_eq!(sound, words("filtered usual_motion", "filtered"));
    assert_eq!(corrupt, words("filtered usual_motion", "none"));
}
