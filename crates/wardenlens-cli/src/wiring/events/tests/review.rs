//! "Not a false alarm" (ticket #841): the store first, then the engine and every subscriber; what the user is told when the
//! store is slow, down, behind or without the event; and the judge that speaks in between. Against the running service.

use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use wardenlens_core::events::{EventFeed, FilterReason, ReviewError, Verdict};
use wardenlens_core::storage::StorageSnapshot;
use wardenlens_core::time::MonotonicClock as _;
use wardenlens_core::token_store::TokenId;
use wardenlens_core::user::{PrincipalKey, UserId};

use super::super::hub::Hub;
use super::super::review::{LIMIT, MAX_AT_ONCE, Review};
use super::*;
use crate::wiring::index::{EventStoreError, MadeReal};

const USUAL: Verdict = Verdict::Filtered(FilterReason::UsualMotion);

/// The statement on the rows of a [`FakeStore`], which then answers after `delay`.
struct Statement {
    store: Arc<FakeStore>,
    delay: Duration,
    /// Its commit fails, and the row is as it was.
    is_commit_lost: bool,
}

impl Statement {
    async fn run(self, id: EventId) -> Result<Option<MadeReal>, EventStoreError> {
        let answer = self.store.state(|s| {
            s.log.push(format!("real {}", id.get()));
            if s.mode == Some(Mode::Down) {
                return Err(EventStoreError::Unavailable);
            }
            let Some(row) = s.rows.get_mut(&id) else {
                return Ok(None);
            };
            if row.kind() != EventKind::Motion || row.verdict() == Verdict::Real {
                return Ok(Some(MadeReal::Unchanged(row.clone())));
            }
            let real = judged(row.clone(), Verdict::Real);
            if self.is_commit_lost {
                return Ok(Some(MadeReal::NotKnown(real)));
            }
            *row = real.clone();
            Ok(Some(MadeReal::Changed(real)))
        });
        tokio::time::sleep(self.delay).await;
        answer
    }
}

/// Who clicks.
fn user() -> PrincipalKey {
    PrincipalKey::User(UserId::new(42).unwrap())
}

/// The lines of the log that name event `id` and the one who said that it is no false alarm.
fn lines(logs: &Logs, id: u64, who: &str) -> Vec<String> {
    let text = logs.text();
    let names = |l: &&str| l.contains(&format!("event={id} ")) && l.contains(who);
    text.lines().filter(names).map(str::to_owned).collect()
}

fn judged(event: Event, verdict: Verdict) -> Event {
    let mut parts = event.into_parts();
    parts.verdict = verdict;
    Event::new(parts).unwrap()
}

fn of_kind(event: Event, kind: EventKind) -> Event {
    let mut parts = event.into_parts();
    parts.kind = kind;
    Event::new(parts).unwrap()
}

/// A closed event of cam-a from before the start.
fn old(id: u64) -> Event {
    judged(
        ev(
            id,
            "cam-a",
            T0 - 9_000,
            Some((T0 - 8_000, EndReason::Stopped)),
        ),
        USUAL,
    )
}

struct Rig {
    hub: Arc<Hub>,
    store: Arc<FakeStore>,
    service: Service,
    source: mpsc::UnboundedSender<ScriptItem>,
    feed: BroadcastFeed,
    delay: Duration,
    is_commit_lost: bool,
    review: Arc<Review>,
    mono: InstantClock,
    _storage: watch::Sender<StorageSnapshot>,
}

