#![expect(
    clippy::arithmetic_side_effects,
    reason = "test arithmetic on small counts"
)]

use std::collections::HashMap;

use secrecy::SecretString;
use wardenlens_core::connection::JitterSource;
use wardenlens_ingest::SplitMixJitter;

use super::*;
use crate::test_support::guarded;

const LIMITS: Limits = Limits {
    quick: 2,
    wait: Duration::from_mins(15),
    metered: true,
};

fn seat(camera: &str, guard: &Arc<Guard>) -> Seat {
    Seat::new(CameraId::new(camera).unwrap(), Arc::clone(guard), LIMITS)
}

fn guard() -> Arc<Guard> {
    hosts().guard(&Host::new("192.0.2.77").unwrap(), NonZeroU16::MIN)
}

fn hosts() -> Hosts {
    Hosts::new(FingerprintKey::random().unwrap())
}

fn password(password: &str) -> Credential {
    Credential::new("u", SecretString::from(password.to_owned()))
}

/// One guard per host, in whatever spelling core takes for the same one, and port.
#[test]
fn a_guard_is_shared_by_host_and_port() {
    let hosts = hosts();
    let guard = |host: &str, port: u16| {
        hosts.guard(&Host::new(host).unwrap(), NonZeroU16::new(port).unwrap())
    };
    let nvr = guard("nvr.example.invalid", 80);
    for (host, port, same) in [
        ("nvr.example.invalid", 80, true),
        ("NVR.example.invalid", 80, true),
        ("nvr.example.invalid", 81, false),
        ("nvr2.example.invalid", 80, false),
        ("192.0.2.77", 80, false),
    ] {
        assert_eq!(Arc::ptr_eq(&nvr, &guard(host, port)), same, "{host}:{port}");
    }
}

/// How many requests a metered driver may begin: one without a credential, and as many with one as
/// the host has left, at least one.
#[test]
fn an_attempt_may_send_what_the_host_has_left() {
    guarded(true, || async {
        for (unconfirmed, logins) in [(0, 2), (1, 1), (2, 1), (5, 1)] {
            let guard = guard();
            let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
            for _ in 0..unconfirmed {
                a.take_turn().await;
                a.offer(&password("p")).unwrap();
                a.settle(Outcome::Unconfirmed(1));
            }
            for round in 0..2 {
                b.take_turn().await;
                b.offer(&password("p")).unwrap();
                let asked = (0..5).filter(|_| b.may_ask()).count();
                assert_eq!(asked, 1 + logins, "after {unconfirmed}, attempt {round}");
                b.settle(Outcome::Unconfirmed(0));
            }
            // The driver counts the one that was stopped too; the host does not.
            b.take_turn().await;
            b.offer(&password("p")).unwrap();
            let count = b.settle(Outcome::Unconfirmed(2));
            let count = count.unanswered;
            assert_eq!(count, unconfirmed + u32::try_from(logins).unwrap());
        }
    });
}

/// An attempt that is abandoned counts as the logins it had begun, at least one once it had the
/// credential, and as none before.
#[test]
fn an_abandoned_attempt_counts_what_it_may_have_sent() {
    guarded(true, || async {
        for (given, asked, count) in [(false, 0, 0), (true, 0, 1), (true, 2, 1), (true, 3, 2)] {
            let a = seat("cam-a", &guard());
            // An attempt before this one does not count again.
            a.take_turn().await;
            a.offer(&password("p")).unwrap();
            a.settle(Outcome::Unconfirmed(0));
            a.take_turn().await;
            if given {
                a.offer(&password("p")).unwrap();
            }
            for _ in 0..asked {
                assert!(a.may_ask());
            }
            a.abandon();
            a.abandon();
            let host = a.settle(Outcome::Unconfirmed(0));
            assert_eq!(host.unanswered, count, "{given} {asked}");
        }
    });
}

/// A refusal ends the count of the camera that was refused, whose credential is not sent again, and
/// not that of the others.
#[test]
fn a_refusal_ends_the_count_of_its_own_camera() {
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    a.offer(&password("p")).unwrap();
    a.settle(Outcome::Unconfirmed(1));
    b.offer(&password("q")).unwrap();
    let unanswered = |seat: &Seat, outcome| seat.settle(outcome).unanswered;
    assert_eq!(unanswered(&b, Outcome::Unconfirmed(1)), 2);
    assert_eq!(unanswered(&b, Outcome::Refused), 1);
    assert_eq!(unanswered(&a, Outcome::Connected), 1, "no login was asked");
    assert_eq!(unanswered(&a, Outcome::LoggedIn), 0);
}

