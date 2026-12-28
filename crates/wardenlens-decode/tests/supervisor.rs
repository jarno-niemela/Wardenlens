//! The supervisor against fake decoders: every way a child can end, the deadlines, the queues and the restart (ADR 0017 section 2).

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use common::{Fake, FakeClock, FakeVideo, Step, next, next_frame, session, start, video};
use tokio::time::Instant;
use wardenlens_core::live::{LiveEndReason, LiveError};
use wardenlens_decode::{
    DecodeEnd, DecoderCommand, DecoderEvent, FRAME_BYTES, LUMA_BYTES, supervise,
};

/// A decoder gives nothing before it has read something, and by then the first fragment is counted as fed.
const READ_INIT: &str = "head -c 4 > /dev/null";
const ONE_FRAME: &str = "head -c 4 > /dev/null; head -c 115200 /dev/zero";
/// Reads the video to its end and says nothing; descriptor 3 keeps the output open meanwhile.
const SWALLOW: &str = "exec cat 3>&1 > /dev/null";
/// Longer than the hang guard, and still ends by itself if that guard has to abort the test.
const HANG: &str = "exec sleep 100";

#[tokio::test]
async fn frames_come_whole_in_order_and_with_their_times() {
    let fake = Fake::new(&format!(
        "{READ_INIT}; for c in a b c; do head -c 76800 /dev/zero | tr '\\0' $c; head -c 38400 /dev/zero; done\nexec cat 3>&1 > /dev/null"
    ));
    let mut steps = video(6, 10);
    steps.push(Step::End(LiveEndReason::Shutdown));
    let (mut decoder, _work) = start(&fake, steps);
    let (frames, ended) = session(&mut decoder).await;
    let seen: Vec<_> = frames
        .iter()
        .map(|f| (f.media.as_millis(), f.after_gap))
        .collect();
    assert_eq!(seen, [(0, false), (200, false), (400, false)]);
    for (frame, letter) in frames.iter().zip(*b"abc") {
        assert_eq!(frame.yuv420p().len(), FRAME_BYTES);
        assert_eq!(frame.luma(), vec![letter; LUMA_BYTES]);
        assert_eq!(frame.yuv420p()[LUMA_BYTES..], vec![0; 38_400]);
    }
    assert!(
        matches!(ended.cause, DecodeEnd::InputEnded(LiveEndReason::Shutdown)),
        "{ended:?}"
    );
    fake.assert_reaped();
}

#[tokio::test]
async fn the_child_gets_two_arguments_an_empty_environment_and_the_video() {
    let fake = Fake::new(
        r#"echo "$# $1 $2 [$(tr '\0' ' ' < /proc/$$/environ)] $(pwd) $(ls /proc/$$/fd | grep -c '^[0-2]$')" >&2
cat >&2
exit 3"#,
    );
    let steps = vec![
        Step::Fragment {
            tfdt: 0,
            duration: 1,
            bytes: Bytes::from_static(b"+one"),
        },
        Step::Fragment {
            tfdt: 1,
            duration: 1,
            bytes: Bytes::from_static(b"+two"),
        },
        Step::End(LiveEndReason::Lagged),
    ];
    let (mut decoder, _work) = start(&fake, steps);
    let (_, ended) = session(&mut decoder).await;
    assert_eq!(
        ended.stderr,
        "2 decode-child /fake/decoder [] / 3\\ninit+one+two"
    );
    assert!(matches!(ended.cause, DecodeEnd::Exited(3)), "{ended:?}");
}