/// The service on `store`, whose first event gets the number 100.
async fn rig(store: Arc<FakeStore>) -> Rig {
    store.state(|s| s.seed = 100);
    let hub = Arc::new(Hub::new());
    let feed = hub.subscribe().feed;
    let (storage_tx, storage) = watch::channel(StorageSnapshot::initial());
    let (source, script) = scripted();
    let mono = InstantClock::new();
    let inputs = EventInputs {
        sources: vec![EventInput {
            camera: cam("cam-a"),
            channel: EventSource::Onvif,
            source: script,
        }],
        mono,
        wall: EventInputs::<Scripted>::none()
            .with_wall(move || {
                let gone = i64::try_from(mono.now().as_millis()).unwrap();
                wardenlens_core::time::Timestamp::from_unix_millis(T0 + gone)
            })
            .wall,
    };
    let service = Service::start(
        Arc::clone(&store),
        Arc::clone(&hub),
        inputs,
        storage,
        Tuning::default(),
    );
    settle().await;
    let review = Review::new(Arc::clone(&hub), service.judges().clone());
    Rig {
        hub,
        store,
        service,
        source,
        feed,
        delay: Duration::ZERO,
        is_commit_lost: false,
        review: Arc::new(review),
        mono,
        _storage: storage_tx,
    }
}

impl Rig {
    fn click(&self, id: u64) -> impl Future<Output = Result<Event, ReviewError>> + use<> {
        let statement = Statement {
            store: Arc::clone(&self.store),
            delay: self.delay,
            is_commit_lost: self.is_commit_lost,
        };
        let review = Arc::clone(&self.review);
        async move {
            let run = move || statement.run(eid(id));
            review.make_real(run, eid(id), user()).await
        }
    }

    async fn signal(&self, kind: EventKind, state: SignalState) {
        let mono = self.mono.now().as_millis();
        let at = arrival(T0 + i64::try_from(mono).unwrap(), mono);
        let signal = RawSignal::new(cam("cam-a"), kind, EventSource::Onvif, state, at);
        self.source.send(Ok(SourceItem::Signal(signal))).unwrap();
        settle().await;
    }

    /// The analysis works, so an event that opens now is judged.
    async fn frame(&self) {
        let (camera, frame) = (cam("cam-a"), self.mono.now());
        let lease = FromJudge::Analysed { camera, frame };
        self.service.judges().send(lease).await.unwrap();
        settle().await;
    }

    async fn verdict(&self, id: u64, verdict: Verdict) {
        self.frame().await;
        let (camera, id) = (cam("cam-a"), eid(id));
        let verdict = FromJudge::Judged {
            camera,
            id,
            verdict,
            is_complete: false,
        };
        self.service.judges().send(verdict).await.unwrap();
        settle().await;
    }

    /// What the subscribers heard since the last call: number, change, verdict and whether the event is open.
    async fn heard(&mut self) -> Vec<(u64, Change, Verdict, bool)> {
        let mut out = Vec::new();
        while let Ok(Ok(t)) = tokio::time::timeout(Duration::ZERO, self.feed.recv()).await {
            let e = &t.event;
            out.push((e.id().get(), t.change, e.verdict(), e.is_open()));
        }
        out
    }

    fn stored_verdict(&self, id: u64) -> Option<Verdict> {
        self.store.row(id).map(|e| e.verdict())
    }

    /// Event 100, open and filtered, and stored so.
    async fn filtered(store: Arc<FakeStore>) -> Self {
        let mut r = rig(store).await;
        r.frame().await;
        r.signal(EventKind::Motion, SignalState::Active).await;
        r.verdict(100, USUAL).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(r.stored_verdict(100), Some(USUAL));
        r.heard().await;
        r
    }

