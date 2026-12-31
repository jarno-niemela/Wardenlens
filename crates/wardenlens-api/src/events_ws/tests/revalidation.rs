//! The 30 s re-validation of an event socket (ADR 0007 section 9, #490) over the fake wire, a
//! scripted [`Revalidate`] and tokio's paused clock: no real time, no sleep that is not virtual,
//! every wait is on the condition (a close frame) or on virtual time.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::Message;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::*;
use crate::revalidation::BoxFuture;
use crate::revalidation::watch::{ATTEMPT_TIMEOUT, FAILED_PERIODS, PERIOD, Periods};

/// What one scripted lookup does.
#[derive(Debug, Clone, Copy)]
enum Reply {
    Valid,
    Revoked,
    Fail(CheckError),
    /// Never returns until [`Fake::release`] (a stalled store).
    Hang,
    /// Returns `Valid` after this long.
    Slow(Duration),
}

const FAILED: Reply = Reply::Fail(CheckError::StoreFailed);
const BUSY: Reply = Reply::Fail(CheckError::StoreBusy);

/// What a scripted [`Fake`] answers for a credential and the number of the call.
type Plan = Box<dyn Fn(&str, usize) -> Reply + Send + Sync>;

/// A [`Revalidate`] that answers per (credential, call number) from a plan, records when it was
/// called and counts the lookups that have started and not yet returned (the instrumented
/// outstanding count of ADR 0007 W1).
struct Fake {
    plan: Plan,
    calls: Mutex<Vec<(String, Instant)>>,
    per_id: Mutex<HashMap<String, usize>>,
    outstanding: AtomicUsize,
    max_outstanding: AtomicUsize,
    release: watch::Sender<bool>,
}

struct Counted(Arc<Fake>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.outstanding.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Fake {
    fn new(plan: impl Fn(&str, usize) -> Reply + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            plan: Box::new(plan),
            calls: Mutex::default(),
            per_id: Mutex::default(),
            outstanding: AtomicUsize::new(0),
            max_outstanding: AtomicUsize::new(0),
            release: watch::channel(false).0,
        })
    }

    /// The same reply sequence for every credential; the last reply repeats.
    fn seq(replies: &[Reply]) -> Arc<Self> {
        let replies = replies.to_vec();
        Self::new(move |_, n| replies[n.min(replies.len().saturating_sub(1))])
    }

    /// The same reply sequence for every credential, repeated for ever.
    fn cycle(replies: &[Reply]) -> Arc<Self> {
        let replies = replies.to_vec();
        Self::new(move |_, n| replies[n.checked_rem(replies.len()).unwrap_or(0)])
    }

    fn release(&self) {
        self.release.send_replace(true);
    }

    fn calls(&self) -> Vec<Instant> {
        self.calls.lock().unwrap().iter().map(|c| c.1).collect()
    }

    fn outstanding(&self) -> usize {
        self.outstanding.load(Ordering::SeqCst)
    }
}

impl Revalidate for Fake {
    fn check(
        self: Arc<Self>,
        credential: Credential,
    ) -> BoxFuture<'static, Result<Verdict, CheckError>> {
        let Credential::Token(id) = credential else {
            panic!("the tests only use token credentials");
        };
        let n = {
            let mut per = self.per_id.lock().unwrap();
            let slot = per.entry(id.clone()).or_default();
            let n = *slot;
            *slot = slot.saturating_add(1);
            n
        };
        self.calls
            .lock()
            .unwrap()
            .push((id.clone(), Instant::now()));
        let reply = (self.plan)(&id, n);
        let now = self
            .outstanding
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        self.max_outstanding.fetch_max(now, Ordering::SeqCst);
        let counted = Counted(Arc::clone(&self));
        let mut release = self.release.subscribe();
        Box::pin(async move {
            let _counted = counted;
            match reply {
                Reply::Valid => Ok(Verdict::Valid),
                Reply::Revoked => Ok(Verdict::Revoked),
                Reply::Fail(e) => Err(e),
                Reply::Hang => {
                    let _ = release.wait_for(|r| *r).await;
                    Ok(Verdict::Valid)
                }
                Reply::Slow(d) => {
                    tokio::time::sleep(d).await;
                    Ok(Verdict::Valid)
                }
            }
        })
    }
}