/// Who may send what after "p" was refused for camera a: nobody, until the host has accepted another
/// login of that same camera, or "p" itself.
#[test]
fn a_refusal_holds_each_camera_until_its_own_login_is_accepted() {
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    let accepted = |seat: &Seat, credential: &Credential| {
        seat.offer(credential).unwrap();
        assert!(seat.may_ask() && seat.may_ask());
        seat.settle(Outcome::Connected);
        lock(&seat.attempt).asked = 0;
    };
    let (p, q) = (password("p"), password("q"));
    accepted(&b, &q);
    a.offer(&p).unwrap();
    a.settle(Outcome::Refused);
    assert_eq!((a.offer(&p), b.offer(&p)), (Err(Refused), Err(Refused)));
    accepted(&a, &q);
    assert_eq!(b.offer(&p), Err(Refused), "its own login came before");
    // Free for camera a, and then proven right.
    accepted(&a, &p);
    assert_eq!(b.offer(&p), Ok(()));
}

/// Eight refusals are kept per camera: those of one do not push out those of another.
#[test]
fn the_refusals_of_one_camera_do_not_push_out_those_of_another() {
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    a.offer(&password("a")).unwrap();
    a.settle(Outcome::Refused);
    for n in 0..20 {
        b.offer(&password(&n.to_string())).unwrap();
        b.settle(Outcome::Refused);
    }
    assert_eq!(b.offer(&password("a")), Err(Refused));
    assert_eq!(lock(&guard.record).refusals_kept(), 1 + 8);
}

/// The same credential refused again, after another one was accepted in between, takes no second
/// place: it does not push out the refusals that hold the others back.
#[test]
fn a_credential_refused_again_and_again_takes_one_place() {
    guarded(true, || async {
        let guard = guard();
        let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
        attempt(&a, "first", Outcome::Refused).await;
        for _ in 0..10 {
            attempt(&a, "good", Outcome::Connected).await;
            attempt(&a, "bad", Outcome::Refused).await;
        }
        assert_eq!(b.offer(&password("first")), Err(Refused));
        assert_eq!(b.offer(&password("bad")), Err(Refused));
        assert_eq!(lock(&guard.record).refusals_kept(), 2);
    });
}

/// A camera whose login another one was refused with says so once, that the login changed once, and
/// nothing about a change after that; and it says so again when it is held back again.
#[test]
fn a_held_back_camera_logs_each_change_once() {
    let log = crate::test_support::ThreadLog::start();
    let guard = guard();
    let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
    a.offer(&password("p")).unwrap();
    a.settle(Outcome::Refused);
    let lines = || {
        let held = log.matching(&["WARN", "camera=cam-b", "refused_for=cam-a"]);
        let changed = log.matching(&["INFO", "camera=cam-b", "changed"]);
        (held.len(), changed.len())
    };
    for (stored, given, want) in [
        ("p", false, (1, 0)),
        ("p", false, (1, 0)),
        ("q", true, (1, 1)),
        ("q", true, (1, 1)),
        ("r", true, (1, 1)),
        ("p", false, (2, 1)),
    ] {
        assert_eq!(b.offer(&password(stored)).is_ok(), given, "{stored}");
        assert_eq!(lines(), want, "{stored}: {}", log.text());
    }
}

/// Takes a turn, with a credential, and settles it.
async fn attempt(seat: &Seat, credential: &str, outcome: Outcome) -> Standing {
    seat.take_turn().await;
    seat.offer(&password(credential)).unwrap();
    assert!(seat.may_ask() && seat.may_ask());
    seat.settle(outcome)
}

/// The sources that wait, one per name in the order given, and the names in the order they get the
/// turn. Each ends its attempt without a login.
struct Line {
    waiting: Vec<tokio::task::JoinHandle<()>>,
    got: tokio::sync::mpsc::UnboundedReceiver<(String, Instant)>,
}

impl Line {
    async fn of(guard: &Arc<Guard>, names: &[&str]) -> Self {
        let (turns, got) = tokio::sync::mpsc::unbounded_channel();
        let mut waiting = Vec::new();
        for name in names {
            let (seat, turns, name) = (seat(name, guard), turns.clone(), (*name).to_owned());
            waiting.push(tokio::spawn(async move {
                seat.take_turn().await;
                turns.send((name, Instant::now())).unwrap();
                seat.settle(Outcome::Unconfirmed(0));
            }));
            tokio::task::yield_now().await;
        }
        Self { waiting, got }
    }

