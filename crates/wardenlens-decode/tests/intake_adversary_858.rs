//! Attacks on what the supervisor says of the video that no frame shows (#858, ADR 0019 section 4). The times are
//! real, because a child knows no others; no test depends on how long something takes.

#![expect(
    clippy::unwrap_used,
    clippy::print_stderr,
    reason = "test code on synthetic data; panics are failures"
)]

mod common;
mod ffmpeg;

use common::{Fake, FakeVideo, Step, next, session, start, video};
use ffmpeg::{Ticking, at, clip, ffmpeg, harm};
use tokio::sync::{oneshot, watch};
use wardenlens_core::live::{LiveEndReason, LiveError, LiveInit, LiveItem, LiveSubscription};
use wardenlens_decode::{DecodeEnd, DecoderEvent, supervise};

const LOST: Step = Step::End(LiveEndReason::SourceLost);

/// Whoever reads the frames counts them, and compares with `frames` to know whether one is on the way. A frame that
/// the supervisor throws away must not count, or no silence of this camera is ever complete again.
#[tokio::test]
async fn every_frame_that_is_counted_is_given_out() {
    let fake = Fake::new("exec cat /dev/zero");
    let (mut decoder, work) = start(&fake, video(3, 10));
    let intake = decoder.intake();
    let (frames, ended) = session(&mut decoder).await;
    assert!(matches!(ended.cause, DecodeEnd::AheadOfInput), "{ended:?}");
    // The supervisor waits a second before the next session.
    let counted = intake.borrow().frames;
    work.abort();
    assert_eq!(counted, u64::try_from(frames.len()).unwrap());
}

/// One second of video, of which one frame comes out. The rest is within the normal delay, and the child never gives
/// it: it hangs when its input ends, or ends as if all was well.
#[tokio::test]
async fn video_that_never_leaves_the_decoder_goes_unseen() {
    let mut told = Vec::new();
    for then in ["exec sleep 600", "cat > /dev/null; exit 0"] {
        let fake = Fake::new(&format!(
            "head -c 14 > /dev/null; head -c 115200 /dev/zero; {then}"
        ));
        let mut steps = video(10, 1);
        let (seen, frames) = watch::channel(0);
        steps.push(Step::AfterFrames(1, frames));
        steps.push(LOST);
        let (mut decoder, work) = start(&fake, steps);
        let intake = decoder.intake();
        assert!(matches!(next(&mut decoder).await, DecoderEvent::Frame(_)));
        assert!(!intake.borrow().holds, "within the normal delay");
        seen.send_replace(1);
        let DecoderEvent::Ended(ended) = next(&mut decoder).await else {
            panic!("a second frame");
        };
        let last = *intake.borrow();
        work.abort();
        assert_eq!(last.frames, 1, "{ended:?}");
        told.push((then, last.unseen_after));
    }
    // 0.7 s of video came after the one frame.
    let expected = ["exec sleep 600", "cat > /dev/null; exit 0"].map(|then| (then, Some(1)));
    assert_eq!(told, expected);
}

/// Before the end of the video it says that it has come so far, and waits for leave.
struct Halting {
    video: FakeVideo,
    halt: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

impl LiveSubscription for Halting {
    fn init(&self) -> &LiveInit {
        self.video.init()
    }

    async fn next(&mut self) -> LiveItem {
        let item = self.video.next().await;
        if matches!(item, LiveItem::End(_))
            && let Some((here, go)) = self.halt.take()
        {
            here.send(()).unwrap();
            go.await.unwrap();
        }
        item
    }
}

/// A camera whose last pictures are damaged and that is gone then. ffmpeg cannot show them, and at the loss nothing
/// tells it from a sound video. When the decoder has ended, either the supervisor must say that video went unseen, or
/// a frame that came after the loss must be marked, and none of the damaged pictures may look like a calm one.
#[tokio::test]
async fn the_damaged_end_of_a_video_is_told_after_the_loss_at_the_latest() {
    let Some(fake) = ffmpeg() else { return };
    let (init, clip) = clip();
    for bad in 0..=4_usize {
        let good = 25;
        let mut steps = Vec::new();
        for i in 0..good + bad {
            let bytes = clip[i % clip.len()].clone();
            let bytes = if i < good { bytes } else { harm(&bytes, 0) };
            let tfdt = u64::try_from(i).unwrap() * 18_000;
            steps.push(Step::Fragment {
                tfdt,
                duration: 18_000,
                bytes: at(bytes, tfdt),
            });
            steps.push(fake.settled());
        }
        steps.push(LOST);
        let (here, mut is_here) = oneshot::channel();
        let (go, may_go) = oneshot::channel();
        let mut first = Some(Halting {
            video: FakeVideo::new(init.clone(), steps),
            halt: Some((here, may_go)),
        });
        let (mut decoder, work) = supervise(fake.command(), Ticking::new(200), move || {
            let video = first.take().ok_or(LiveError::SourceUnavailable);
            async move { video }
        });
        let work = tokio::spawn(work);
        let intake = decoder.intake();
        let mut marked = Vec::new();
        let mut frame = |event| match event {
            DecoderEvent::Frame(frame) => {
                marked.push(frame.after_gap);
                true
            }
            _ => false,
        };
        loop {
            tokio::select! {
                biased;
                event = next(&mut decoder) => assert!(frame(event), "it ended too early"),
                _ = &mut is_here => break,
            }
        }
        let loss = *intake.borrow();
        go.send(()).unwrap();
        while frame(next(&mut decoder).await) {}
        let end = *intake.borrow();
        work.abort();
        let before = usize::try_from(loss.frames).unwrap();
        let (before, after) = marked.split_at(before);
        eprintln!(
            "{bad} bad: before the loss {} frames, marked {:?}, holds {}, unseen {:?}; after it marked {after:?}, unseen {:?}",
            before.len(),
            before.iter().filter(|m| **m).count(),
            loss.holds,
            loss.unseen_after,
            end.unseen_after
        );
        let is_told = marked.contains(&true) || end.unseen_after.is_some();
        assert_eq!(is_told, bad > 0, "{bad}");
    }
}
