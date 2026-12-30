//! Round 3 attacks on #822: what comes after a lease was given up, and cameras that are away for a while.

use tokio::sync::Semaphore;

use super::adversary::{Answer, crashing, rig, rig_in_turn};
use super::*;

/// Sends a second of video when the 5 reports about the last one are there, until one has a result. Tells how many had none.
async fn warm_up(turn: &Semaphore, reader: &mut Reader) -> u32 {
    for second in 0.. {
        turn.add_permits(1);
        let mut is_valid = false;
        for _ in 0..5 {
            let read = tokio::time::timeout(GUARD, reader.next()).await;
            let Ok(Some(Read::Report(arrived))) = read else {
                panic!("no report about second {second}: {read:?}");
            };
            is_valid = !matches!(arrived.report.report().activity, Activity::WarmingUp);
        }
        if is_valid {
            return second;
        }
    }
    unreachable!("the seconds do not end")
}

/// The state of a give-up must not outlive the rest: the next lease is analysed, and each change is one line.
#[tokio::test]
async fn after_a_give_up_the_next_lease_is_analysed_and_logged_once() {
    let log = ThreadLog::start();
    let analysed = || log.matching(&["INFO", "is analysed"]).len();
    let decoder = FakeDecoder::new(LOCKSTEP);
    let turn = Arc::new(Semaphore::new(0));
    let tuning = decoder.tuning(Path::new("/bin/true"));
    let mut rig = rig_in_turn(&tuning, |_| Answer::Video, Some(Arc::clone(&turn)));
    let mut reader = rig.bench.view.reports.reader();
    rig.bench.main.send_replace(RUNS);
    assert_eq!(warm_up(&turn, &mut reader).await, 5);
    rig.bench.until(State::Analysing).await;
    rig.bench.main.send_replace(DOWN);
    eventually("the end is heeded", || async {
        !log.matching(&["DEBUG", "decoder session ended"]).is_empty()
    })
    .await;
    assert_eq!((rig.bench.state(), analysed()), (State::SourceDown, 1));
    decoder.assert_reaped();
    // Past the rest, and past the time between two lines of a kind.
    tokio::time::pause();
    tokio::time::advance(secs(901)).await;
    tokio::time::resume();
    rig.bench.main.send_replace(RUNS);
    turn.add_permits(1);
    rig.bench.until(State::WarmingUp).await;
    for _ in 0..5 {
        let read = tokio::time::timeout(GUARD, reader.next()).await;
        assert!(matches!(read, Ok(Some(Read::Report(_)))), "{read:?}");
    }
    assert_eq!(warm_up(&turn, &mut reader).await, 4, "and the one before");
    rig.bench.until(State::Analysing).await;
    assert_eq!((decoder.starts().len(), analysed()), (2, 2));
    assert_eq!(log.matching(&["WARN", "is not analysed"]).len(), 1);
    rig.bench.stop().await;
}

/// How often the camera is asked while it is away, and when the analysis holds a lease again after that.
async fn away(length: u64, bad: Answer, with_analysis: bool, viewer: bool) -> (Vec<u64>, u64) {
    let (from, to) = (1000, 1000 + length);
    let rig = rig(&crashing(), move |at| match at.as_secs() {
        s if (from..to).contains(&s) => bad,
        _ => Answer::Video,
    });
    if with_analysis {
        rig.bench.main.send_replace(RUNS);
    }
    rig.at(990).await;
    let viewer = if viewer {
        Some(rig.bench.sub.acquire().await.unwrap())
    } else {
        None
    };
    rig.at(to).await;
    let mut asked = rig.opens_since(from);
    asked.retain(|at| *at < to);
    let mine = usize::from(with_analysis);
    let others = usize::from(viewer.is_some());
    while rig.bench.sub.leases() < mine + others && rig.zero.elapsed() < secs(to + 1200) {
        tokio::time::sleep(secs(1)).await;
    }
    let back = rig.zero.elapsed().as_secs() - to;
    if let Some(viewer) = &viewer {
        assert!(viewer.hub().closed_reason().is_none(), "cut off");
    }
    rig.end().await;
    (asked, back)
}

#[tokio::test(start_paused = true)]
async fn a_camera_that_was_away_is_analysed_again_and_a_viewer_notices_nothing() {
    for bad in [Answer::Refuse(IngestError::OpenFailed), Answer::Hang] {
        for length in [1, 3, 5, 8, 13, 21, 40, 60, 90, 150, 400, 1000, 3000] {
            let (alone, _) = away(length, bad, false, true).await;
            let (shared, back) = away(length, bad, true, true).await;
            // The analysis may have started the session earlier, so the pace may differ by one attempt.
            assert!(
                shared.len().abs_diff(alone.len()) <= 1,
                "{length}: {alone:?} {shared:?}"
            );
            // The longest rest and the longest wait of the decoder; after a short time away the first rest only.
            let most = if length <= 40 { 60 + 62 } else { 900 + 62 };
            assert!(back <= most, "{length}: with a viewer after {back} s");
            let (asked, back) = away(length, bad, true, false).await;
            assert!(back <= most, "{length}: after {back} s");
            assert!(asked.len() <= 14, "{length}: {asked:?}");
        }
    }
}