    async fn order(mut self) -> Vec<String> {
        let mut names = Vec::new();
        while let Some((name, _)) = self.got.recv().await {
            names.push(name);
        }
        names
    }
}

/// When the turn is free: first who had connected, then who is new, then who failed, each time the one
/// whose attempt was the longest ago, whatever the order they asked in; and nobody before the wait
/// is over.
#[test]
fn the_next_source_is_chosen_when_the_wait_is_over() {
    guarded(true, || async {
        let guard = guard();
        let step = Duration::from_secs(1);
        attempt(&seat("good-1", &guard), "p", Outcome::Connected).await;
        attempt(&seat("good-2", &guard), "p", Outcome::Connected).await;
        attempt(&seat("old", &guard), "p", Outcome::Unconfirmed(1)).await;
        tokio::time::advance(step).await;
        attempt(&seat("late", &guard), "p", Outcome::Unconfirmed(1)).await;
        let start = Instant::now();
        let mut line = Line::of(
            &guard,
            &["late", "new-1", "good-2", "old", "new-2", "good-1"],
        )
        .await;
        let (name, at) = line.got.recv().await.unwrap();
        assert_eq!((name.as_str(), at - start), ("good-1", LIMITS.wait));
        assert_eq!(
            line.order().await,
            ["good-2", "new-1", "new-2", "old", "late"]
        );
        assert_eq!(lock(&guard.record).waiting(), 0);
    });
}

/// The next source is dropped while it waits, for the turn or for the time: the one after it goes on,
/// and nothing of the dropped one is left.
#[test]
fn a_dropped_waiter_leaves_no_trace() {
    guarded(true, || async {
        for slowed in [false, true] {
            let guard = guard();
            let holder = seat("holder", &guard);
            if slowed {
                attempt(&holder, "p", Outcome::Unconfirmed(2)).await;
            } else {
                holder.take_turn().await;
            }
            let line = Line::of(&guard, &["a", "b", "c"]).await;
            assert_eq!(lock(&guard.record).waiting(), 3);
            line.waiting[0].abort();
            tokio::task::yield_now().await;
            assert_eq!(lock(&guard.record).waiting(), 2);
            holder.settle(Outcome::Unconfirmed(0));
            assert_eq!(line.order().await, ["b", "c"], "{slowed}");
        }
    });
}

/// The next source is woken for its turn and dropped before it takes it: the one after it is not
/// forgotten.
#[test]
fn a_waiter_dropped_after_its_wake_up_passes_the_turn_on() {
    guarded(true, || async {
        let guard = guard();
        let holder = seat("holder", &guard);
        holder.take_turn().await;
        let (a, b) = (seat("a", &guard), seat("b", &guard));
        let mut first = Box::pin(a.take_turn());
        let mut second = Box::pin(b.take_turn());
        assert!(poll_once(first.as_mut()).is_pending());
        assert!(poll_once(second.as_mut()).is_pending());
        holder.settle(Outcome::Unconfirmed(0));
        // Not its turn while the other one is there.
        assert!(poll_once(second.as_mut()).is_pending());
        drop(first);
        second.await;
    });
}

fn poll_once(future: std::pin::Pin<&mut impl Future<Output = ()>>) -> std::task::Poll<()> {
    future.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
}

/// A source that waits for the time goes on at once when a login is accepted meanwhile. Only a
/// camera that its own refusals do not slow can send one then.
#[test]
fn an_accepted_login_ends_the_wait_of_a_source_that_sleeps() {
    guarded(true, || async {
        let guard = guard();
        let fixed = seat("fixed", &guard);
        attempt(&fixed, "p", Outcome::Refused).await;
        attempt(&fixed, "q", Outcome::Refused).await;
        let mut line = Line::of(&guard, &["new"]).await;
        assert!(line.got.try_recv().is_err());
        let start = Instant::now();
        attempt(&fixed, "r", Outcome::Connected).await;
        line.got.recv().await.unwrap();
        assert_eq!(start.elapsed(), Duration::ZERO);
    });
}

