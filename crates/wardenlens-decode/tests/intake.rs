//! What the supervisor says about the video that no frame shows (ADR 0019 section 4). The times are real, because a child knows no others.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test code on synthetic data; panics are failures"
)]

mod common;
mod ffmpeg;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use common::{Fake, FakeClock, FakeVideo, Step, next, session, video};
use ffmpeg::{Ticking, at, clip, ffmpeg, harm};
use tokio::time::{Instant, sleep, timeout};
use wardenlens_core::live::{LiveEndReason, LiveError};
use wardenlens_core::time::{MonoMs, MonotonicClock};
use wardenlens_decode::{Decoder, DecoderEvent, Intake, supervise};

const STEP: Duration = Duration::from_millis(200);

/// Takes the events for so long, and says how many of them were frames.
async fn take(decoder: &mut Decoder, time: Duration) -> u64 {
    let end = Instant::now() + time;
    let mut frames = 0;
    while let Ok(Some(event)) = timeout(
        end.saturating_duration_since(Instant::now()),
        decoder.next(),
    )
    .await
    {
        frames += u64::from(matches!(event, DecoderEvent::Frame(_)));
    }
    frames
}

/// Five pictures per second at live pace; those from `bad` on cannot be decoded.
fn live(clip: &[Vec<u8>], count: usize, bad: usize) -> Vec<Step> {
    let fragment = |i: usize| {
        let bytes = clip[i % clip.len()].clone();
        let bytes = if i < bad { bytes } else { harm(&bytes, 0) };
        let tfdt = u64::try_from(i).unwrap() * 18_000;
        [
            Step::Silence(STEP),
            Step::Fragment {
                tfdt,
                duration: 18_000,
                bytes: at(bytes, tfdt),
            },
        ]
    };
    (0..count).flat_map(fragment).collect()
}

/// A camera that goes silent leaves the last second inside ffmpeg, and that is nothing special.
#[tokio::test]
async fn ffmpeg_counts_as_empty_when_the_camera_goes_silent() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    let (mut decoder, _work) = common::start_with(&fake, init, live(&clip, 15, 15));
    let intake = decoder.intake();
    let frames = take(&mut decoder, STEP * 15 + Duration::from_millis(1500)).await;
    let last = *intake.borrow();
    assert!(
        (5..15).contains(&frames),
        "{frames}: ffmpeg holds nothing back"
    );
    assert_eq!(last.frames, frames);
    assert!(!last.holds, "{last:?}");
    assert_ne!(last.unseen_after, Some(last.frames), "{last:?}");
}

/// The case of the security review of #858.
#[tokio::test]
async fn video_that_ffmpeg_cannot_decode_goes_unseen() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    let (mut decoder, _work) = common::start_with(&fake, init, live(&clip, 27, 12));
    let intake = decoder.intake();
    let frames = take(&mut decoder, STEP * 27 + Duration::from_millis(1500)).await;
    let last = *intake.borrow();
    assert!((3..=14).contains(&frames), "{frames}");
    assert_eq!(last.unseen_after, Some(frames), "{last:?}");
    assert!(last.holds, "{last:?}");
}

/// One frame, and then the child does nothing, whether it takes the video or not.
#[tokio::test]
async fn a_hanging_decoder_leaves_video_unseen() {
    let one = "head -c 5 > /dev/null; head -c 115200 /dev/zero";
    for (then, size) in [("exec cat 3>&1 > /dev/null", 1), ("exec sleep 60", 200_000)] {
        let fake = Fake::new(&format!("{one}; {then}"));
        let mut steps = Vec::new();
        for fragment in video(25, size) {
            steps.extend([fragment, Step::Silence(Duration::from_millis(100))]);
        }
        let (mut decoder, _work) = common::start(&fake, steps);
        let intake = decoder.intake();
        assert_eq!(take(&mut decoder, Duration::from_millis(3500)).await, 1);
        let last = *intake.borrow();
        assert_eq!(last.frames, 1, "{then}");
        assert!(last.holds, "{then}: {last:?}");
    }
}

/// Every session gives one frame and ends with `end`; the second one gets its video `wait` after it asks for it. Returns what is known then.
async fn second_session(end: LiveEndReason, wait: Duration) -> [Intake; 2] {
    let fake =
        Fake::new("head -c 5 > /dev/null; head -c 115200 /dev/zero; exec cat 3>&1 > /dev/null");
    let asked = AtomicUsize::new(0);
    let (mut decoder, work) = supervise(fake.command(), FakeClock::default(), move || {
        let wait = match asked.fetch_add(1, Ordering::SeqCst) {
            0 => Duration::ZERO,
            _ => wait,
        };
        async move {
            sleep(wait).await;
            let mut steps = video(1, 1);
            steps.push(Step::End(end));
            Ok(FakeVideo::new(Bytes::from_static(b"init"), steps))
        }
    });
    tokio::spawn(work);
    let intake = decoder.intake();
    let mut known = [Intake::default(); 2];
    for known in &mut known {
        assert!(matches!(next(&mut decoder).await, DecoderEvent::Frame(_)));
        assert!(matches!(next(&mut decoder).await, DecoderEvent::Ended(_)));
        *known = *intake.borrow();
    }
    known
}

