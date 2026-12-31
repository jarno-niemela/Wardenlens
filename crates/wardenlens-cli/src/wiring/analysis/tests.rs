//! The parts of the analysis by themselves. The whole of it, with a camera and a decoder, is in
//! `wiring/tests/analysis_822.rs`.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "tests: small bounded synthetic values"
)]

use std::future::{Future as _, poll_fn};
use std::io;
use std::pin::pin;
use std::task::Poll;

use wardenlens_core::live::{LiveEndReason, LiveError};
use wardenlens_core::time::MonoMs;
use wardenlens_decode::DecodeEnd;

use super::feed::Miss;
use super::history::{KEPT_REPORTS, Read};
use super::status::REPEAT;
use super::*;
use crate::test_support::ThreadLog;

fn camera() -> CameraId {
    CameraId::new("cam-a").unwrap()
}

// ---- the history ----

/// The report of frame `number`, which arrived at `number * 200` ms.
fn arrived(analyser: &mut MotionAnalyser, number: u64) -> Arrived {
    let at = MonoMs::from_millis(number * 200);
    let time = FrameTime {
        media: DurationMs::from_millis(number * 200),
        arrival: at,
    };
    let picture = vec![90; wardenlens_core::motion::FRAME_BYTES];
    let report = analyser
        .push(Frame::try_from(picture.as_slice()).unwrap(), time)
        .into();
    Arrived { at, report }
}

/// What a reader gets without waiting: frame numbers, and the missed ones as negative numbers.
async fn ready(reader: &mut history::Reader) -> Vec<i64> {
    let mut seen = Vec::new();
    while let Ok(read) = tokio::time::timeout(Duration::ZERO, reader.next()).await {
        seen.push(match read {
            Some(Read::Report(a)) => {
                let frame = a.report.report().frame;
                assert_eq!(
                    a.at.as_millis(),
                    frame * 200,
                    "the arrival of its own frame"
                );
                i64::try_from(frame).unwrap()
            }
            Some(Read::Missed(n)) => -i64::try_from(n).unwrap(),
            None => break,
        });
    }
    seen
}

#[tokio::test(start_paused = true)]
async fn every_reader_gets_every_report_and_learns_how_many_it_missed() {
    let (writer, reports) = Writer::new();
    let mut analyser = MotionAnalyser::new();
    let mut push = |numbers: std::ops::Range<u64>| {
        for n in numbers {
            writer.push(arrived(&mut analyser, n));
        }
    };
    let (mut quick, mut slow) = (reports.reader(), reports.reader());
    assert_eq!(ready(&mut quick).await, [0; 0]);
    push(0..50);
    assert_eq!(ready(&mut quick).await, (0..50).collect::<Vec<_>>());
    // Exactly full: nothing is lost yet for the one that has read nothing. One more, and it is.
    let mut full = reports.reader();
    assert_eq!(ready(&mut full).await.len(), 50);
    push(50..51);
    assert_eq!(ready(&mut quick).await, [50]);
    let mut expected = vec![-1];
    expected.extend(1..51);
    assert_eq!(ready(&mut slow).await, expected);
    // Far behind: the hole has its true size.
    push(51..131);
    let mut expected = vec![-30];
    expected.extend(81..131);
    assert_eq!(ready(&mut slow).await, expected);
}

/// The judge looks back 15 frames (ADR 0017 section 5), and the memory does not grow with the time.
#[tokio::test(start_paused = true)]
async fn the_history_covers_the_look_back_and_no_more_than_10_s() {
    let (writer, reports) = Writer::new();
    let mut analyser = MotionAnalyser::new();
    for n in 0..120 {
        writer.push(arrived(&mut analyser, n));
    }
    let kept = ready(&mut reports.reader()).await;
    assert_eq!(kept, (70..120).collect::<Vec<_>>());
    assert!(kept.len() >= 15 && kept.len() == KEPT_REPORTS);
}

#[tokio::test(start_paused = true)]
async fn a_reader_waits_for_the_next_report_and_ends_after_the_last() {
    let (writer, reports) = Writer::new();
    let mut reader = reports.reader();
    let waiting = tokio::spawn(async move {
        let first = reader.next().await;
        (first, reader.next().await)
    });
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());
    writer.push(arrived(&mut MotionAnalyser::new(), 0));
    drop(writer);
    let (first, second) = waiting.await.unwrap();
    assert!(matches!(first, Some(Read::Report(_))), "{first:?}");
    assert_eq!(second, None);
}