/// The login that finds out whether the host still refuses is one credential, also where an attempt
/// may send two, and any end of its attempt but an answer puts the next one off by the wait.
#[test]
fn a_recheck_is_one_login_and_is_used_up_by_its_attempt() {
    #[derive(Debug, Clone, Copy)]
    enum End {
        Settled(Outcome),
        Abandoned,
    }
    guarded(true, || async {
        let ends = [
            End::Settled(Outcome::Unconfirmed(0)),
            End::Settled(Outcome::Unconfirmed(1)),
            End::Settled(Outcome::LoggedIn),
            End::Abandoned,
        ];
        for end in ends {
            let (guard, p) = (guard(), password("p"));
            let (a, b, c) = (
                seat("cam-a", &guard),
                seat("cam-b", &guard),
                seat("cam-c", &guard),
            );
            attempt(&b, "p", Outcome::Connected).await;
            attempt(&c, "p", Outcome::Connected).await;
            attempt(&a, "p", Outcome::Refused).await;
            let almost = LIMITS.wait.checked_sub(Duration::from_millis(1)).unwrap();
            tokio::time::advance(almost).await;
            assert_eq!(b.offer(&p), Err(Refused), "too early");
            tokio::time::advance(Duration::from_millis(1)).await;
            // An accepted login of another credential, so that the host has two left.
            attempt(&seat("cam-d", &guard), "q", Outcome::Connected).await;
            b.take_turn().await;
            assert_eq!(b.offer(&p), Ok(()), "{end:?}");
            assert_eq!((0..5).filter(|_| b.may_ask()).count(), 2, "{end:?}");
            match end {
                End::Settled(outcome) => {
                    b.settle(outcome);
                }
                End::Abandoned => b.abandon(),
            }
            assert_eq!(c.offer(&p), Err(Refused), "{end:?}");
            tokio::time::advance(almost).await;
            assert_eq!(c.offer(&p), Err(Refused), "{end:?}");
            tokio::time::advance(Duration::from_millis(1)).await;
            assert_eq!(a.offer(&p), Err(Refused), "{end:?}");
            assert_eq!(c.offer(&p), Ok(()), "{end:?}");
        }
    });
}

/// A login that was accepted after all is free for the siblings and stays refused for the camera it
/// was refused for, until that one has another login accepted.
#[test]
fn a_recheck_that_is_accepted_does_not_free_the_refused_camera() {
    guarded(true, || async {
        let (guard, p) = (guard(), password("p"));
        let (a, b, c) = (
            seat("cam-a", &guard),
            seat("cam-b", &guard),
            seat("cam-c", &guard),
        );
        attempt(&b, "p", Outcome::Connected).await;
        attempt(&a, "p", Outcome::Refused).await;
        tokio::time::advance(LIMITS.wait).await;
        attempt(&b, "p", Outcome::Connected).await;
        assert_eq!((a.offer(&p), c.offer(&p)), (Err(Refused), Ok(())));
        // A refusal after that is a new one: it may be found out again.
        attempt(&c, "p", Outcome::Refused).await;
        assert_eq!(b.offer(&p), Err(Refused));
        tokio::time::advance(LIMITS.wait).await;
        assert_eq!(b.offer(&p), Ok(()));
        attempt(&a, "q", Outcome::Connected).await;
        assert_eq!(a.offer(&p), Ok(()), "it had another one accepted");
    });
}

/// Two refusals of a login are final for all, whichever cameras they were for.
#[test]
fn a_second_refusal_is_final_for_every_camera() {
    guarded(true, || async {
        for same_camera in [true, false] {
            let (guard, p) = (guard(), password("p"));
            let (a, b, c) = (
                seat("cam-a", &guard),
                seat("cam-b", &guard),
                seat("cam-c", &guard),
            );
            attempt(&b, "p", Outcome::Connected).await;
            attempt(&c, "p", Outcome::Connected).await;
            attempt(&a, "p", Outcome::Refused).await;
            if same_camera {
                // That frees the login for this camera only.
                attempt(&a, "q", Outcome::Connected).await;
                attempt(&a, "p", Outcome::Refused).await;
            } else {
                tokio::time::advance(LIMITS.wait).await;
                attempt(&b, "p", Outcome::Refused).await;
            }
            tokio::time::advance(LIMITS.wait * 100).await;
            for seat in [&a, &b, &c] {
                assert_eq!(seat.offer(&p), Err(Refused), "{same_camera}");
            }
        }
    });
}