#[tokio::test]
async fn a_new_session_that_finds_video_at_once_has_missed_some() {
    let lost = LiveEndReason::SourceLost;
    let [first, second] = second_session(lost, Duration::ZERO).await;
    assert_eq!((first.frames, first.unseen_after), (1, None));
    assert_eq!((second.frames, second.unseen_after), (2, Some(1)));
    // It waited for the camera.
    let [_, second] = second_session(lost, Duration::from_millis(1100)).await;
    assert_eq!((second.frames, second.unseen_after), (2, None));
}

#[tokio::test]
async fn a_session_that_ends_while_video_goes_on_leaves_some_unseen() {
    let [first, _] = second_session(LiveEndReason::Lagged, Duration::from_millis(1100)).await;
    assert_eq!((first.frames, first.unseen_after), (1, Some(1)));
}

/// Nobody knows then whether there is video.
#[tokio::test]
async fn a_camera_that_cannot_be_asked_leaves_nothing_unseen() {
    let fake = Fake::new("exit 1");
    let (mut decoder, work) = supervise(fake.command(), FakeClock::default(), || async {
        Err::<FakeVideo, _>(LiveError::SourceUnavailable)
    });
    tokio::spawn(work);
    for _ in 0..2 {
        assert!(matches!(next(&mut decoder).await, DecoderEvent::Ended(_)));
    }
    assert_eq!(*decoder.intake().borrow(), Intake::default());
}

/// Video that cannot be decoded, in bursts of five pictures. It is as long as steady video that goes unseen.
#[tokio::test]
async fn undecodable_video_in_bursts_goes_unseen_like_steady_video() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    let unseen = async |pause: u64, bad: usize| {
        let mut steps = live(&clip, 10, 10);
        let bursts = live(&clip, 25, bad).split_off(20);
        for (i, burst) in bursts.chunks(10).enumerate() {
            // The first one follows at live pace.
            let wait = if i == 0 { 200 } else { pause };
            steps.push(Step::Silence(Duration::from_millis(wait)));
            let video = burst.iter().filter(|s| matches!(s, Step::Fragment { .. }));
            steps.extend(video.cloned());
        }
        let (mut decoder, _work) = common::start_with(&fake, init.clone(), steps);
        let intake = decoder.intake();
        take(
            &mut decoder,
            STEP * 10 + Duration::from_millis(2 * pause + 700),
        )
        .await;
        intake.borrow().unseen_after.is_some()
    };
    let told = tokio::join!(
        unseen(1000, 10),
        unseen(1100, 10),
        unseen(1200, 10),
        unseen(1000, 25),
        unseen(1200, 25),
    );
    assert_eq!(
        told,
        (true, true, true, false, false),
        "the last two are sound"
    );
}

/// Sound video, whatever its rate and wherever it stops: ffmpeg gives all of it at the end of its input.
#[tokio::test]
async fn a_sound_video_leaves_nothing_unseen_when_it_ends() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    for (fps, count) in [
        (5, 25),
        (7, 30),
        (7, 31),
        (10, 31),
        (12, 33),
        (15, 37),
        (15, 38),
        (25, 51),
    ] {
        let ticks = 90_000 / fps;
        let fragment = |i: u64| {
            let bytes = clip[usize::try_from(i).unwrap() % clip.len()].clone();
            let duration = u32::try_from(ticks).unwrap();
            Step::Fragment {
                tfdt: i * ticks,
                duration,
                bytes: at(bytes, i * ticks),
            }
        };
        let live = |i| [fragment(i), fake.settled()];
        let mut steps: Vec<_> = (0..count).flat_map(live).collect();
        steps.push(Step::End(LiveEndReason::SourceLost));
        let mut video = Some(FakeVideo::new(init.clone(), steps));
        // It arrives at its own pace.
        let clock = Ticking::new(1000 / fps);
        let (mut decoder, work) = supervise(fake.command(), clock, move || {
            let video = video.take().ok_or(LiveError::SourceUnavailable);
            async move { video }
        });
        let work = tokio::spawn(work);
        let intake = decoder.intake();
        let (frames, ended) = session(&mut decoder).await;
        let last = *intake.borrow();
        work.abort();
        let context = format!("{fps} fps, {count}: {} frames, {ended:?}", frames.len());
        assert_eq!((last.unseen_after, last.holds), (None, false), "{context}");
        assert_eq!(
            last.frames,
            u64::try_from(frames.len()).unwrap(),
            "{context}"
        );
    }
}