/// A socket whose credential is the token `id`, checked by `fake`; the peer answers every ping
/// (a ping unanswered for 10 s is its own, unrelated close) and the first close frame ends it.
struct Socket {
    task: JoinHandle<()>,
    /// What the pump saw: the close code and the instant it arrived.
    seen: JoinHandle<Option<(u16, Instant)>>,
    slots: Arc<Slots>,
    peer_close: mpsc::UnboundedSender<Result<Message, axum::Error>>,
}

fn open_as(fake: &Arc<Fake>, id: &str, rig: &Rig) -> Socket {
    open_since(fake, id, rig, Duration::ZERO)
}

/// A socket whose upgrade's credential lookup began `age` before it opened (ADR 0007's `L`).
fn open_since(fake: &Arc<Fake>, id: &str, rig: &Rig, age: Duration) -> Socket {
    let (w, mut peer) = wire();
    let slots = Arc::clone(&rig.hub.slots);
    let slot = slots.try_acquire(token(id), 16, 4).unwrap();
    let checker: Arc<dyn Revalidate> = Arc::<Fake>::clone(fake);
    let task = tokio::spawn(run(
        w,
        Arc::clone(&rig.hub),
        slot,
        "0123456789abcdef".to_owned(),
        settings(ShutdownSignal::never()),
        Revalidation {
            since: Instant::now().checked_sub(age).unwrap(),
            credential: Credential::Token(id.to_owned()),
            checker,
        },
    ));
    let peer_close = peer.to_server.clone();
    let seen = tokio::spawn(async move {
        loop {
            match peer.from_server.recv().await? {
                Message::Ping(_) => peer.send(Message::Pong(Bytes::new())),
                Message::Close(Some(f)) => {
                    let at = Instant::now();
                    peer.send(Message::Close(None));
                    return Some((f.code, at));
                }
                _ => {}
            }
        }
    });
    Socket {
        task,
        seen,
        slots,
        peer_close,
    }
}

fn open(fake: &Arc<Fake>) -> Socket {
    open_as(fake, "tok", &camera_rig())
}

impl Socket {
    /// The close the peer saw: its code and how long after `t0`.
    async fn closed(self, t0: Instant) -> (u16, Duration) {
        let (code, at) = tokio::time::timeout(Duration::from_secs(3600), self.seen)
            .await
            .expect("the socket never closed")
            .unwrap()
            .expect("the socket was dropped without a close frame");
        tokio::time::timeout(Duration::from_secs(3600), self.task)
            .await
            .expect("the task never ended")
            .unwrap();
        assert_eq!(self.slots.open(), 0, "the slot was not freed");
        (code, at.duration_since(t0))
    }