    /// Lets the hold of 10 s and the time end in which the engine keeps a closed event.
    async fn close_and_forget(&mut self) {
        self.signal(EventKind::Motion, SignalState::Inactive).await;
        tokio::time::sleep(Duration::from_secs(60)).await;
        self.heard().await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_event_that_the_engine_holds_is_stored_first_and_then_told_once() {
    let mut r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.delay = Duration::from_secs(1);
    let click = tokio::spawn(r.click(100));
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert_eq!(r.stored_verdict(100), Some(Verdict::Real));
    assert_eq!(r.heard().await, [], "the store has not confirmed it yet");
    let event = click.await.unwrap().unwrap();
    assert_eq!((event.id(), event.verdict()), (eid(100), Verdict::Real));
    settle().await;
    let told = (100, Change::Updated, Verdict::Real, true);
    assert_eq!(r.heard().await, [told]);
    // The same again is no error and no news.
    assert!(r.click(100).await.is_ok());
    settle().await;
    assert_eq!(r.heard().await, []);
    // The close carries it on.
    r.signal(EventKind::Motion, SignalState::Inactive).await;
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(
        r.heard().await,
        [(100, Change::Closed, Verdict::Real, false)]
    );
}

#[tokio::test(start_paused = true)]
async fn an_old_event_is_told_to_everybody_without_a_second_write() {
    let mut r = rig(FakeStore::with(|s| {
        s.rows.insert(eid(7), old(7));
    }))
    .await;
    let before = r.hub.subscribe().seq;
    let event = r.click(7).await.unwrap();
    assert_eq!(event, judged(old(7), Verdict::Real));
    settle().await;
    assert_eq!(
        r.heard().await,
        [(7, Change::Updated, Verdict::Real, false)]
    );
    let now = r.hub.subscribe();
    assert_eq!((now.seq, now.open.len()), (before + 1, 0));
    assert!(r.hub.queue_idle() && r.store.state(|s| s.calls.is_empty()));
}

/// The judge says "filtered" after the store took the user's word and before the engine heard of it. A page can show that for a
/// moment; the store never has it, and the user's word is the last.
#[tokio::test(start_paused = true)]
async fn the_verdict_of_the_judge_between_the_store_and_the_engine_does_not_last() {
    let mut r = rig(FakeStore::with(|_| ())).await;
    r.frame().await;
    r.signal(EventKind::Motion, SignalState::Active).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.heard().await;
    r.delay = Duration::from_secs(1);
    let click = tokio::spawn(r.click(100));
    settle().await;
    r.verdict(100, USUAL).await;
    assert!(click.await.unwrap().is_ok());
    settle().await;
    let heard = [USUAL, Verdict::Real].map(|v| (100, Change::Updated, v, true));
    assert_eq!(r.heard().await, heard);
    // And after it.
    r.verdict(100, USUAL).await;
    assert_eq!(r.heard().await, []);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.stored_verdict(100), Some(Verdict::Real));
}

#[tokio::test(start_paused = true)]
async fn what_cannot_be_judged_or_is_unknown_is_said_so_and_told_to_nobody() {
    let person = of_kind(
        ev(
            8,
            "cam-a",
            T0 - 9_000,
            Some((T0 - 8_000, EndReason::Stopped)),
        ),
        EventKind::Person,
    );
    let mut r = rig(FakeStore::with(|s| {
        s.rows.insert(eid(8), person);
    }))
    .await;
    assert_eq!(r.click(8).await, Err(ReviewError::WrongKind));
    assert_eq!(r.click(9).await, Err(ReviewError::UnknownEvent));
    r.signal(EventKind::Person, SignalState::Active).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    r.heard().await;
    assert_eq!(r.click(100).await, Err(ReviewError::WrongKind));
    settle().await;
    assert_eq!(r.heard().await, []);
}

/// The store refuses: nothing has changed, on no page, also not later.
#[tokio::test(start_paused = true)]
async fn a_store_that_is_down_changes_nothing_anywhere() {
    let mut r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.store.set_mode(Mode::Down);
    assert_eq!(r.click(100).await, Err(ReviewError::Unavailable));
    r.store.set_mode(Mode::Ok);
    settle().await;
    assert_eq!(r.heard().await, []);
    assert_eq!(r.stored_verdict(100), Some(USUAL));
}

/// The row of an event whose write waits is missing or old, so an answer from it would be wrong.
#[tokio::test(start_paused = true)]
async fn the_user_waits_for_the_writes_of_the_event_and_not_longer_than_the_limit() {
    let mut r = rig(FakeStore::with(|s| s.mode = Some(Mode::Down))).await;
    r.signal(EventKind::Motion, SignalState::Active).await;
    r.verdict(100, USUAL).await;
    r.close_and_forget().await;
    assert_eq!(r.store.row(100), None, "nothing was stored");

    let start = Instant::now();
    assert_eq!(
        r.click(100).await,
        Err(ReviewError::Unavailable),
        "not: unknown"
    );
    assert_eq!(start.elapsed(), LIMIT);
    assert_eq!(
        r.store.state(|s| s.log.clone()),
        ["recover"],
        "the statement did not run"
    );

    r.store.set_mode(Mode::Ok);
    let mut result = Err(ReviewError::Unavailable);
    // The writer tries again within 30 s.
    for _ in 0..8 {
        result = r.click(100).await;
        if result.is_ok() {
            break;
        }
    }
    assert_eq!(result.unwrap().verdict(), Verdict::Real);
    settle().await;
    assert_eq!(
        r.heard().await,
        [(100, Change::Updated, Verdict::Real, false)]
    );
    assert_eq!(r.stored_verdict(100), Some(Verdict::Real));
}

/// The queue had no room for the row of an open event: the event exists.
#[tokio::test(start_paused = true)]
async fn an_open_event_without_a_row_is_not_unknown() {
    let r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.store.state(|s| s.rows.clear());
    assert_eq!(r.click(100).await, Err(ReviewError::Unavailable));
}

/// The browser goes away, or has waited too long, while the store works: everybody else still hears of the change.
#[tokio::test(start_paused = true)]
async fn a_client_that_goes_away_does_not_come_between_the_store_and_the_others() {
    let mut r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.delay = Duration::from_secs(1);
    let gone = tokio::time::timeout(Duration::from_millis(500), r.click(100)).await;
    assert!(gone.is_err());
    assert_eq!(r.heard().await, []);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let told = (100, Change::Updated, Verdict::Real, true);
    assert_eq!(r.heard().await, [told]);

    r.delay = LIMIT + Duration::from_secs(1);
    r.store.state(|s| s.rows.insert(eid(7), old(7)));
    let start = Instant::now();
    assert_eq!(
        r.click(7).await,
        Err(ReviewError::NotKnownYet),
        "it may still be stored"
    );
    assert_eq!(start.elapsed(), LIMIT);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        r.heard().await,
        [(7, Change::Updated, Verdict::Real, false)]
    );
}