/// One row per way in which a child ends by its own doing while the video goes on.
#[tokio::test]
async fn every_way_to_end_is_a_distinct_cause_and_the_child_is_reaped() {
    for (script, want) in [
        ("exit 0", "Exited(0)"),
        ("exit 9", "Exited(9)"),
        ("kill -SEGV $$", "Killed(11)"),
        ("head -c 115199 /dev/zero", "ShortFrame { got: 115199 }"),
        ("exec cat /dev/zero >&2", "StderrFlood"),
        // The same with the output still open.
        ("exec cat /dev/zero 3>&1 >&2", "StderrFlood"),
        ("exec cat /dev/zero", "AheadOfInput"),
        (
            "echo 'decode-child: sandbox unavailable: x' >&2; exit 120",
            "SandboxUnavailable",
        ),
        (
            "echo 'decode-child: program missing: x' >&2; exit 121",
            "ProgramMissing",
        ),
        // The input is closed and nothing is read: how the child ends still counts, not the broken pipe.
        ("exec <&-; exit 5", "Exited(5)"),
    ] {
        let fake = Fake::new(script);
        let (mut decoder, _work) = start(&fake, video(50, 10_000));
        let (_, ended) = session(&mut decoder).await;
        assert_eq!(format!("{:?}", ended.cause), want, "{script}");
        fake.assert_reaped();
        assert!(ended.stderr.len() <= 4096 * 8);
    }
}

#[tokio::test]
async fn frames_before_a_bad_end_are_still_delivered() {
    let fake = Fake::new(&format!("{ONE_FRAME}; exit 1"));
    let (mut decoder, _work) = start(&fake, video(5, 10));
    let (frames, ended) = session(&mut decoder).await;
    assert_eq!(frames.len(), 1);
    assert!(matches!(ended.cause, DecodeEnd::Exited(1)), "{ended:?}");
}

// In the tests below time is paused: it jumps to the next deadline as soon as no task can run, so no test waits and no order depends on speed.

#[tokio::test(start_paused = true)]
async fn a_child_without_a_first_frame_is_killed_after_10_s() {
    // With video for as long as it takes, and with a camera that says nothing after three pictures.
    for (steps, want) in [
        (arriving(10), "NoFirstFrame"),
        (video(3, 10), "SilentVideo"),
    ] {
        let fake = Fake::new(HANG);
        let begin = Instant::now();
        let (mut decoder, _work) = start(&fake, steps);
        let (frames, ended) = session(&mut decoder).await;
        assert_eq!(frames.len(), 0);
        assert_eq!(format!("{:?}", ended.cause), want);
        assert_eq!(begin.elapsed(), Duration::from_secs(10));
    }
}

/// Fragments every 100 ms, for ever as far as the test is concerned.
fn arriving(size: usize) -> Vec<Step> {
    video(1000, size)
        .into_iter()
        .flat_map(|f| [f, Step::Silence(Duration::from_millis(100))])
        .collect()
}

#[tokio::test]
async fn a_child_that_stops_giving_frames_is_killed_after_5_s() {
    // One reads the video and says nothing; the other does not read it, so a write never ends.
    for (last, size) in [(SWALLOW, 10), (HANG, 200_000)] {
        let fake = Fake::new(&format!("{ONE_FRAME}; {last}"));
        let (mut decoder, _work) = start(&fake, arriving(size));
        next_frame(&mut decoder).await;
        tokio::time::pause();
        let begin = Instant::now();
        let ended = match next(&mut decoder).await {
            DecoderEvent::Ended(ended) => ended,
            other => panic!("{other:?}"),
        };
        tokio::time::resume();
        assert!(matches!(ended.cause, DecodeEnd::Stalled), "{ended:?}");
        // The first frame may have been queued up to a fragment earlier.
        let took = begin.elapsed();
        assert!(
            took > Duration::from_millis(4500) && took < Duration::from_millis(5500),
            "{took:?}"
        );
        fake.assert_reaped();
    }
}

#[tokio::test]
async fn a_silent_camera_does_not_end_the_child() {
    let fake = Fake::new(&format!("{ONE_FRAME}; {SWALLOW}"));
    let mut steps = video(2, 10);
    steps.push(Step::Silence(Duration::from_secs(300)));
    steps.push(Step::End(LiveEndReason::SourceLost));
    let (mut decoder, _work) = start(&fake, steps);
    next_frame(&mut decoder).await;
    tokio::time::pause();
    // Past the end of the silence, but not of the 5 s that the child then has: it needs real time to exit.
    tokio::time::sleep(Duration::from_secs(301)).await;
    tokio::time::resume();
    let (_, ended) = session(&mut decoder).await;
    assert!(
        matches!(
            ended.cause,
            DecodeEnd::InputEnded(LiveEndReason::SourceLost)
        ),
        "{ended:?}"
    );
}