/// The last picture but one is corrupt. ffmpeg gives a frame for every fifth of a second all the same, so only the mark on the last ones says so.
#[tokio::test]
async fn a_damaged_end_of_the_video_is_unseen_when_the_input_ends() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    let mut steps = Vec::new();
    let mut video = live(&clip, 26, 25);
    video.extend(live(&clip, 27, 27).split_off(52));
    for step in video {
        // At the speed of the decoder instead of the pace of the camera.
        steps.push(match step {
            Step::Silence(_) => fake.settled(),
            fragment => fragment,
        });
    }
    steps.push(Step::End(LiveEndReason::SourceLost));
    let mut video = Some(FakeVideo::new(init, steps));
    let (mut decoder, work) = supervise(fake.command(), Ticking::new(200), move || {
        let video = video.take().ok_or(LiveError::SourceUnavailable);
        async move { video }
    });
    let work = tokio::spawn(work);
    let intake = decoder.intake();
    let (frames, ended) = session(&mut decoder).await;
    let last = *intake.borrow();
    work.abort();
    assert_eq!(frames.len(), 27, "{ended:?}");
    assert!(last.unseen_after.is_some(), "{last:?}");
}

/// The camera is silent for 3 s and then goes on in the same session. Its last video before that comes out only now, too late to be judged.
#[tokio::test]
async fn the_end_of_the_video_before_a_silence_goes_unseen_when_the_camera_goes_on() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    let unseen = async |silence: u64, bad: usize, fps: u64| {
        let ticks = 90_000 / fps;
        let mut steps = Vec::new();
        for i in 0..45_u64 {
            let n = usize::try_from(i).unwrap();
            let bytes = clip[n % clip.len()].clone();
            // The good picture after the silence is a keyframe.
            let is_bad = (30 - bad..30).contains(&n);
            let bytes = if is_bad { harm(&bytes, 0) } else { bytes };
            let gap = if n < 30 { 0 } else { silence * 90 };
            let tfdt = i * ticks + gap;
            let wait = 1000 / fps + if n == 30 { silence } else { 0 };
            steps.push(Step::Silence(Duration::from_millis(wait)));
            steps.push(Step::Fragment {
                tfdt,
                duration: u32::try_from(ticks).unwrap(),
                bytes: at(bytes, tfdt),
            });
        }
        let (mut decoder, _work) = {
            let video = FakeVideo::new(init.clone(), steps);
            let mut video = Some(video);
            let (decoder, work) = supervise(fake.command(), Real(Instant::now()), move || {
                let video = video.take().ok_or(LiveError::SourceUnavailable);
                async move { video }
            });
            (decoder, tokio::spawn(work))
        };
        let intake = decoder.intake();
        let frames = take(
            &mut decoder,
            Duration::from_millis(45_000 / fps + silence + 500),
        )
        .await;
        assert!(frames > 16, "{frames}: it did not go on");
        intake.borrow().unseen_after.is_some()
    };
    let told = tokio::join!(
        unseen(0, 0, 10),
        unseen(3000, 0, 10),
        unseen(3000, 0, 7),
        unseen(3000, 1, 10)
    );
    assert_eq!(told, (false, true, true, true));
}

/// The clock of the children.
struct Real(Instant);

impl MonotonicClock for Real {
    fn now(&self) -> MonoMs {
        MonoMs::from_millis(u64::try_from(self.0.elapsed().as_millis()).unwrap())
    }
}

/// The session ends while a frame waits for the consumer, who never gets it.
#[tokio::test]
async fn a_frame_that_is_not_given_out_is_unseen_and_not_counted() {
    let fake = Fake::new(
        "head -c 14 > /dev/null; head -c 576000 /dev/zero; echo x >&2; exec cat /dev/zero >&2",
    );
    let (mut decoder, work) = common::start(&fake, video(12, 1));
    let intake = decoder.intake();
    // Two frames are queued and the third waits, when the flood on the other pipe ends the session.
    let count = async {
        let mut intake = decoder.intake();
        intake
            .wait_for(|i| i.unseen_after.is_some())
            .await
            .unwrap()
            .frames
    };
    let counted = timeout(common::GUARD, count).await.unwrap();
    let (frames, ended) = session(&mut decoder).await;
    work.abort();
    let given = u64::try_from(frames.len()).unwrap();
    assert_eq!((given, counted), (2, 2), "{ended:?}");
    assert_eq!(intake.borrow().unseen_after, Some(2));
}