/// Every login of the refused attempt counts for the siblings, and those before it that got no
/// answer still do; the camera itself starts at zero.
#[test]
fn a_refusal_counts_for_the_siblings_with_what_came_before_it() {
    guarded(true, || async {
        for (before, asked, failed) in [(0, 1, 1), (1, 1, 2), (0, 2, 2)] {
            let guard = guard();
            let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
            if before > 0 {
                attempt(&a, "p", Outcome::Unconfirmed(before)).await;
            }
            a.take_turn().await;
            a.offer(&password("p")).unwrap();
            assert_eq!((0..=asked).filter(|_| a.may_ask()).count(), 1 + asked);
            assert!(!a.settle(Outcome::Refused).waits, "{before} {asked}");
            let start = Instant::now();
            a.take_turn().await;
            a.settle(Outcome::Unconfirmed(0));
            assert_eq!(start.elapsed(), Duration::ZERO);
            b.take_turn().await;
            let waited = start.elapsed();
            assert_eq!(waited == LIMITS.wait, failed >= 2, "{before} {asked}");
        }
    });
}

/// A camera that was held back sends the login once the host accepts it again. Its log does not call
/// that a change of the stored credential.
#[test]
fn a_freed_login_is_not_logged_as_a_changed_one() {
    guarded(true, || async {
        let log = crate::test_support::ThreadLog::start();
        let guard = guard();
        let (a, b, c) = (
            seat("cam-a", &guard),
            seat("cam-b", &guard),
            seat("cam-c", &guard),
        );
        attempt(&b, "p", Outcome::Connected).await;
        attempt(&a, "p", Outcome::Refused).await;
        assert_eq!(c.offer(&password("p")), Err(Refused));
        tokio::time::advance(LIMITS.wait).await;
        attempt(&b, "p", Outcome::Connected).await;
        assert_eq!(log.matching(&["INFO", "cam-b", "once more"]).len(), 1);
        attempt(&c, "p", Outcome::Connected).await;
        assert!(log.matching(&["changed;"]).is_empty(), "{}", log.text());
    });
}

/// A camera whose credential is held back keeps its place and its priority while it looks for a
/// change: with the wait over it sends the login once more before a sibling that never connected.
#[test]
fn a_turn_without_a_credential_costs_neither_place_nor_priority() {
    guarded(true, || async {
        let guard = guard();
        let (a, b) = (seat("cam-a", &guard), seat("cam-b", &guard));
        attempt(&b, "p", Outcome::Connected).await;
        attempt(&seat("other", &guard), "q", Outcome::Unconfirmed(0)).await;
        attempt(&a, "p", Outcome::Refused).await;
        for _ in 0..5 {
            b.take_turn().await;
            assert_eq!(b.offer(&password("p")), Err(Refused));
            b.settle(Outcome::Unconfirmed(0));
        }
        attempt(&seat("dead", &guard), "q", Outcome::Unconfirmed(1)).await;
        let line = Line::of(&guard, &["other", "cam-b", "dead"]).await;
        assert_eq!(line.order().await, ["cam-b", "other", "dead"]);
    });
}

/// What the random test knows of a host, written from the rule and not from the code.
#[derive(Default)]
struct Watched {
    /// Attempts begun.
    begun: u64,
    /// Per source, its attempts that still go first and the number of its latest one.
    places: HashMap<u64, (u32, u64)>,
    /// The most attempts a source without priority saw go before it.
    worst: u64,
    /// How often one with priority waited, and for how many others with priority at most.
    first: (u64, u64),
}

impl Watched {
    fn place(&self, id: u64) -> (u32, u64) {
        self.places.get(&id).copied().unwrap_or_default()
    }

    /// How many attempts may go before the one that `id` asks for now, next to `n` others.
    fn bound(&mut self, id: u64, n: u64) -> u64 {
        let (priority, last) = self.place(id);
        if priority == 0 {
            return 3 * n + 2;
        }
        let ahead = self.places.values().filter(|p| p.0 > 0 && p.1 < last);
        let ahead = u64::try_from(ahead.count()).unwrap();
        self.first = (self.first.0 + 1, self.first.1.max(ahead));
        ahead + ahead / 2 + 1
    }
}