/// The child does not read, so one fragment is written and the others stay with the subscription, which can then lag and end.
#[tokio::test]
async fn a_slow_child_makes_the_subscription_wait_not_a_queue_here() {
    let fake = Fake::new(&format!("{ONE_FRAME}; {HANG}"));
    let taken = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&taken);
    let (mut decoder, work) = supervise(fake.command(), FakeClock::default(), move || {
        let mut camera = FakeVideo::new("init", video(100, 1_000_000));
        camera.taken = Arc::clone(&count);
        async move { Ok(camera) }
    });
    tokio::spawn(work);
    next_frame(&mut decoder).await;
    tokio::time::pause();
    let (_, ended) = session(&mut decoder).await;
    assert!(matches!(ended.cause, DecodeEnd::Stalled), "{ended:?}");
    assert_eq!(taken.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_slow_consumer_loses_nothing_and_does_not_end_the_child() {
    let fake = Fake::new(&format!(
        "{READ_INIT}; for c in 1 2 3 4 5 6; do head -c 115200 /dev/zero | tr '\\0' $c; done; {SWALLOW}"
    ));
    let (mut decoder, _work) = start(&fake, video(12, 10));
    let first = next_frame(&mut decoder).await;
    tokio::time::pause();
    tokio::time::sleep(Duration::from_secs(3600)).await;
    tokio::time::resume();
    let mut seen = vec![first.luma()[0]];
    for _ in 0..5 {
        seen.push(next_frame(&mut decoder).await.luma()[0]);
    }
    assert_eq!(seen, *b"123456");
}

#[tokio::test(start_paused = true)]
async fn the_wait_before_a_restart_doubles_from_1_s_to_60_s() {
    let nothing = DecoderCommand::new("/nonexistent/launcher", "/fake/decoder").unwrap();
    let (mut decoder, work) = supervise(nothing, FakeClock::default(), || async {
        Ok(FakeVideo::new("init", []))
    });
    tokio::spawn(work);
    let mut last = Instant::now();
    let mut waits = Vec::new();
    for _ in 0..9 {
        let (_, ended) = session(&mut decoder).await;
        match ended.cause {
            DecodeEnd::Io { source, .. } => {
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("{other:?}"),
        }
        waits.push(last.elapsed().as_secs());
        last = Instant::now();
    }
    assert_eq!(waits, [0, 1, 2, 4, 8, 16, 32, 60, 60]);
}

#[tokio::test(start_paused = true)]
async fn without_a_subscription_no_child_is_started_and_it_is_asked_again() {
    let fake = Fake::new(HANG);
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let (mut decoder, work) = supervise(fake.command(), FakeClock::default(), move || {
        count.fetch_add(1, Ordering::SeqCst);
        async { Err::<FakeVideo, _>(LiveError::SourceUnavailable) }
    });
    tokio::spawn(work);
    for _ in 0..3 {
        let (_, ended) = session(&mut decoder).await;
        assert!(
            matches!(
                ended.cause,
                DecodeEnd::NoSubscription(LiveError::SourceUnavailable)
            ),
            "{ended:?}"
        );
    }
    assert_eq!(asked.load(Ordering::SeqCst), 3);
    assert!(!fake.was_started());
}

#[tokio::test]
async fn the_next_session_is_a_new_child_and_starts_at_media_time_zero() {
    let fake = Fake::new(&format!("{ONE_FRAME}; {ONE_FRAME}; exit 1"));
    let (mut decoder, _work) = start(&fake, video(5, 10));
    let mut children = Vec::new();
    for _ in 0..2 {
        let (frames, _) = session(&mut decoder).await;
        let media: Vec<_> = frames.iter().map(|f| f.media.as_millis()).collect();
        assert_eq!(media, [0, 200]);
        children.push(fake.process());
        // Only to skip the restart delay.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::time::resume();
    }
    assert_ne!(children[0], children[1]);
}

/// The jump of the review of #814, through a real pipe: the arrival time never moves, the media time jumps by 5 s.
#[tokio::test]
async fn repeats_over_a_media_jump_are_marked() {
    let fake = Fake::new(&format!(
        "head -c 29 > /dev/null; head -c 3225600 /dev/zero; {SWALLOW}"
    ));
    // 4 bytes of init and 25 of fragments: the frames come when all of it was fed.
    let mut steps = video(2, 10);
    for i in 0..5_u64 {
        steps.push(Step::Fragment {
            tfdt: 459_000 + i * 9000,
            duration: 9000,
            bytes: Bytes::from_static(b"x"),
        });
    }
    steps.push(Step::End(LiveEndReason::Lagged));
    let (mut decoder, _work) = start(&fake, steps);
    let (frames, _) = session(&mut decoder).await;
    let marked: Vec<bool> = frames.iter().map(|f| f.after_gap).collect();
    // Frame 0 comes out late, since all the video was fed before it. The repeats 1 to 25 and the first new picture are marked, the next one is not.
    assert_eq!(marked.len(), 28);
    let want: Vec<bool> = (0..28).map(|k| k <= 26).collect();
    assert_eq!(marked, want);
}

/// The decoder writes its error into one pipe and then the frames into the other.
#[tokio::test]
async fn frames_after_an_error_of_the_decoder_are_damaged() {
    // It takes the init segment and 29 fragments and gives 4 frames. The last fragment comes when these were seen, so no pipe holds one of them when the
    // error is written. Then come 17 frames.
    let fake = Fake::new(&format!(
        "head -c 294 > /dev/null; head -c 460800 /dev/zero; head -c 10 > /dev/null; echo broken >&2; head -c 1958400 /dev/zero; {SWALLOW}"
    ));
    let (count, seen) = tokio::sync::watch::channel(0);
    let mut steps = video(30, 10);
    steps.insert(29, Step::AfterFrames(4, seen));
    steps.push(Step::End(LiveEndReason::Shutdown));
    let (mut decoder, _work) = start(&fake, steps);
    let mut frames = Vec::new();
    for _ in 0..4 {
        frames.push(next_frame(&mut decoder).await);
    }
    count.send_replace(4);
    let (rest, ended) = session(&mut decoder).await;
    frames.extend(rest);
    assert_eq!(ended.stderr, "broken");
    let damaged: Vec<bool> = frames.iter().map(|f| f.damaged).collect();
    assert_eq!(damaged.len(), 21);
    assert_eq!(damaged[..4], [false; 4]);
    assert_eq!(damaged[4..20], [true; 16]);
    // The newest fragment starts at 2.9 s, so 3.9 s is the end.
    assert!(!damaged[20]);
    assert!(frames.iter().all(|f| f.after_gap || !f.damaged));
}

#[tokio::test]
async fn dropping_the_handle_kills_and_reaps_the_child_at_once() {
    // One with a full pipe behind a full queue, one that waits for nothing.
    for script in [
        format!("{READ_INIT}; exec cat /dev/zero"),
        format!("{ONE_FRAME}; {HANG}"),
    ] {
        let fake = Fake::new(&script);
        let (mut decoder, work) = start(&fake, video(200, 10));
        next_frame(&mut decoder).await;
        assert!(fake.process().exists());
        drop(decoder);
        tokio::time::timeout(common::GUARD, work)
            .await
            .unwrap()
            .unwrap();
        fake.assert_reaped();
    }
}

#[tokio::test]
async fn dropping_the_future_kills_the_child_and_the_runtime_reaps_it() {
    let fake = Fake::new(&format!("{ONE_FRAME}; {HANG}"));
    let (mut decoder, work) = start(&fake, video(2, 10));
    next_frame(&mut decoder).await;
    let process = fake.process();
    work.abort();
    let gone = async {
        while process.exists() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::time::timeout(common::GUARD, gone).await.unwrap();
    assert!(decoder.next().await.is_none());
}
