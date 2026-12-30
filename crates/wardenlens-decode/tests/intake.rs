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
use common::{Fake, FakeClock, FakeVideo, Step, next, video};
use ffmpeg::{at, clip, ffmpeg, harm};
use tokio::time::{Instant, sleep, timeout};
use wardenlens_core::live::{LiveEndReason, LiveError};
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