/// The engine does not run before the recovery: the answer does not wait for it, and it hears of the change when it starts.
#[tokio::test(start_paused = true)]
async fn an_engine_that_starts_late_still_tells_of_the_change() {
    let mut r = rig(FakeStore::with(|s| {
        s.recover_failures = 5;
        s.rows.insert(eid(7), old(7));
    }))
    .await;
    let start = Instant::now();
    assert!(r.click(7).await.is_ok());
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(r.heard().await, []);
    tokio::time::sleep(Duration::from_secs(10)).await;
    assert_eq!(
        r.heard().await,
        [(7, Change::Updated, Verdict::Real, false)]
    );
}

#[tokio::test(start_paused = true)]
async fn a_stop_ends_the_wait_for_a_store_that_is_down() {
    let r = rig(FakeStore::with(|s| s.mode = Some(Mode::Down))).await;
    r.signal(EventKind::Motion, SignalState::Active).await;
    let click = tokio::spawn(r.click(100));
    settle().await;
    let start = Instant::now();
    r.hub.close();
    assert_eq!(click.await.unwrap(), Err(ReviewError::Unavailable));
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn the_counts_follow_a_correction_while_the_event_is_remembered() {
    let mut r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.store.state(|s| s.rows.insert(eid(7), old(7)));
    r.close_and_forget().await;
    // Nobody renews the lease in that minute, so say it again of a stored row.
    let counts = |r: &Rig| {
        let all = r.hub.verdict_counts();
        all.first()
            .map(|(_, c)| (c.real, c.none, c.filtered))
            .unwrap()
    };
    let (real, none, filtered) = counts(&r);
    assert_eq!((real, none + filtered.iter().sum::<u64>()), (0, 1));
    r.click(100).await.unwrap();
    settle().await;
    assert_eq!(counts(&r), (1, 0, [0; 3]));
    // One from before the start was never counted.
    r.click(7).await.unwrap();
    settle().await;
    assert_eq!(counts(&r), (1, 0, [0; 3]));
}

/// Only the writes of this event count, queued or under way, and the limit is for the wait and the statement together.
#[tokio::test(start_paused = true)]
async fn only_its_own_writes_are_waited_for_and_the_limit_is_for_everything() {
    assert_eq!(LIMIT, Duration::from_secs(5), "ADR 0017 section 8");
    let store = FakeStore::with(|s| {
        for n in 7..=9 {
            s.rows.insert(eid(n), old(n));
        }
    });
    let hub = Arc::new(Hub::new());
    let (engine, _hears) = mpsc::channel(8);
    let review = Arc::new(Review::new(Arc::clone(&hub), engine));
    let click = |id, delay| {
        let statement = Statement {
            store: Arc::clone(&store),
            delay,
            is_commit_lost: false,
        };
        let review = Arc::clone(&review);
        tokio::spawn(async move {
            let run = move || statement.run(eid(id));
            review.make_real(run, eid(id), user()).await
        })
    };
    let queue = |seq, id| {
        let (change, event) = (Change::Updated, old(id));
        hub.publish(vec![Transition { seq, change, event }]);
    };
    let log = || store.state(|s| s.log.clone());
    let start = Instant::now();

    queue(1, 7);
    assert!(click(8, Duration::ZERO).await.unwrap().is_ok());
    assert_eq!(
        start.elapsed(),
        Duration::ZERO,
        "event 7 is not its concern"
    );

    let seven = click(7, Duration::from_secs(3));
    settle().await;
    assert_eq!(log(), ["real 8"], "queued");
    assert_eq!(hub.take_batch(9).len(), 1);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(log(), ["real 8"], "under way");
    hub.finish([eid(7)]);
    assert_eq!(seven.await.unwrap(), Err(ReviewError::NotKnownYet));
    assert_eq!(start.elapsed(), LIMIT);
    assert_eq!(log(), ["real 8", "real 7"]);

    // A stop with the write still waiting: the statement does not run, so nothing has changed.
    queue(2, 9);
    let nine = click(9, Duration::ZERO);
    settle().await;
    hub.close();
    assert_eq!(nine.await.unwrap(), Err(ReviewError::Unavailable));
    assert_eq!(log(), ["real 8", "real 7"]);
}

/// The adversary's test of round 1, here because the line is written here: each change is in the log once with who made it, which
/// event and which camera, however the answer ends.
#[tokio::test(start_paused = true)]
async fn adv841_each_change_is_logged_with_who_and_which_event_however_the_answer_ends() {
    let logs = capture_logs();
    let token = TokenId::parse("abcdefgh").unwrap();
    let callers = [
        (700, user(), "by=\"user\" id=\"42\""),
        (
            800,
            PrincipalKey::Token(token),
            "by=\"token\" id=\"abcdefgh\"",
        ),
    ];
    for (base, by, who) in callers {
        let ids = [base + 1, base + 2, base + 3];
        let store = FakeStore::with(|s| {
            for id in ids {
                s.rows.insert(eid(id), old(id));
            }
        });
        let r = rig(store).await;
        let click = |id, delay| {
            let statement = Statement {
                store: Arc::clone(&r.store),
                delay,
                is_commit_lost: false,
            };
            let review = Arc::clone(&r.review);
            async move {
                let run = move || statement.run(eid(id));
                review.make_real(run, eid(id), by).await
            }
        };
        assert!(click(ids[0], Duration::ZERO).await.is_ok());
        let late = click(ids[1], LIMIT + Duration::from_secs(1)).await;
        assert_eq!(late, Err(ReviewError::NotKnownYet));
        let gone = click(ids[2], Duration::from_secs(1));
        let gone = tokio::time::timeout(Duration::from_millis(1), gone).await;
        assert!(gone.is_err(), "the client leaves");
        tokio::time::sleep(Duration::from_secs(2)).await;
        for id in ids {
            let lines = lines(&logs, id, who);
            assert_eq!(lines.len(), 1, "{id}: {}", logs.text());
            assert!(lines[0].contains("camera=cam-a"), "{lines:?}");
            assert!(lines[0].contains("stored=\"changed\""), "{lines:?}");
        }
    }
}

/// What was refused is not in the log as said by a user.
#[tokio::test(start_paused = true)]
async fn a_correction_that_was_refused_leaves_no_line() {
    let logs = capture_logs();
    let r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.store.set_mode(Mode::Down);
    assert!(r.click(100).await.is_err());
    r.store.set_mode(Mode::Ok);
    assert_eq!(r.click(9).await, Err(ReviewError::UnknownEvent));
    settle().await;
    assert!(!logs.text().contains("no false alarm"), "{}", logs.text());
}

/// A failed commit: the user is told that it is not known, and everybody sees the event.
#[tokio::test(start_paused = true)]
async fn after_a_failed_commit_the_engine_still_hears_of_it() {
    let logs = capture_logs();
    let mut r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.store.state(|s| s.rows.insert(eid(7), old(7)));
    r.is_commit_lost = true;
    assert_eq!(r.click(100).await, Err(ReviewError::NotKnownYet));
    assert_eq!(r.click(7).await, Err(ReviewError::NotKnownYet));
    settle().await;
    let told = |id, open| (id, Change::Updated, Verdict::Real, open);
    assert_eq!(r.heard().await, [told(100, true), told(7, false)]);
    for id in [100, 7] {
        let lines = lines(&logs, id, "id=\"42\"");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("stored=\"not known\""), "{lines:?}");
    }
    // The engine holds event 100, so its next write makes the row real all the same.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(r.stored_verdict(100), Some(Verdict::Real));
}

