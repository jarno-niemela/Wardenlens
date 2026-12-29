//! A camera that takes the sub stream back after it has given video, and viewers beside the attempts of the analysis.

use super::adversary::{Answer, Rig, crashing, rig};
use super::*;

const LOGIN: Answer = Answer::Refuse(IngestError::AuthRejected);
const NO_ROOM: Answer = Answer::Refuse(IngestError::Rejected(453));

/// Video until `breaks`, and then only `after`.
fn breaking(breaks: u64, after: Answer) -> impl Fn(Duration) -> Answer + Send + Sync + 'static {
    move |at| {
        if at < secs(breaks) {
            Answer::Video
        } else {
            after
        }
    }
}

/// The decoder works and has video. Real time, because it is a child.
async fn refused_while_decoding(answer: Answer) {
    let decoder = FakeDecoder::new(LOCKSTEP);
    let mut rig = rig(&decoder.tuning(Path::new("/bin/true")), breaking(3, answer));
    rig.bench.main.send_replace(RUNS);
    rig.bench.until(State::WarmingUp).await;
    eventually("a refusal", || async { !rig.opens_since(3).is_empty() }).await;
    let refused = Instant::now();
    eventually("the lease ends", || async { rig.bench.sub.leases() == 0 }).await;
    let child = Path::new("/proc").join(&decoder.starts()[0]);
    eventually("the child ends", || async { !child.exists() }).await;
    // The hub notices a silent camera only after 10 s.
    assert!(refused.elapsed() < secs(5), "{:?}", refused.elapsed());
    tokio::time::sleep(secs(4)).await;
    assert_eq!(rig.opens_since(3).len(), 1, "tried again");
    assert_eq!(
        (rig.bench.state(), rig.bench.is_over()),
        (State::SourceDown, true)
    );
    rig.bench.stop().await;
}

#[tokio::test]
async fn a_refusal_while_the_decoder_runs_is_one_attempt() {
    tokio::join!(
        refused_while_decoding(LOGIN),
        refused_while_decoding(NO_ROOM)
    );
}

/// The decoder is in its wait of up to 60 s when the camera refuses.
#[tokio::test(start_paused = true)]
async fn a_refusal_while_the_decoder_waits_is_one_attempt_and_then_its_rest() {
    for (answer, rest, what) in [
        (LOGIN, 900, "refused the login"),
        (NO_ROOM, 60, "no room for a second session"),
    ] {
        for breaks in (320..390).step_by(7) {
            let log = ThreadLog::start();
            let rig = rig(&crashing(), breaking(breaks, answer));
            rig.bench.main.send_replace(RUNS);
            rig.at(breaks + 5).await;
            let first = rig.opens_since(breaks);
            assert_eq!((first.len(), rig.bench.sub.leases()), (1, 0));
            assert_eq!(log.matching(&["WARN", "\"source_down\"", what]).len(), 1);
            // The restart delay of the decoder may come on top.
            rig.at(first[0] + rest - 1).await;
            assert_eq!(rig.opens_since(breaks).len(), 1);
            rig.at(first[0] + rest + 62).await;
            assert_eq!(rig.opens_since(breaks).len(), 2);
            rig.end().await;
        }
    }
}

/// Every connection gives video for some seconds. Before, that was a connection every few seconds for days.
#[tokio::test(start_paused = true)]
async fn a_sub_stream_that_breaks_off_all_the_time_is_left_alone_for_longer_and_longer() {
    let log = ThreadLog::start();
    let rig = rig(&crashing(), |at| match at.as_secs() % 8 {
        0..5 => Answer::Video,
        _ => Answer::Refuse(IngestError::OpenFailed),
    });
    rig.bench.main.send_replace(RUNS);
    rig.at(4 * 3600).await;
    let (first, last) = (rig.opens_since(0).len(), rig.opens_since(3 * 3600).len());
    assert!(first - last < 3 * 60, "{first}, {last}");
    // One lease each 15 minutes, with 3 breaks and the refused attempts between them.
    assert!((4..=4 * 9).contains(&last), "{last}");
    // The decoder crashes too, so the state changes all the time: each line comes at most every 15 minutes.
    let lines = log.matching(&["WARN", "breaks off again"]).len();
    assert!((1..=17).contains(&lines), "{lines}");
    assert_eq!(
        log.matching(&["WARN", "sub stream connection failed"]),
        [""; 0]
    );
    rig.end().await;
}

