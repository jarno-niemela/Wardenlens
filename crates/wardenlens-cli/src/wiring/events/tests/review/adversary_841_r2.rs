//! Adversary tests of round 2 (#841): one line in the log for each stored change and one message for the sockets, wherever the
//! client leaves; the limit of the corrections under way; a stop with corrections under way.

use std::os::unix::fs::PermissionsExt as _;
use std::task::{Context, Poll, Waker};

use wardenlens_core::events::EventReview as _;
use wardenlens_index::Index;

use super::*;
use crate::wiring::index::{close, handles};

/// Polls `click` `n` times with the other tasks running in between, then the client leaves.
async fn leave_after(click: impl Future<Output = Result<Event, ReviewError>>, n: u32) {
    let mut click = Box::pin(click);
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..n {
        if click.as_mut().poll(&mut cx) != Poll::Pending {
            return;
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn adv841_wherever_the_client_leaves_stored_logged_and_told_go_together() {
    let logs = capture_logs();
    let mut stored = 0;
    for polls in 0..8 {
        for delay in [Duration::ZERO, Duration::from_secs(1), LIMIT * 2] {
            let mut r = rig(FakeStore::with(|s| {
                s.rows.insert(eid(7), old(7));
            }))
            .await;
            let before = lines(&logs, 7, "id=\"42\"").len();
            r.delay = delay;
            leave_after(r.click(7), polls).await;
            tokio::time::sleep(LIMIT * 3).await;
            let is_real = r.stored_verdict(7) == Some(Verdict::Real);
            let logged = lines(&logs, 7, "id=\"42\"").len() - before;
            let told = r.heard().await.len();
            let want = usize::from(is_real);
            assert_eq!((logged, told), (want, want), "{polls} polls, {delay:?}");
            stored += want;
        }
    }
    assert!(stored > 12, "the clicks do nothing: {stored}");
}

/// Two admins at once: one change, each of them named once, one message.
#[tokio::test(start_paused = true)]
async fn adv841_two_clicks_at_once_are_two_lines_and_one_message() {
    let logs = capture_logs();
    let mut r = rig(FakeStore::with(|s| {
        s.rows.insert(eid(7), old(7));
    }))
    .await;
    r.delay = Duration::from_secs(1);
    let (a, b) = tokio::join!(r.click(7), r.click(7));
    assert!(a.is_ok() && b.is_ok());
    settle().await;
    assert_eq!(r.heard().await.len(), 1);
    let lines = lines(&logs, 7, "id=\"42\"");
    let of = |what: &str| lines.iter().filter(|l| l.contains(what)).count();
    assert_eq!((of("\"changed\""), of("\"real before\"")), (1, 1));
}

/// The limit counts what is under way, whoever still waits for it, and every way out gives the place back.
#[tokio::test(start_paused = true)]
async fn adv841_the_places_come_back_after_every_end() {
    let mut r = rig(FakeStore::with(|s| {
        for id in 1..=60 {
            s.rows.insert(eid(id), old(id));
        }
    }))
    .await;
    for (round, delay) in [Duration::from_secs(1), LIMIT * 2, Duration::from_secs(1)]
        .into_iter()
        .enumerate()
    {
        r.delay = delay;
        for id in 1..=16 {
            // Every other client leaves at once.
            let click = r.click(id);
            if id % 2 == 0 {
                leave_after(click, 1).await;
            } else {
                tokio::spawn(click);
            }
        }
        settle().await;
        assert_eq!(r.click(50).await, Err(ReviewError::Unavailable), "{round}");
        assert_eq!(r.stored_verdict(50), Some(USUAL));
        tokio::time::sleep(LIMIT * 3).await;
        r.delay = Duration::ZERO;
        let next = 20 + u64::try_from(round).unwrap();
        assert!(r.click(next).await.is_ok(), "{round}");
    }
    // Those that never begin, and those whose statement panics.
    for id in 1..=16 {
        let review = Arc::clone(&r.review);
        tokio::spawn(async move {
            let run = || async { panic!("a synthetic panic") };
            review.make_real(run, eid(id), user()).await
        });
    }
    settle().await;
    assert!(r.click(30).await.is_ok(), "after panics");
    r.store.set_mode(Mode::Down);
    r.signal(EventKind::Motion, SignalState::Active).await;
    let blocked: Vec<_> = (0..16).map(|_| tokio::spawn(r.click(100))).collect();
    for click in blocked {
        assert_eq!(click.await.unwrap(), Err(ReviewError::Unavailable));
    }
    settle().await;
    assert!(
        Arc::clone(&r.review)
            .make_real(|| async { Ok(None) }, eid(9), user())
            .await
            .is_err_and(|e| e == ReviewError::UnknownEvent),
        "after waits that ran out"
    );
}

/// The real index is closed at the stop while the client of a correction has left: what is stored then is in the log, and the
/// engine is gone already.
#[tokio::test]
async fn adv841_a_stop_with_a_correction_under_way_stores_it_with_its_line_or_not_at_all() {
    let logs = capture_logs();
    let mut stored = 0;
    for polls in 0..8 {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("index.db");
        let mut index = Index::open(&path).unwrap();
        index
            .apply_event(&Transition {
                seq: 1,
                change: Change::Closed,
                event: old(7),
            })
            .unwrap();
        let (shared, background) = handles(index);
        drop(background);
        let hub = Arc::new(Hub::new());
        let (engine, hears) = mpsc::channel(1);
        drop(hears);
        let ports = Ports::new(shared.clone(), Arc::clone(&hub), engine);
        let before = lines(&logs, 7, "id=\"42\"").len();
        leave_after(ports.make_real(eid(7), user()), polls).await;
        drop(ports);
        hub.close();
        let until = Instant::now() + Duration::from_secs(60);
        assert!(close(shared, until).await, "the index stays open");
        // The process ends here: no task runs any more.
        let logged = lines(&logs, 7, "id=\"42\"").len() - before;
        let index = Index::open(&path).unwrap();
        let verdict = index.get_event(eid(7)).unwrap().unwrap().verdict();
        assert_eq!(logged, usize::from(verdict == Verdict::Real), "{polls}");
        stored += logged;
    }
    assert!(stored > 0, "no correction was under way");
}