/// Sources that connect, fail or come without a credential at random, with the limits of either
/// vendor: none waits for more attempts than ADR 0012 5.4 says, besides the one under way, and one
/// more after a turn without a credential.
#[test]
fn a_random_line_keeps_the_bounds_of_every_source() {
    guarded(true, || async {
        for (quick, n) in [2, 3]
            .into_iter()
            .flat_map(|q| [1, 2, 4, 8].map(|n| (q, n)))
        {
            let (mut worst, mut firsts, mut ahead) = (0, 0, 0);
            for seed in 0..4_u64 {
                let guard = guard();
                let watched = Arc::new(Mutex::new(Watched::default()));
                let run = |id: u64| {
                    let limits = Limits { quick, ..LIMITS };
                    let camera = CameraId::new(&format!("s-{id}")).unwrap();
                    let seat = Seat::new(camera, Arc::clone(&guard), limits);
                    let random = SplitMixJitter::new(seed * 100 + id);
                    tokio::spawn(run_at_random(seat, (id, n), random, Arc::clone(&watched)))
                };
                let tasks: Vec<_> = (0..=n).map(run).collect();
                tokio::time::sleep(Duration::from_hours(24)).await;
                for task in tasks {
                    assert!(!task.is_finished(), "a bound was exceeded");
                    task.abort();
                }
                let watched = lock(&watched);
                worst = worst.max(watched.worst);
                firsts += watched.first.0;
                ahead = ahead.max(watched.first.1);
            }
            assert!(worst >= n, "{quick} {n}: {worst}");
            assert!(
                firsts > 50 && ahead >= n / 2,
                "{quick} {n}: {firsts} {ahead}"
            );
        }
    });
}

async fn run_at_random(
    seat: Seat,
    (id, n): (u64, u64),
    mut random: SplitMixJitter,
    watched: Arc<Mutex<Watched>>,
) {
    let connects = random.next_u64() % 100;
    let empty = [0, 0, 30][usize::try_from(random.next_u64() % 3).unwrap()];
    loop {
        // Behind the others until there was an attempt.
        let mut more = 0;
        loop {
            let (bound, begun) = {
                let mut watched = lock(&watched);
                (watched.bound(id, n) + more, watched.begun)
            };
            seat.take_turn().await;
            let before = lock(&watched).begun - begun;
            assert!(before <= bound, "{id} of {n}: {before} > {bound}");
            if random.next_u64() % 100 >= empty {
                let mut watched = lock(&watched);
                if watched.place(id).0 == 0 {
                    watched.worst = watched.worst.max(before);
                }
                break;
            }
            tokio::time::sleep(Duration::from_millis(random.next_u64() % 4_000)).await;
            seat.settle(Outcome::Unconfirmed(0));
            more = 1;
            tokio::time::sleep(Duration::from_millis(random.next_u64() % 30_000)).await;
        }
        lock(&watched).begun += 1;
        seat.offer(&password("p")).unwrap();
        assert!(seat.may_ask() && seat.may_ask());
        tokio::time::sleep(Duration::from_millis(random.next_u64() % 10_000)).await;
        let connected = random.next_u64() % 100 < connects;
        {
            let mut watched = lock(&watched);
            let priority = if connected {
                2
            } else {
                watched.place(id).0.saturating_sub(1)
            };
            let number = watched.begun;
            watched.places.insert(id, (priority, number));
        }
        seat.settle(if connected {
            Outcome::Connected
        } else {
            Outcome::Unconfirmed(u32::try_from(random.next_u64() % 2).unwrap())
        });
        tokio::time::sleep(Duration::from_millis(random.next_u64() % 30_000)).await;
    }
}

/// A refused login ends the priority of its camera, which goes to the end of the line.
#[test]
fn a_refused_camera_has_no_priority() {
    guarded(true, || async {
        let guard = guard();
        attempt(&seat("other", &guard), "p", Outcome::Unconfirmed(0)).await;
        let changed = seat("changed", &guard);
        attempt(&changed, "p", Outcome::Connected).await;
        attempt(&changed, "q", Outcome::Refused).await;
        // Held until both wait.
        let holder = seat("holder", &guard);
        holder.take_turn().await;
        let line = Line::of(&guard, &["changed", "other"]).await;
        holder.settle(Outcome::Unconfirmed(0));
        assert_eq!(line.order().await, ["other", "changed"]);
    });
}

/// An attempt that was cut off after its credential was given is one: its camera goes behind those
/// that were tried before it.
#[test]
fn an_abandoned_attempt_is_an_attempt() {
    guarded(true, || async {
        let guard = guard();
        let stopped = seat("stopped", &guard);
        attempt(&stopped, "p", Outcome::Unconfirmed(0)).await;
        attempt(&seat("other", &guard), "p", Outcome::Unconfirmed(0)).await;
        stopped.take_turn().await;
        stopped.offer(&password("p")).unwrap();
        stopped.abandon();
        attempt(&seat("third", &guard), "p", Outcome::Unconfirmed(0)).await;
        // Held until both wait.
        let holder = seat("holder", &guard);
        holder.take_turn().await;
        let line = Line::of(&guard, &["stopped", "other"]).await;
        holder.settle(Outcome::Unconfirmed(0));
        assert_eq!(line.order().await, ["other", "stopped"]);
    });
}