    /// Whether the peer has seen a close yet (without waiting).
    fn is_open(&self) -> bool {
        !self.seen.is_finished()
    }
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn millis(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

// ---- the cadence ----------------------------------------------------------------------------

/// The first check is at `open + 30 s`, never at once, and every later one is 30 s after the
/// previous *tick*, whatever the lookups cost (a lookup that takes 4 s does not push the next).
#[tokio::test(start_paused = true)]
async fn ticks_are_fixed_rate_from_the_open_and_never_immediate() {
    // A socket opened 7 s into the run: the clock of the socket, not of the process.
    tokio::time::sleep(secs(7)).await;
    let fake = Fake::cycle(&[Reply::Slow(millis(4000))]);
    let t0 = Instant::now();
    let socket = open(&fake);
    tokio::time::sleep(PERIOD.saturating_sub(millis(1))).await;
    assert!(fake.calls().is_empty(), "a lookup before the first period");
    tokio::time::sleep(secs(100)).await;
    let at: Vec<_> = fake.calls().iter().map(|c| c.duration_since(t0)).collect();
    assert_eq!(at, vec![secs(30), secs(60), secs(90), secs(120)]);
    assert!(socket.is_open());
}

/// The ADR's period is 30 s and the attempt timeout 5 s, three failed periods close.
#[test]
fn the_constants_are_the_adrs() {
    assert_eq!(PERIOD, secs(30));
    assert_eq!(ATTEMPT_TIMEOUT, secs(5));
    assert_eq!(FAILED_PERIODS, 3);
}

// ---- every outcome, with its close code and its time ----------------------------------------

/// TEST-9: every outcome of a period and the way they follow each other, with the code and the
/// instant of the close. The last reply repeats.
#[tokio::test(start_paused = true)]
async fn every_outcome_sequence_closes_with_its_code_at_its_time() {
    use Reply::{Hang, Revoked, Slow, Valid};
    let cases: &[(&str, &[Reply], u16, Duration)] = &[
        ("revoked at the first period", &[Revoked], 4401, secs(30)),
        ("revoked at the second", &[Valid, Revoked], 4401, secs(60)),
        ("store error three times", &[FAILED], 1011, secs(90)),
        ("store busy three times", &[BUSY], 1011, secs(90)),
        ("mixed errors", &[FAILED, BUSY, FAILED], 1011, secs(90)),
        (
            "a lookup that hangs: timeout, then two skipped periods",
            &[Hang],
            1011,
            secs(90),
        ),
        (
            "two errors then a third attempt that times out",
            &[FAILED, FAILED, Hang],
            1011,
            secs(95),
        ),
        (
            "a lookup 1 ms too slow every time",
            &[Slow(millis(5001))],
            1011,
            secs(95),
        ),
        (
            "L is the tick of the last success",
            &[Valid, FAILED],
            1011,
            secs(120),
        ),
        (
            "L is the tick of the last success, then a hang",
            &[Valid, Hang],
            1011,
            secs(120),
        ),
        (
            "a revoke outranks the failures before it",
            &[FAILED, FAILED, Revoked],
            4401,
            secs(90),
        ),
        (
            "a revoke after a success",
            &[Valid, Valid, Valid, Revoked],
            4401,
            secs(120),
        ),
    ];
    for (name, replies, code, at) in cases {
        let fake = Fake::seq(replies);
        let t0 = Instant::now();
        let socket = open(&fake);
        let (got_code, got_at) = socket.closed(t0).await;
        assert_eq!((got_code, got_at), (*code, *at), "{name}");
        // The window of ADR 0007 section 9, per case: `L` is the tick of the last success in a
        // row from the start (the upgrade's own lookup, 0 s, when there is none).
        if *code == 1011 {
            let lead = replies.iter().take_while(|r| matches!(r, Valid)).count();
            let l = secs(30 * u64::try_from(lead).unwrap());
            assert!(
                got_at >= l + secs(90) && got_at <= l + secs(95),
                "{name}: L = {l:?}, close at {got_at:?}"
            );
        }
    }
}

/// A success resets the count: two failures, a success, two failures, ... never three in a row.
#[tokio::test(start_paused = true)]
async fn a_success_resets_the_failure_count() {
    use Reply::Valid;
    let cases: &[(&str, Arc<Fake>)] = &[
        (
            "two failures then a success",
            Fake::cycle(&[FAILED, BUSY, Valid]),
        ),
        (
            "a lookup just inside the timeout",
            Fake::cycle(&[Reply::Slow(millis(4999))]),
        ),
        ("always valid", Fake::cycle(&[Valid])),
        ("a failure between successes", Fake::cycle(&[Valid, FAILED])),
    ];
    for (name, fake) in cases {
        let socket = open(fake);
        tokio::time::sleep(secs(600)).await;
        assert!(socket.is_open(), "{name}: the socket closed");
        assert!(fake.calls().len() >= 19, "{name}: it did not keep checking");
    }
}

/// The count of consecutive failed periods, as a value.
#[test]
fn the_third_failure_in_a_row_is_the_one_that_closes() {
    let mut p = Periods::default();
    assert!(!p.failed());
    assert!(!p.failed());
    p.succeeded();
    assert!(!p.failed());
    assert!(!p.failed());
    assert!(p.failed());
    assert!(
        p.failed(),
        "a fourth, were it ever counted, still says close"
    );
    p.succeeded();
    assert!(!p.failed());
}

// ---- at most one lookup outstanding ---------------------------------------------------------

/// A hung lookup is waited for 5 s and then abandoned, not repeated: the next periods are skipped
/// (counted as failed) while it is outstanding, and the socket closes at the third failed period
/// with the one lookup still running (never held open for it).
#[tokio::test(start_paused = true)]
async fn a_hung_lookup_is_never_doubled_and_never_held_the_socket_open() {
    let fake = Fake::seq(&[Reply::Hang]);
    let t0 = Instant::now();
    let socket = open(&fake);
    tokio::time::sleep(secs(89)).await;
    assert_eq!(
        fake.calls().len(),
        1,
        "a second lookup while one was outstanding"
    );
    let (code, at) = socket.closed(t0).await;
    assert_eq!((code, at), (1011, secs(90)));
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(fake.max_outstanding.load(Ordering::SeqCst), 1);
    // The abandoned lookup outlived the socket; it ends when the store does.
    assert_eq!(fake.outstanding(), 1);
    fake.release();
    for _ in 0..1000 {
        if fake.outstanding() == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(
        fake.outstanding(),
        0,
        "the count did not fall when the stall was released"
    );
}

/// An abandoned lookup that returns late is not an answer: it neither resets the count nor adds
/// to it; the next period starts a fresh lookup.
#[tokio::test(start_paused = true)]
async fn a_late_answer_of_an_abandoned_lookup_is_ignored() {
    let fake = Fake::seq(&[Reply::Hang, FAILED]);
    let t0 = Instant::now();
    let socket = open(&fake);
    // Failed periods so far: the timeout at 35 s and the skip at 60 s.
    tokio::time::sleep(secs(70)).await;
    fake.release();
    let (code, at) = socket.closed(t0).await;
    // The late `Valid` at 70 s did not reset the count: the lookup of tick 90 fails and is the
    // third. A reset would have left the socket open at 90 s.
    assert_eq!((code, at), (1011, secs(90)));
    let calls: Vec<_> = fake.calls().iter().map(|c| c.duration_since(t0)).collect();
    assert_eq!(calls, vec![secs(30), secs(90)]);
}

/// Once the abandoned lookup has returned, the next period looks again (it is not skipped for
/// ever).
#[tokio::test(start_paused = true)]
async fn a_period_after_the_lookup_returned_starts_a_new_one() {
    let fake = Fake::seq(&[Reply::Hang, Reply::Valid]);
    let socket = open(&fake);
    tokio::time::sleep(secs(40)).await;
    fake.release();
    tokio::time::sleep(secs(200)).await;
    assert!(socket.is_open());
    assert!(fake.calls().len() >= 7);
}

// ---- Skip, not Burst ------------------------------------------------------------------------

/// `MissedTickBehavior::Skip`: a task that was not polled for 100 s gets one tick, not three at
/// once. With a lookup that hangs, Skip leads to the 1011 at 150 s (the first tick at 100 s, its
/// timeout at 105 s, the skipped periods at 120 s and 150 s); Burst would count two skipped
/// periods at 100 s and close at 105 s.
#[tokio::test(start_paused = true)]
async fn missed_ticks_are_skipped_not_replayed() {
    let fake = Fake::seq(&[Reply::Hang]);
    let t0 = Instant::now();
    let socket = open(&fake);
    tokio::task::yield_now().await;
    tokio::time::advance(secs(100)).await;
    let (code, at) = socket.closed(t0).await;
    assert_eq!((code, at), (1011, secs(150)));
}

// ---- off the send path ----------------------------------------------------------------------

/// A hung lookup delays nothing that is sent: a change the feed carries at 40 s reaches the peer
/// at 40 s, with the lookup of the 30 s period still outstanding.
#[tokio::test(start_paused = true)]
async fn a_hung_lookup_delays_no_frame() {
    let fake = Fake::seq(&[Reply::Hang]);
    let (w, mut peer) = wire();
    let rig = camera_rig();
    let links = rig.links.clone();
    let slots = Arc::clone(&rig.hub.slots);
    let slot = slots.try_acquire(token("tok"), 16, 4).unwrap();
    let checker: Arc<dyn Revalidate> = Arc::<Fake>::clone(&fake);
    tokio::spawn(run(
        w,
        Arc::clone(&rig.hub),
        slot,
        "e".to_owned(),
        settings(ShutdownSignal::never()),
        Revalidation {
            since: Instant::now(),
            credential: Credential::Token("tok".to_owned()),
            checker,
        },
    ));
    let t0 = Instant::now();
    for _ in 0..3 {
        peer.json().await;
    }
    // Answer pings until 40 s, then change a camera.
    while t0.elapsed() < secs(40) {
        match tokio::time::timeout(
            secs(40).saturating_sub(t0.elapsed()),
            peer.from_server.recv(),
        )
        .await
        {
            Ok(Some(Message::Ping(_))) => peer.send(Message::Pong(Bytes::new())),
            Ok(other) => panic!("unexpected {other:?}"),
            Err(_) => break,
        }
    }
    assert_eq!(fake.calls().len(), 1);
    links.set("cam-a", LinkState::Backoff, 2);
    let pushed = loop {
        match peer.next().await {
            Some(Message::Ping(_)) => peer.send(Message::Pong(Bytes::new())),
            Some(Message::Text(t)) => break serde_json::from_str::<Value>(t.as_str()).unwrap(),
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(pushed["type"], "camera_health");
    assert!(
        t0.elapsed() < secs(42),
        "the push waited for the lookup: {:?}",
        t0.elapsed()
    );
}

// ---- the task ends with the socket ----------------------------------------------------------

/// When the socket ends the re-validation stops: no lookup is started for a socket that is gone.
#[tokio::test(start_paused = true)]
async fn the_revalidation_stops_with_its_socket() {
    let fake = Fake::seq(&[Reply::Valid]);
    let socket = open(&fake);
    tokio::time::sleep(secs(40)).await;
    assert_eq!(fake.calls().len(), 1);
    socket.peer_close.send(Ok(Message::Close(None))).unwrap();
    tokio::time::sleep(secs(1)).await;
    assert!(socket.task.is_finished());
    tokio::time::sleep(secs(300)).await;
    assert_eq!(
        fake.calls().len(),
        1,
        "a lookup for a socket that had ended"
    );
}

/// The socket closing for another reason (shutdown) is not turned into a credential close.
#[tokio::test(start_paused = true)]
async fn shutdown_still_closes_1001_with_the_revalidation_running() {
    let fake = Fake::seq(&[Reply::Valid]);
    let (trigger, signal) = shutdown_channel();
    let (w, mut peer) = wire();
    let rig = camera_rig();
    let slot = rig.hub.slots.try_acquire(token("tok"), 16, 4).unwrap();
    let checker: Arc<dyn Revalidate> = Arc::<Fake>::clone(&fake);
    let task = tokio::spawn(run(
        w,
        Arc::clone(&rig.hub),
        slot,
        "e".to_owned(),
        settings(signal),
        Revalidation {
            since: Instant::now(),
            credential: Credential::Token("tok".to_owned()),
            checker,
        },
    ));
    for _ in 0..3 {
        peer.json().await;
    }
    trigger.fire();
    peer.expect_close(1001).await;
    peer.send(Message::Close(None));
    task.await.unwrap();
}

// ---- W1: a stalled store, sixteen sockets ---------------------------------------------------

/// ADR 0007 W1: every socket's lookup is stalled right after a successful check. **Per socket,
/// relative to its own last successful check `L`**, the 1011 lands between `L + 90` and `L + 95 s`
/// (never 4401), and the instrumented outstanding-lookup count never exceeds the sockets open
/// (16 here; the bound with the request-path permits is 16 + 16 = 32), also after the sockets
/// have closed; it falls to 0 when the stall is released.
#[tokio::test(start_paused = true)]
async fn a_stalled_store_closes_every_socket_1011_between_l_plus_90_and_l_plus_95() {
    let fake = Fake::new(|_, n| if n == 0 { Reply::Valid } else { Reply::Hang });
    let t0 = Instant::now();
    let sockets: Vec<_> = (0..16)
        .map(|i| open_as(&fake, &format!("tok{i}"), &rig()))
        .collect();
    let mut closes = Vec::new();
    for socket in sockets {
        closes.push(socket.closed(t0).await);
    }
    // L is the tick at which the last successful check started: 30 s.
    let l = secs(30);
    for (i, (code, at)) in closes.iter().enumerate() {
        assert_eq!(*code, 1011, "socket {i}");
        assert!(
            *at >= l + secs(90) && *at <= l + secs(95),
            "socket {i} closed at {at:?}"
        );
    }
    assert!(
        fake.max_outstanding.load(Ordering::SeqCst) <= 16,
        "more lookups outstanding than sockets: {}",
        fake.max_outstanding.load(Ordering::SeqCst)
    );
    // Every socket is closed and its abandoned lookup is still there.
    assert_eq!(fake.outstanding(), 16);
    tokio::time::sleep(secs(300)).await;
    assert_eq!(
        fake.outstanding(),
        16,
        "the count grew or fell without a release"
    );
    fake.release();
    for _ in 0..10_000 {
        if fake.outstanding() == 0 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert_eq!(fake.outstanding(), 0);
}

/// Sockets are independent: one with a failing store closes while another with a good one stays.
#[tokio::test(start_paused = true)]
async fn each_socket_counts_its_own_periods() {
    let fake = Fake::new(|id, _| if id == "bad" { FAILED } else { Reply::Valid });
    let t0 = Instant::now();
    let bad = open_as(&fake, "bad", &rig());
    let good = open_as(&fake, "good", &rig());
    assert_eq!(bad.closed(t0).await, (1011, secs(90)));
    assert!(good.is_open());
}

// ---- the production check: tokens and sessions ----------------------------------------------

mod auth_revalidator {
    use axum::http::HeaderMap;
    use wardenlens_core::session::SessionId;
    use wardenlens_core::token_store::{TokenId, TokenRecord, TokenStore, TokenStoreError};
    use wardenlens_core::user::Role;

    type Answer = Result<Option<bool>, TokenStoreError>;

    use super::*;
    use crate::auth::AuthRevalidator;
    use crate::auth::{CookieChecks, SessionAuth};
    use crate::sessions::Authed;
    use crate::sessions::Refusal;

    /// A token store with one scripted answer.
    struct Store(Result<Option<bool>, TokenStoreError>);

    impl TokenStore for Store {
        /// The pre-auth lookup: a re-validation must never use it (ADR 0007 section 9).
        fn find(
            &self,
            _id: &TokenId,
        ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
            std::future::ready(Err(TokenStoreError::Failed))
        }

        fn find_authenticated(
            &self,
            _id: &TokenId,
        ) -> impl Future<Output = Result<Option<TokenRecord>, TokenStoreError>> + Send {
            std::future::ready(self.0.map(|found| {
                found.map(|revoked| TokenRecord {
                    digest: [0; 32],
                    revoked,
                    role: Role::Viewer,
                })
            }))
        }
    }

    /// A session service that answers re-validation from a script and nothing else.
    struct Sessions(Result<Verdict, CheckError>);

    impl SessionAuth for Sessions {
        fn authenticate<'a>(
            &'a self,
            _headers: &'a HeaderMap,
        ) -> BoxFuture<'a, Result<Authed, Refusal>> {
            panic!("re-validation never authenticates a request");
        }
        fn check_cookie(
            &self,
            _headers: &HeaderMap,
            _id: &SessionId,
            _checks: CookieChecks,
        ) -> Result<(), Refusal> {
            panic!("re-validation never checks a cookie");
        }
        fn check_fresh(&self, _: &HeaderMap, _: &Authed) -> Result<(), Refusal> {
            panic!("re-validation never needs a fresh check");
        }
        fn check_origin(&self, _headers: &HeaderMap) -> Result<(), Refusal> {
            panic!("re-validation never checks an origin");
        }
        fn revalidate<'a>(
            &'a self,
            _id: &'a SessionId,
        ) -> BoxFuture<'a, Result<Verdict, CheckError>> {
            Box::pin(std::future::ready(self.0))
        }
        fn touch<'a>(&'a self, _caller: &'a mut Authed) -> BoxFuture<'a, ()> {
            panic!("re-validation never touches a session");
        }
    }

    const ID: &str = "abcdefgh";

    fn token(
        answer: Result<Option<bool>, TokenStoreError>,
        id: &str,
    ) -> (Arc<dyn Revalidate>, Credential) {
        (
            Arc::new(AuthRevalidator::new(Arc::new(Store(answer)), None)),
            Credential::Token(id.to_owned()),
        )
    }

    /// TEST-9: every answer a token store can give, and what the socket concludes.
    #[tokio::test]
    async fn every_token_store_answer_has_its_verdict() {
        let cases: &[(&str, Answer, &str, Result<Verdict, CheckError>)] = &[
            ("a live token", Ok(Some(false)), ID, Ok(Verdict::Valid)),
            ("a revoked token", Ok(Some(true)), ID, Ok(Verdict::Revoked)),
            ("no such token", Ok(None), ID, Ok(Verdict::Revoked)),
            (
                "the store did not answer in time",
                Err(TokenStoreError::Unavailable),
                ID,
                Err(CheckError::StoreBusy),
            ),
            (
                "the store failed",
                Err(TokenStoreError::Failed),
                ID,
                Err(CheckError::StoreFailed),
            ),
            // An id that cannot name a token never reaches the store as a valid one.
            (
                "a malformed id",
                Ok(Some(false)),
                "NOT-AN-ID",
                Ok(Verdict::Revoked),
            ),
            ("an empty id", Ok(Some(false)), "", Ok(Verdict::Revoked)),
        ];
        for (name, answer, id, expected) in cases {
            let (checker, credential) = token(*answer, id);
            assert_eq!(checker.check(credential).await, *expected, "{name}");
        }
    }

    fn session_id() -> SessionId {
        SessionId::from_bytes([7; 32])
    }

    #[tokio::test]
    async fn a_session_is_checked_by_the_session_service_and_never_by_the_token_store() {
        let cases = [
            Ok(Verdict::Valid),
            Ok(Verdict::Revoked),
            Err(CheckError::StoreBusy),
            Err(CheckError::StoreFailed),
        ];
        for answer in cases {
            // The token store would say Revoked for everything: the answer must be the service's.
            let sessions: Arc<dyn SessionAuth> = Arc::new(Sessions(answer));
            let checker: Arc<dyn Revalidate> = Arc::new(AuthRevalidator::new(
                Arc::new(Store(Ok(None))),
                Some(sessions),
            ));
            let got = checker.check(Credential::Session(session_id())).await;
            assert_eq!(got, answer);
        }
    }

    /// A session socket on a router with no session service cannot exist; if it does, it closes.
    #[tokio::test]
    async fn a_session_without_a_session_service_is_revoked() {
        let checker: Arc<dyn Revalidate> =
            Arc::new(AuthRevalidator::new(Arc::new(Store(Ok(Some(false)))), None));
        let got = checker.check(Credential::Session(session_id())).await;
        assert_eq!(got, Ok(Verdict::Revoked));
    }
}

// ---- what a caller is re-validated by -------------------------------------------------------

#[test]
fn a_caller_is_looked_up_again_by_its_token_id_or_its_session_id() {
    use wardenlens_core::user::Role;

    use crate::auth::Caller;
    let token = Caller::Token {
        role: Role::Viewer,
        id: "abcdefgh".to_owned(),
    };
    assert!(matches!(token.credential(), Credential::Token(id) if id == "abcdefgh"));
}

// ---- R3: the ticks count from L, the start of the upgrade's own lookup ------------------------

/// TEST-9: where the first tick falls, for an `L` of every age (a lookup that began `age` before
/// the socket opened) and never at or before the open.
#[test]
fn the_first_tick_is_l_plus_30_s_and_never_at_or_before_the_open() {
    use crate::revalidation::watch::first_tick;
    let now = Instant::now();
    let cases: &[(&str, Duration, Duration)] = &[
        ("an L that is now", Duration::ZERO, secs(30)),
        ("a 1.9 s upgrade lookup", millis(1900), millis(28_100)),
        ("a 2 s upgrade lookup", secs(2), secs(28)),
        ("an L 29.999 s old", millis(29_999), millis(1)),
        ("an L exactly 30 s old: not at once", secs(30), secs(30)),
        ("an L older than that: counted from now", secs(45), secs(30)),
    ];
    for (name, age, expected) in cases {
        let since = now.checked_sub(*age).unwrap();
        assert_eq!(
            first_tick(since, now).duration_since(now),
            *expected,
            "{name}"
        );
    }
}

/// A slow upgrade lookup moves nothing: with `L` 1.9 s before the open, the first check is at
/// `L + 30 s` and the `1011` of two failures and a timing-out third lands at `L + 95 s`, not at
/// `L + 96.9 s` (ticks counted from the open, the bug the adversary found).
#[tokio::test(start_paused = true)]
async fn a_slow_upgrade_lookup_does_not_push_the_1011_past_l_plus_95() {
    let fake = Fake::seq(&[FAILED, FAILED, Reply::Hang]);
    let t0 = Instant::now();
    let l = t0.checked_sub(millis(1900)).unwrap();
    let socket = open_since(&fake, "tok", &camera_rig(), millis(1900));
    let (code, at) = socket.closed(t0).await;
    assert_eq!(code, 1011);
    assert_eq!(t0 + at - l, secs(95));
    let calls: Vec<_> = fake.calls().iter().map(|c| c.duration_since(l)).collect();
    assert_eq!(calls, vec![secs(30), secs(60), secs(90)]);
}

// ---- a task that is gone cannot re-validate ----------------------------------------------------

/// A re-validation task that ends without saying why (it panicked) leaves the socket unchecked:
/// that is `1011`, never an open socket for ever; a verdict it did send is still the verdict.
#[tokio::test(start_paused = true)]
async fn a_revalidation_task_that_vanished_is_1011() {
    use crate::revalidation::{Ended, Watch};
    let (tx, ended) = tokio::sync::oneshot::channel();
    drop(tx);
    let mut watch = Watch {
        ended,
        task: tokio::spawn(async {}),
    };
    assert_eq!(watch.ended().await, Ended::Failed);
    let (tx, ended) = tokio::sync::oneshot::channel();
    tx.send(Ended::Revoked).unwrap();
    let mut watch = Watch {
        ended,
        task: tokio::spawn(async {}),
    };
    assert_eq!(watch.ended().await, Ended::Revoked);
}