/// A repeat is no news for the sockets, unless the engine still has another verdict.
#[tokio::test(start_paused = true)]
async fn a_repeat_is_not_told_again() {
    let mut r = Rig::filtered(FakeStore::with(|_| ())).await;
    r.store.state(|s| s.rows.insert(eid(7), old(7)));
    assert!(r.click(7).await.is_ok());
    settle().await;
    assert_eq!(r.heard().await.len(), 1);
    let seq = r.hub.subscribe().seq;
    for _ in 0..3 {
        assert_eq!(r.click(7).await.unwrap().verdict(), Verdict::Real);
    }
    settle().await;
    assert_eq!(r.heard().await, []);
    assert_eq!(r.hub.subscribe().seq, seq);
    // Real in the store, and the engine has not heard of it.
    r.store.state(|s| {
        let row = s.rows.get_mut(&eid(100)).unwrap();
        *row = judged(row.clone(), Verdict::Real);
    });
    assert!(r.click(100).await.is_ok());
    settle().await;
    let told = (100, Change::Updated, Verdict::Real, true);
    assert_eq!(r.heard().await, [told]);
}

/// While the start-up recovery fails nobody reads the engine's queue: the corrections that wait for it have a limit, and the one
/// above it does not touch the store.
#[tokio::test(start_paused = true)]
async fn the_corrections_that_wait_for_the_engine_are_limited() {
    assert_eq!(MAX_AT_ONCE, 16, "ADR 0017 section 8");
    let store = FakeStore::with(|s| {
        s.recover_failures = u32::MAX;
        s.rows.insert(eid(7), old(7));
        s.rows.insert(eid(8), old(8));
    });
    let r = rig(store).await;
    for _ in 0..r.service.judges().max_capacity() + MAX_AT_ONCE {
        assert!(r.click(7).await.is_ok());
        settle().await;
    }
    assert_eq!(r.click(8).await, Err(ReviewError::Unavailable));
    assert_eq!(r.stored_verdict(8), Some(USUAL));
    assert!(!r.store.state(|s| s.log.contains(&"real 8".to_owned())));
}

mod adversary_841_r2;