/// How often the camera is asked from 200 s on, by a viewer who comes then and waits for `live.sub_start_secs`.
async fn asked_for_a_viewer(with_analysis: bool, answer: Answer) -> usize {
    let rig: Rig = rig(&crashing(), breaking(100, answer));
    if with_analysis {
        rig.bench.main.send_replace(RUNS);
    }
    rig.at(200).await;
    let before = rig.opens_since(0).len();
    assert_eq!(before > 0, with_analysis);
    let viewer = rig.bench.sub.acquire().await.unwrap();
    rig.at(208).await;
    drop(viewer);
    rig.at(300).await;
    let asked = rig.opens_since(0).len() - before;
    rig.end().await;
    asked
}

/// After a refused login a viewer costs as many logins as without the analysis: one at once, and one every few seconds
/// until the linger time after him is over.
#[tokio::test(start_paused = true)]
async fn a_viewer_after_a_refused_login_costs_what_he_costs_without_the_analysis() {
    let alone = asked_for_a_viewer(false, LOGIN).await;
    assert!(alone > 1, "{alone}");
    assert_eq!(asked_for_a_viewer(true, LOGIN).await, alone);
}

/// Each viewer who replaces the attempt of the analysis is a connection more, so only the first one of a visit may.
#[tokio::test(start_paused = true)]
async fn viewers_who_come_and_go_replace_an_attempt_once() {
    let rig = rig(&crashing(), |_| Answer::Hang);
    rig.bench.main.send_replace(RUNS);
    rig.at(11).await;
    assert_eq!((rig.bench.sessions(), rig.bench.sub.leases()), (1, 1));
    for _ in 0..200 {
        let lease = rig.bench.sub.acquire().await.unwrap();
        assert!(lease.hub().closed_reason().is_none());
        drop(lease);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(rig.bench.sessions(), 2);
    // Long after the linger time the analysis tries again, and the next visit counts anew.
    rig.at(85).await;
    assert_eq!((rig.bench.sessions(), rig.bench.sub.leases()), (3, 1));
    let _viewer = rig.bench.sub.acquire().await.unwrap();
    assert_eq!(rig.bench.sessions(), 4);
    rig.end().await;
}

/// The session had video once, but its connection is gone.
#[tokio::test(start_paused = true)]
async fn a_viewer_after_a_break_gets_a_new_session() {
    let rig = rig(&crashing(), breaking(100, Answer::Hang));
    rig.bench.main.send_replace(RUNS);
    rig.at(105).await;
    assert_eq!((rig.bench.sessions(), rig.bench.sub.leases()), (1, 1));
    let _viewer = rig.bench.sub.acquire().await.unwrap();
    assert_eq!(rig.bench.sessions(), 2);
    rig.end().await;
}

/// What the camera said to the last session is no answer to this one.
#[tokio::test(start_paused = true)]
async fn a_camera_that_takes_the_login_again_is_analysed_after_the_rest() {
    let rig = rig(&crashing(), |at| {
        if at < secs(500) {
            LOGIN
        } else {
            Answer::LateVideo
        }
    });
    rig.bench.main.send_replace(RUNS);
    rig.at(900).await;
    assert_eq!((rig.opens_since(0).len(), rig.bench.sub.leases()), (1, 0));
    rig.at(980).await;
    assert_eq!((rig.opens_since(0).len(), rig.bench.sub.leases()), (2, 1));
    rig.end().await;
}

/// A viewer has the session, and each of his attempts is refused. The analysis comes and leaves at once.
#[tokio::test(start_paused = true)]
async fn the_analysis_does_not_stay_in_a_session_that_is_refused_already() {
    let rig = rig(&crashing(), breaking(0, LOGIN));
    let _viewer = rig.bench.sub.acquire().await.unwrap();
    rig.at(3).await;
    rig.bench.main.send_replace(RUNS);
    rig.at(13).await;
    let opens = rig.opens_since(0).len();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(rig.opens_since(0).len(), opens, "no news from the camera");
    assert_eq!(
        (rig.bench.sub.leases(), rig.bench.state()),
        (1, State::SourceDown)
    );
    rig.end().await;
}

/// The analysis waits for the first video in the session of a viewer when the main stream is lost. Then it wants none.
#[tokio::test]
async fn no_decoder_starts_for_a_session_that_was_given_up() {
    let decoder = FakeDecoder::new("cat >/dev/null");
    let (camera, frames_of_it) = mpsc::unbounded_channel();
    let tuning = decoder.tuning(Path::new("/bin/true"));
    let bench = Bench::new(Script::Frames(Some(frames_of_it)), &tuning);
    let _viewer = bench.sub.acquire().await.unwrap();
    bench.main.send_replace(RUNS);
    eventually("the analysis joins", || async { bench.sub.leases() == 2 }).await;
    bench.main.send_replace(DOWN);
    eventually("it leaves", || async { bench.sub.leases() == 1 }).await;
    for f in frames(0, 3, base()) {
        camera.send(f).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(decoder.starts(), [""; 0]);
    bench.stop().await;
}

/// The program is back at once, but the rest that began when it went counts.
#[tokio::test(start_paused = true)]
async fn a_decoder_that_comes_back_does_not_cut_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("ffmpeg");
    fs::write(&program, "").unwrap();
    let tuning = analysis::Tuning {
        decoder: Some(DecoderCommand::new("/none/launcher", &program).unwrap()),
        ..analysis::Tuning::default()
    };
    let rig = rig(&tuning, |_| Answer::Video);
    rig.bench.main.send_replace(RUNS);
    let until = async |leases| {
        let from = Instant::now();
        while rig.bench.sub.leases() != leases {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        from.elapsed().as_secs()
    };
    for rest in [60, 120, 240] {
        until(1).await;
        fs::remove_file(&program).unwrap();
        until(0).await;
        fs::write(&program, "").unwrap();
        let waited = until(1).await;
        assert!(
            (rest - 1..rest + 61).contains(&waited),
            "{waited}, not {rest}"
        );
    }
    rig.end().await;
}

/// Some cameras answer a wrong password by closing the connection, or not at all. So the second failure in a row ends the
/// lease, although nobody spoke of a login (ADR 0012 section 5.4 has the same limit for the event sources).
#[tokio::test(start_paused = true)]
async fn a_camera_that_answers_nothing_is_asked_twice_and_then_left_alone() {
    for (answer, gives_up) in [
        // The second attempt comes 2 s or a little more after the first.
        (Answer::Refuse(IngestError::OpenFailed), 13),
        // Each open is given 10 s.
        (Answer::Hang, 33),
    ] {
        let log = ThreadLog::start();
        let rig = rig(&crashing(), breaking(0, answer));
        rig.bench.main.send_replace(RUNS);
        rig.at(gives_up).await;
        assert_eq!((rig.opens_since(0).len(), rig.bench.sub.leases()), (2, 0));
        assert_eq!(rig.bench.state(), State::SourceDown);
        let lines = log.matching(&["WARN", "2 connections in a row failed"]);
        assert_eq!(lines.len(), 1, "{}", log.text());
        rig.at(3600).await;
        let first_hour = rig.opens_since(0).len();
        rig.at(4 * 3600).await;
        let later_hour = rig.opens_since(3 * 3600).len();
        assert_eq!((first_hour, later_hour), (14, 8));
        rig.end().await;
    }
}

/// The same after hours of video, and while a viewer is there: his attempts go on, and the analysis leaves.
#[tokio::test(start_paused = true)]
async fn failed_connections_after_video_end_the_lease_but_not_a_viewers_session() {
    for with_viewer in [false, true] {
        let failing = breaking(4000, Answer::Refuse(IngestError::OpenFailed));
        let rig = rig(&crashing(), failing);
        rig.bench.main.send_replace(RUNS);
        rig.at(3990).await;
        let viewer = if with_viewer {
            Some(rig.bench.sub.acquire().await.unwrap())
        } else {
            None
        };
        rig.at(4030).await;
        assert_eq!(rig.bench.sub.leases(), usize::from(with_viewer));
        let attempts = rig.opens_since(4000).len();
        assert_eq!(attempts > 5, with_viewer, "{attempts}");
        assert!(with_viewer || attempts == 2, "{attempts}");
        drop(viewer);
        rig.end().await;
    }
}

/// One failure between two connections is what every camera does now and then.
#[tokio::test(start_paused = true)]
async fn a_connection_that_opens_sets_the_count_of_failures_back() {
    // One failed attempt at each break: the next one comes 2 s to 4 s after it.
    let rig = rig(&crashing(), |at| match at.as_secs() % 400 {
        390..394 => Answer::Refuse(IngestError::OpenFailed),
        _ => Answer::Video,
    });
    rig.bench.main.send_replace(RUNS);
    for number in 1..6 {
        rig.at(number * 400).await;
        assert_eq!(
            (rig.bench.sessions(), rig.bench.sub.leases()),
            (1, 1),
            "{number}"
        );
    }
    let opens = rig.opens_since(0).len();
    assert!(opens >= 11, "{opens}: a failure at each break");
    rig.end().await;
}