/// Whoever has read every report knows whether the decoder has delivered a frame that has none: while it is analysed, and
/// for good if that fails.
#[tokio::test]
async fn a_reader_is_at_the_end_only_when_every_delivered_frame_has_its_report() {
    let (writer, reports) = Writer::new();
    let (mut reader, behind) = (reports.reader(), reports.reader());
    assert!(reader.is_at_end(), "nothing was delivered");
    for fails in [false, true] {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let work = move || {
            wait.recv().unwrap();
            let report = arrived(&mut MotionAnalyser::new(), 0).report;
            (!fails).then_some(((), report))
        };
        let mut done = pin!(report_on(MonoMs::from_millis(0), work, &writer));
        let first = poll_fn(|cx| Poll::Ready(done.as_mut().poll(cx).is_pending()));
        assert!(first.await, "it waits for the work");
        assert!(!reader.is_at_end(), "it is analysed");
        assert!(
            tokio::time::timeout(Duration::ZERO, reader.next())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert_eq!(done.await, (!fails).then_some(((), true)));
        assert!(!reader.is_at_end(), "not read, or never there");
        if !fails {
            assert_eq!(ready(&mut reader).await, [0]);
            assert!(reader.is_at_end());
        }
    }
    // The next one that is analysed makes up for it, but not for a reader that is behind.
    writer.push(arrived(&mut MotionAnalyser::new(), 0));
    assert!(!reader.is_at_end());
    ready(&mut reader).await;
    assert!(reader.is_at_end() && !behind.is_at_end());
    // Also when the oldest reports are gone.
    let mut analyser = MotionAnalyser::new();
    (0..60).for_each(|n| writer.push(arrived(&mut analyser, n)));
    assert!(!reader.is_at_end());
    ready(&mut reader).await;
    assert!(reader.is_at_end() && !behind.is_at_end());
}

// ---- the state and its log ----

#[test]
fn every_end_of_a_decoder_has_the_cause_of_the_adr() {
    use LiveEndReason::{Auth, Lagged, Restarted, Shutdown, SourceLost};
    let refused = DecodeEnd::NoSubscription;
    let io = |step| DecodeEnd::Io {
        step,
        source: io::ErrorKind::Other.into(),
    };
    for (end, state) in [
        (refused(LiveError::SourceUnavailable), "source_down"),
        (refused(LiveError::NoSuchCamera), "source_down"),
        (DecodeEnd::InputEnded(SourceLost), "source_down"),
        (DecodeEnd::InputEnded(Restarted), "source_down"),
        (DecodeEnd::InputEnded(Auth), "source_down"),
        (DecodeEnd::InputEnded(Shutdown), "source_down"),
        (DecodeEnd::SilentVideo, "source_down"),
        // The decoder was too slow for the video.
        (DecodeEnd::InputEnded(Lagged), "decoder_failed"),
        (DecodeEnd::ProgramMissing, "decoder_missing"),
        (DecodeEnd::SandboxUnavailable, "sandbox_unavailable"),
        (io("start the decoder's launcher"), "decoder_failed"),
        (DecodeEnd::Exited(0), "decoder_failed"),
        (DecodeEnd::Killed(9), "decoder_failed"),
        (DecodeEnd::StderrFlood, "decoder_failed"),
        (DecodeEnd::NoFirstFrame, "decoder_failed"),
        (DecodeEnd::Stalled, "decoder_failed"),
        (DecodeEnd::ShortFrame { got: 1 }, "decoder_failed"),
        (DecodeEnd::AheadOfInput, "decoder_failed"),
        (DecodeEnd::TinyWrites, "decoder_failed"),
        (DecodeEnd::OutputClosed, "decoder_failed"),
    ] {
        assert_eq!(State::after(&end).as_str(), state, "{end:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_log_has_each_change_once_with_the_camera_and_the_cause() {
    let log = ThreadLog::start();
    let (status, state) = Status::new(camera(), State::SourceDown);
    for _ in 0..100 {
        status.set(
            State::DecoderFailed,
            Reason::Text("it crashed"),
            "it crashed",
        );
    }
    status.set_quietly(State::WarmingUp);
    assert_eq!(*state.borrow(), State::WarmingUp);
    for _ in 0..100 {
        status.set(State::Analysing, Reason::Text(""), "");
    }
    assert_eq!(*state.borrow(), State::Analysing);
    let failed = log.matching(&["WARN", "camera=cam-a ", "\"decoder_failed\"", "it crashed"]);
    assert_eq!(failed.len(), 1, "{}", log.text());
    let works = log.matching(&["INFO", "camera=cam-a ", "is analysed", "changes=2 "]);
    assert_eq!(works.len(), 1, "{}", log.text());
    assert_eq!(log.matching(&["cam-a"]).len(), 2);
}

/// A camera that drops out every minute of a day.
#[tokio::test(start_paused = true)]
async fn a_camera_that_comes_and_goes_does_not_flood_the_log() {
    let log = ThreadLog::start();
    let (status, _state) = Status::new(camera(), State::SourceDown);
    for _ in 0..24 * 60 {
        status.set(State::Analysing, Reason::Text(""), "");
        tokio::time::sleep(Duration::from_secs(50)).await;
        status.set(
            State::SourceDown,
            Reason::Text("the video ended"),
            "the video ended",
        );
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
    let lines = log.matching(&["cam-a"]).len();
    assert!((150..=2 * 24 * 4).contains(&lines), "{lines} lines");
}

/// A line that came too soon is written later, so the log does not end with a state that is over.
#[tokio::test(start_paused = true)]
async fn a_state_that_lasts_is_logged_when_its_time_has_come() {
    let log = ThreadLog::start();
    let (status, _state) = Status::new(camera(), State::SourceDown);
    let down = || log.matching(&["\"source_down\""]).len();
    status.set(State::SourceDown, Reason::Text("x"), "x");
    status.set(State::Analysing, Reason::Text(""), "");
    assert_eq!(down(), 1);
    tokio::time::sleep(REPEAT.checked_sub(Duration::from_millis(1)).unwrap()).await;
    status.set(State::SourceDown, Reason::Text("x"), "x");
    assert_eq!(down(), 1);
    tokio::time::sleep(Duration::from_millis(1)).await;
    status.set(State::SourceDown, Reason::Text("x"), "x");
    assert_eq!(down(), 2);
}

/// `source_down` is a lost main stream today and a refused login tomorrow, and an operator has to do something else.
#[tokio::test(start_paused = true)]
async fn a_new_reason_of_the_same_state_is_logged_at_most_every_15_minutes() {
    let log = ThreadLog::start();
    let (status, _state) = Status::new(camera(), State::SourceDown);
    let set = |miss: Miss| status.set(State::SourceDown, miss.into(), miss);
    let lines = |what: &str| log.matching(&["WARN", "\"source_down\"", what]).len();
    for _ in 0..100 {
        set(Miss::MainLost);
        set(Miss::LoginRefused);
    }
    assert_eq!(
        (lines("main stream was lost"), lines("refused the login")),
        (1, 1)
    );
    tokio::time::sleep(REPEAT).await;
    set(Miss::MainLost);
    set(Miss::LoginRefused);
    assert_eq!(
        (lines("main stream was lost"), lines("refused the login")),
        (2, 2)
    );
    // Two crashes are one reason, whatever their details.
    for code in 0..100 {
        let end = DecodeEnd::Exited(code);
        status.set(State::DecoderFailed, (&end).into(), &end);
    }
    assert_eq!(log.matching(&["\"decoder_failed\""]).len(), 1);
}

// ---- the stop ----

#[tokio::test(start_paused = true)]
async fn a_task_that_overruns_the_stop_is_aborted_and_reported() {
    for (stuck, on_time) in [(false, true), (true, false)] {
        let service = Service::fake(stuck);
        let probe = service.tasks[0].1.abort_handle();
        let deadline = Instant::now() + Duration::from_secs(5);
        assert_eq!(service.stop(deadline).await, on_time);
        assert!(Instant::now() <= deadline);
        tokio::task::yield_now().await;
        assert!(probe.is_finished(), "stuck = {stuck}");
    }
}
