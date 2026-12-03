//! Login admission and the unverified-login charge (ADR 0009 section 5.1, #446): 8 slots and one
//! login in flight per peer key before the body is read, the `LoginAdmission` drop guard, the
//! reservation's drop-release, and the wiring tests of section 5.3 (every ordering is a latch,
//! the paused clock or the hash gate, never a sleep).

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use axum::body::Bytes;
use axum::http::header::CONTENT_LENGTH;
use tokio::task::JoinHandle;
use wardenlens_core::throttle::{Peer, PeerKey};

use super::*;
use crate::sessions::admission::{Admissions, AdmitRefused, LOGIN_SLOTS};

// ---- helpers ----------------------------------------------------------------------------------

fn key_of(addr: &str) -> PeerKey {
    Peer::new(addr.parse::<IpAddr>().unwrap()).key()
}

/// Whether the peer key has reached its hard limit of 20 failures (read only).
fn at_limit(h: &Harness, addr: &str) -> bool {
    let now = h.svc.now();
    h.svc.throttle().peek_peer(now, key_of(addr)).is_err()
}

/// The peer-scope failure count of `addr`, by adding failures until the key refuses. Mutates the
/// throttle, so it is the last thing a test does with that key.
fn peer_count(h: &Harness, addr: &str) -> usize {
    let now = h.svc.now();
    let key = key_of(addr);
    let mut added = 0;
    while h.svc.throttle().peek_peer(now, key).is_ok() {
        h.svc.throttle().record_peer_failure(now, key);
        added = usize::saturating_add(added, 1);
        assert!(added <= 20, "the peer key never reached its limit");
    }
    20_usize.saturating_sub(added)
}

/// A body: `head` at once, then at `at` (virtual) either `tail` and the end, or a reset.
struct TimedBody {
    head: Option<Bytes>,
    tail: Option<Bytes>,
    at: Pin<Box<tokio::time::Sleep>>,
    reset: bool,
    done: bool,
}

impl http_body::Body for TimedBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        if let Some(h) = self.head.take() {
            return Poll::Ready(Some(Ok(http_body::Frame::data(h))));
        }
        if self.done {
            return Poll::Ready(None);
        }
        if self.at.as_mut().poll(cx).is_pending() {
            return Poll::Pending;
        }
        self.done = true;
        if self.reset {
            return Poll::Ready(Some(Err(std::io::Error::from(
                std::io::ErrorKind::ConnectionReset,
            ))));
        }
        Poll::Ready(self.tail.take().map(|t| Ok(http_body::Frame::data(t))))
    }
}

const NEAR_TWO_SECONDS: Duration = Duration::from_millis(1_950);

/// A login whose body arrives in two parts: `split` bytes now, the rest (or a reset) at `at`.
fn timed(peer: &'static str, body: &str, split: usize, at: Duration, reset: bool) -> Request<Body> {
    let bytes = Bytes::copy_from_slice(body.as_bytes());
    let mut r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .peer(peer)
        .build();
    r.headers_mut().insert(CONTENT_LENGTH, body.len().into());
    *r.body_mut() = Body::new(TimedBody {
        head: Some(bytes.slice(..split)),
        tail: Some(bytes.slice(split..)),
        at: Box::pin(tokio::time::sleep(at)),
        reset,
        done: false,
    });
    r
}

/// A head with a body that never comes.
fn stalled(peer: &'static str) -> Request<Body> {
    let mut r = req(Method::POST, "/api/v1/session")
        .h("origin", ORIGIN_OK)
        .h("content-type", "application/json")
        .h("content-length", "50")
        .peer(peer)
        .build();
    *r.body_mut() = Body::new(PendingBody);
    r
}

fn spawn_request(h: &Harness, r: Request<Body>) -> JoinHandle<StatusCode> {
    let app = h.app.clone();
    tokio::spawn(async move { app.oneshot(r).await.unwrap().status() })
}

/// Lets every ready task run until `cond` holds (bounded; no time passes on the paused clock).
async fn settle(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if cond() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never settled: {what}");
}

const BAD_BODY: &str = r#"{"username":"x","password":"y","z":0}"#;

// ---- the admission state ----------------------------------------------------------------------

#[test]
fn the_state_admits_eight_keys_refuses_the_ninth_and_a_repeated_key_and_frees_on_release() {
    let a = Admissions::default();
    let keys: Vec<PeerKey> = (0..9u8).map(|i| PeerKey::V4([192, 0, 2, i])).collect();
    for k in &keys[..LOGIN_SLOTS] {
        assert_eq!(a.try_admit(*k), Ok(()));
    }
    assert_eq!(LOGIN_SLOTS, 8, "ADR 0009 section 5.1");
    assert_eq!(a.in_flight(), 8);
    assert_eq!(a.try_admit(keys[8]), Err(AdmitRefused::NoSlot), "the ninth");
    assert_eq!(a.try_admit(keys[0]), Err(AdmitRefused::NoSlot), "full wins");
    a.release(keys[3]);
    assert_eq!(a.in_flight(), 7);
    assert_eq!(
        a.try_admit(keys[0]),
        Err(AdmitRefused::KeyBusy),
        "one per key"
    );
    assert_eq!(a.in_flight(), 7, "a refusal takes nothing");
    assert_eq!(a.try_admit(keys[8]), Ok(()), "the freed slot");
    assert_eq!(a.in_flight(), 8);
    assert_eq!(a.keys_in_flight(), 8);
}

#[test]
fn releasing_a_key_that_is_not_in_flight_frees_no_slot() {
    let a = Admissions::default();
    assert_eq!(a.try_admit(PeerKey::V4([192, 0, 2, 1])), Ok(()));
    a.release(PeerKey::V4([192, 0, 2, 9]));
    assert_eq!(a.in_flight(), 1);
    assert_eq!(a.keys_in_flight(), 1);
}

// ---- slots and the per-key counter, through the router ---------------------------------------

/// "9 simultaneous logins": eight slow bodies from eight keys hold every slot, the ninth is an
/// immediate `503` (no time passes) with no hash and no charge, and the eight are freed by the 2 s
/// body deadline, each charged once.
#[tokio::test(start_paused = true)]
async fn the_ninth_simultaneous_login_is_an_immediate_503_and_the_eight_are_freed_at_2_s() {
    let h = harness();
    let peers: [&'static str; 8] = [
        "192.0.2.20:1",
        "192.0.2.21:1",
        "192.0.2.22:1",
        "192.0.2.23:1",
        "192.0.2.24:1",
        "192.0.2.25:1",
        "192.0.2.26:1",
        "192.0.2.27:1",
    ];
    let tasks: Vec<_> = peers
        .iter()
        .map(|p| spawn_request(&h, stalled(p)))
        .collect();
    settle("eight slots taken", || h.svc.admissions.in_flight() == 8).await;
    let start = tokio::time::Instant::now();
    let resp = send(&h, login_req("alice", PW).peer("192.0.2.28:1")).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(resp.headers()[RETRY_AFTER], "5");
    assert_eq!(start.elapsed(), Duration::ZERO, "answered at once");
    assert_eq!(h.codec.verifications(), 0);
    assert_eq!(h.svc.admissions.in_flight(), 8, "the refusal held nothing");
    for t in tasks {
        assert_eq!(t.await.unwrap(), StatusCode::REQUEST_TIMEOUT);
    }
    assert_eq!(start.elapsed(), Duration::from_secs(2));
    assert_eq!(h.svc.admissions.in_flight(), 0);
    assert_eq!(h.svc.admissions.keys_in_flight(), 0);
    for p in peers {
        let ip = p.split(':').next().unwrap();
        assert_eq!(peer_count(&h, ip), 1, "{p}: one 408 is one failure");
    }
    assert_eq!(
        peer_count(&h, "192.0.2.28"),
        0,
        "the 503 for the ninth is uncharged"
    );
}

/// "8 logins on one key": one slow body holds the key, the seven others from it are `503` at
/// once, and another address is still admitted. The key is the address (IPv4), the /64 (IPv6)
/// and one shared key for every loopback form.
#[tokio::test(start_paused = true)]
async fn one_login_per_peer_key_the_other_seven_from_one_key_are_503_and_another_key_is_admitted() {
    // (holder, same key, other key)
    let cases: [(&'static str, &'static str, &'static str); 3] = [
        ("192.0.2.10:1", "192.0.2.10:2", "192.0.2.11:1"),
        (
            "[2001:db8:0:1::1]:1",
            "[2001:db8:0:1::ffff]:1",
            "[2001:db8:0:2::1]:1",
        ),
        ("127.0.0.1:1", "[::1]:1", "192.0.2.12:1"),
    ];
    for (holder, same, other) in cases {
        let h = harness();
        let held = spawn_request(&h, stalled(holder));
        settle("the key is held", || h.svc.admissions.in_flight() == 1).await;
        let start = tokio::time::Instant::now();
        for i in 0..7 {
            let resp = send(&h, login_req("alice", PW).peer(same)).await;
            assert_eq!(
                resp.status(),
                StatusCode::SERVICE_UNAVAILABLE,
                "{same} #{i}"
            );
            assert_eq!(resp.headers()[RETRY_AFTER], "5");
        }
        assert_eq!(start.elapsed(), Duration::ZERO, "no waiting for the key");
        assert_eq!(h.codec.verifications(), 0, "no hash for a refused key");
        assert_eq!(h.svc.admissions.in_flight(), 1);
        let ok = send(&h, login_req("alice", PW).peer(other)).await;
        assert_eq!(ok.status(), StatusCode::OK, "{other} is another key");
        assert_eq!(held.await.unwrap(), StatusCode::REQUEST_TIMEOUT);
        assert_eq!(h.svc.admissions.in_flight(), 0);
        // The key is free again.
        let again = send(&h, login_req("alice", PW).peer(same)).await;
        assert_eq!(again.status(), StatusCode::OK, "{same} after the release");
        // Only the held login was charged: the seven refusals and the successes cost nothing.
        let ip = holder
            .rsplit_once(':')
            .unwrap()
            .0
            .trim_matches(|c| c == '[' || c == ']')
            .to_owned();
        // (The loopback key is soft: the peek never refuses it, so its count cannot be read.)
        if key_of(&ip) != PeerKey::Loopback {
            assert_eq!(peer_count(&h, &ip), 1, "{holder}");
        }
    }
}

// ---- the drop guard ---------------------------------------------------------------------------

/// A client reset before the spawn (here: during the body) charges the peer exactly once and
/// releases the slot and the key.
#[tokio::test(start_paused = true)]
async fn a_client_reset_before_the_spawn_charges_the_peer_once_and_releases_the_slot() {
    let h = harness();
    let task = spawn_request(&h, stalled(LAN));
    settle("admitted", || h.svc.admissions.in_flight() == 1).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(h.svc.admissions.in_flight(), 0);
    assert_eq!(h.svc.admissions.keys_in_flight(), 0);
    assert_eq!(h.codec.verifications(), 0);
    assert_eq!(peer_count(&h, "192.0.2.10"), 1, "exactly one failure");
}

/// A client reset while the user is read (after the reservation, before the spawn): the
/// reservation is released at once (nothing pending until the 30 s expiry), the peer is charged
/// exactly once, and the slot and the key are free.
#[tokio::test(start_paused = true)]
async fn a_client_reset_during_the_user_read_releases_the_reservation_and_charges_once() {
    let latch = Arc::new(Notify::new());
    let fake = Fake {
        list_latch: Some(latch),
        ..Fake::default()
    };
    let h = harness_with(fake.clone(), config(true, true, Environment::Production));
    let hash = h.codec.hash(&SecretString::from(PW.to_owned())).unwrap();
    fake.add_user(1, "alice", &hash, Role::Viewer);
    let task = spawn_request(&h, login_req("alice", PW).build());
    fake.reached.notified().await;
    assert_eq!(h.svc.throttle().reservations_in_flight(), 1);
    assert_eq!(h.svc.admissions.in_flight(), 1);
    task.abort();
    let _ = task.await;
    assert_eq!(
        h.svc.throttle().reservations_in_flight(),
        0,
        "released by the drop, not by the 30 s expiry"
    );
    assert_eq!(h.svc.admissions.in_flight(), 0);
    assert_eq!(h.svc.admissions.keys_in_flight(), 0);
    assert_eq!(h.codec.verifications(), 0);
    assert_eq!(peer_count(&h, "192.0.2.10"), 1);
}

/// Drop order (section 5.1): the charge is recorded **before** the key is released, so the next
/// request from that key already sees it. The test holds the admission state lock: the drop can
/// charge (the throttle is free) but cannot release, so once it has charged, the key is still
/// held. A release that came first would block before charging, and the charge would never show:
/// the wait for it ends at a 30 s hang guard (a failure), never by a sleep.
#[test]
fn the_charge_is_recorded_before_the_key_is_released() {
    let h = harness();
    let key = key_of("192.0.2.10");
    // 19 charged failures: the one more that the drop records is what reaches the limit.
    let now = h.svc.now();
    for _ in 0..19 {
        h.svc.throttle().record_peer_failure(now, key);
    }
    assert!(!at_limit(&h, "192.0.2.10"));
    let admission = h.svc.admit(key).unwrap();
    let state = h.svc.admissions.hold();
    let dropper = std::thread::spawn(move || drop(admission));
    let guard = Instant::now();
    while !at_limit(&h, "192.0.2.10") {
        assert!(
            guard.elapsed() < Duration::from_secs(30),
            "hang guard: the drop never charged while the key was still held"
        );
        std::thread::yield_now();
    }
    drop(state);
    dropper.join().unwrap();
    assert_eq!(h.svc.admissions.keys_in_flight(), 0);
    assert_eq!(h.svc.admissions.in_flight(), 0);
}

/// A disarmed admission releases without charging; an armed one charges once.
#[test]
fn a_disarmed_admission_charges_nothing_and_an_armed_one_charges_once() {
    let h = harness();
    let mut quiet = h.svc.admit(key_of("192.0.2.10")).unwrap();
    quiet.disarm();
    drop(quiet);
    assert_eq!(h.svc.admissions.in_flight(), 0);
    let loud = h.svc.admit(key_of("192.0.2.10")).unwrap();
    drop(loud);
    assert_eq!(peer_count(&h, "192.0.2.10"), 1);
}

/// After the spawn the job owns the slot: a dropped request future leaves it held until the job
/// ends (the ninth login is a `503` meanwhile), nothing is charged for a correct password, and
/// the slot is free afterwards.
#[tokio::test(start_paused = true)]
async fn a_request_dropped_after_the_spawn_keeps_its_slot_until_the_job_ends_and_charges_nothing() {
    let (h, latch) = latched();
    let others: Vec<_> = (30..37)
        .map(|i| {
            let peer: &'static str = Box::leak(format!("192.0.2.{i}:1").into_boxed_str());
            spawn_request(&h, stalled(peer))
        })
        .collect();
    let job = spawn_request(&h, login_req("alice", PW).build());
    until_stalled_in_the_store(&h).await;
    assert_eq!(h.svc.admissions.in_flight(), 8);
    job.abort();
    let _ = job.await;
    assert_eq!(
        h.svc.admissions.in_flight(),
        8,
        "the job still owns its slot"
    );
    let resp = send(&h, login_req("alice", PW).peer("192.0.2.99:1")).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "the ninth");
    latch.notify_one();
    until_finished(&h).await;
    settle("the job's slot is released", || {
        h.svc.admissions.in_flight() == 7
    })
    .await;
    assert_eq!(h.fake.sessions(), 1);
    assert_eq!(
        peer_count(&h, "192.0.2.10"),
        0,
        "a correct password is free"
    );
    for t in others {
        assert_eq!(t.await.unwrap(), StatusCode::REQUEST_TIMEOUT);
    }
}

// ---- ends that are not charged ----------------------------------------------------------------

/// A server-side failure after admission (the user read) is a `503`, releases everything and
/// charges nothing: 19 charged attempts afterwards still leave the peer below its limit.
#[tokio::test]
async fn a_user_read_failure_is_503_releases_the_slot_and_charges_nothing() {
    let h = harness();
    h.fake.with(|d| d.fail_list = true);
    let resp = send(&h, login_req("alice", PW)).await;
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    h.fake.with(|d| d.fail_list = false);
    assert_eq!(h.svc.admissions.in_flight(), 0);
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0);
    assert_eq!(peer_count(&h, "192.0.2.10"), 0);
}

/// The admission peek's `429` is answered with the guard disarmed: it must not push the lockout
/// out. Twenty failures 30 s apart; at 10 minutes the oldest leaves in 300 s, and still in 240 s
/// a minute later. A charged peek would add a 21st failure and make the second oldest the one
/// that must leave (320 s).
#[tokio::test]
async fn the_peeks_own_429_charges_nothing_and_does_not_extend_the_lockout() {
    let h = harness();
    let key = key_of("192.0.2.10");
    for i in 0..20 {
        let at = Timestamp::from_unix_millis(T0 + i * 30_000);
        h.svc.throttle().record_peer_failure(at, key);
    }
    h.clock.0.store(T0 + 600_000, Ordering::SeqCst);
    let first = send(&h, login_req("alice", PW)).await;
    assert_eq!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(first.headers()[RETRY_AFTER], "300");
    h.clock.0.store(T0 + 660_000, Ordering::SeqCst);
    let second = send(&h, login_req("alice", PW)).await;
    assert_eq!(second.headers()[RETRY_AFTER], "240");
    assert_eq!(h.svc.admissions.in_flight(), 0);
}

/// No peer address (the listener was not served with connect info): `503`, nothing held and
/// nothing charged, however many there are (no shared key); over plain HTTP the transport check
/// still comes first.
#[tokio::test]
async fn a_login_with_no_peer_address_fails_closed_with_503_and_shares_no_key() {
    let h = harness();
    for i in 0..25 {
        let mut r = login_req("alice", PW).build();
        r.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
        let resp = h.app.clone().oneshot(r).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{i}");
        assert_eq!(resp.headers()[RETRY_AFTER], "5");
    }
    assert_eq!(h.codec.verifications(), 0);
    assert_eq!(h.svc.admissions.in_flight(), 0);
    assert_eq!(h.svc.throttle().reservations_in_flight(), 0);
    // No key was charged: not the unspecified address a missing peer used to become.
    assert_eq!(peer_count(&h, "0.0.0.0"), 0);
    let ok = send(&h, login_req("alice", PW)).await;
    assert_eq!(
        ok.status(),
        StatusCode::OK,
        "a peer with an address is unaffected"
    );
}

// ---- the wiring tests of section 5.3 ----------------------------------------------------------

/// 64 slow-body logins from 64 distinct peers, **all at once**, through the real limit layers
/// (`with_layers`, 64 in flight): only 8 take a slot and 56 are an immediate `503` (so a login
/// flood holds at most 8 of the 64 connection slots), the 8 are freed by the 2 s body deadline
/// with a `408` and charge their peer once, the 56 charge nothing, and an authenticated `GET`
/// answers `200` while the 8 are still waiting. With `LOGIN_SLOTS = 64` there are no `503`s and
/// this fails.
#[tokio::test(start_paused = true)]
async fn sixty_four_slow_body_logins_leave_eight_slots_and_56_immediate_503s_while_a_get_answers() {
    let h = harness();
    let login = log_in(&h, "alice").await;
    let app = crate::with_layers(
        h.app.clone(),
        crate::Limits {
            max_in_flight: 64,
            ..crate::LIMITS
        },
    );
    let peers: Vec<&'static str> = (0..64u16)
        .map(|n| {
            let s: &'static str =
                Box::leak(format!("198.51.{}.{}:1", n / 200, n % 200 + 1).into_boxed_str());
            s
        })
        .collect();
    let start = tokio::time::Instant::now();
    let tasks: Vec<_> = peers
        .iter()
        .map(|p| {
            let app = app.clone();
            let r = stalled(p);
            tokio::spawn(async move { app.oneshot(r).await.unwrap().status() })
        })
        .collect();
    settle("56 are refused at once and 8 hold the slots", || {
        h.svc.admissions.in_flight() == 8 && tasks.iter().filter(|t| t.is_finished()).count() == 56
    })
    .await;
    assert_eq!(start.elapsed(), Duration::ZERO, "the 56 answered at once");
    let get = with_session(req(Method::GET, "/api/v1/session"), &login).peer("192.0.2.200:1");
    let resp = app.clone().oneshot(get.build()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "the GET meanwhile");
    assert_eq!(start.elapsed(), Duration::ZERO);
    let mut refused = Vec::new();
    let mut timed_out = Vec::new();
    for (p, t) in peers.iter().zip(tasks) {
        match t.await.unwrap() {
            StatusCode::SERVICE_UNAVAILABLE => refused.push(*p),
            StatusCode::REQUEST_TIMEOUT => timed_out.push(*p),
            other => panic!("{p}: {other}"),
        }
    }
    assert_eq!((refused.len(), timed_out.len()), (56, 8));
    assert_eq!(start.elapsed(), Duration::from_secs(2), "the body deadline");
    assert_eq!(h.svc.admissions.in_flight(), 0);
    for p in timed_out {
        assert_eq!(
            peer_count(&h, p.split(':').next().unwrap()),
            1,
            "{p}: charged once"
        );
    }
    for p in refused {
        assert_eq!(
            peer_count(&h, p.split(':').next().unwrap()),
            0,
            "{p}: a 503 is free"
        );
    }
}

/// Concurrent wrong-password logins for one name from four peers (eight attempts each, one at a
/// time per peer): exactly five verifications per pair, the rest `429`.
#[tokio::test]
async fn concurrent_wrong_logins_run_at_most_five_verifications_per_pair() {
    let h = harness();
    let peers: [&'static str; 4] = [
        "192.0.2.41:1",
        "192.0.2.42:1",
        "192.0.2.43:1",
        "192.0.2.44:1",
    ];
    let tasks: Vec<_> = peers
        .iter()
        .map(|p| {
            let app = h.app.clone();
            let p: &'static str = p;
            tokio::spawn(async move {
                let mut seen = Vec::new();
                for _ in 0..8 {
                    let r = login_req("alice", "wrong-password-1").peer(p).build();
                    seen.push(app.clone().oneshot(r).await.unwrap().status());
                }
                seen
            })
        })
        .collect();
    let mut unauthorized = 0;
    let mut throttled = 0;
    for t in tasks {
        for s in t.await.unwrap() {
            match s {
                StatusCode::UNAUTHORIZED => unauthorized += 1,
                StatusCode::TOO_MANY_REQUESTS => throttled += 1,
                other => panic!("unexpected {other}"),
            }
        }
    }
    assert_eq!((unauthorized, throttled), (20, 12));
    assert_eq!(h.codec.verifications(), 20, "5 per pair, 4 pairs");
}

/// N logins whose clients disconnect after their hash has started: the hash units stay held by
/// the jobs (at most 2 hashing at once, the rest wait), every job still verifies once, and each
/// records its failure.
#[tokio::test(start_paused = true)]
async fn disconnects_after_the_hash_started_leave_at_most_two_hashing_and_each_records_a_failure() {
    let h = harness();
    h.codec.probe.close_gate();
    let peers: Vec<&'static str> = (50..56)
        .map(|i| &*Box::leak(format!("192.0.2.{i}:1").into_boxed_str()))
        .collect();
    let tasks: Vec<_> = peers
        .iter()
        .map(|p| spawn_request(&h, login_req("alice", "wrong-password-1").peer(p).build()))
        .collect();
    let codec = Arc::clone(&h.codec);
    tokio::task::spawn_blocking(move || codec.probe.wait_running(2))
        .await
        .unwrap();
    // Every client goes away now: two are hashing, four wait for units.
    for t in &tasks {
        t.abort();
    }
    for t in tasks {
        let _ = t.await;
    }
    assert_eq!(h.codec.probe.running(), 2, "the jobs keep the units");
    assert_eq!(h.svc.units.available_permits(), 0);
    assert_eq!(h.svc.admissions.in_flight(), 6, "the jobs keep their slots");
    h.codec.probe.open_gate();
    until_finished(&h).await;
    settle("every job ended", || h.svc.admissions.in_flight() == 0).await;
    assert_eq!(h.codec.probe.peak(), 2, "never more than two at once");
    assert_eq!(h.codec.verifications(), 6, "each job verified once");
    for p in peers {
        let ip = p.split(':').next().unwrap();
        assert_eq!(peer_count(&h, ip), 1, "{p}: one recorded failure");
    }
}

/// The unverified-login charge over 21 sequential attempts from one address: the peer count rises
/// by exactly one per attempt (a read at 19 below the limit kills a double charge, a read at 20
/// at the limit kills a missing one), the 21st is a `429` at admission with its body unread and
/// no slot held, and another address is still admitted.
async fn twenty_one_attempts(
    case: &str,
    attempt: impl Fn(&str) -> Request<Body>,
    expect: StatusCode,
) {
    let h = harness();
    for i in 0..19 {
        let r = h.app.clone().oneshot(attempt(LAN)).await.unwrap();
        assert_eq!(r.status(), expect, "{case} #{i}");
        assert_eq!(h.svc.admissions.in_flight(), 0, "{case} #{i}: released");
    }
    assert!(
        !at_limit(&h, "192.0.2.10"),
        "{case}: 19 attempts are 19 failures, not more"
    );
    let r = h.app.clone().oneshot(attempt(LAN)).await.unwrap();
    assert_eq!(r.status(), expect, "{case} #19");
    assert!(
        at_limit(&h, "192.0.2.10"),
        "{case}: 20 attempts are 20 failures, not fewer"
    );
    // The 21st: refused before its body is read, at once, holding no slot.
    let start = tokio::time::Instant::now();
    let r = h.app.clone().oneshot(stalled(LAN)).await.unwrap();
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS, "{case}");
    assert_eq!(
        start.elapsed(),
        Duration::ZERO,
        "{case}: the body was not awaited"
    );
    assert_eq!(h.svc.admissions.in_flight(), 0, "{case}");
    let other = send(&h, login_req("alice", PW).peer("192.0.2.99:1")).await;
    assert_eq!(other.status(), StatusCode::OK, "{case}: another address");
}

/// Case 1: bodies finished at 1.95 s of virtual time with an unknown key, so `400`.
#[tokio::test(start_paused = true)]
async fn case_1_near_two_second_400_bodies_are_charged_once_each() {
    let attempt = |peer: &str| {
        let peer: &'static str = Box::leak(peer.to_owned().into_boxed_str());
        timed(peer, BAD_BODY, 10, NEAR_TWO_SECONDS, false)
    };
    twenty_one_attempts("case 1", attempt, StatusCode::BAD_REQUEST).await;
}

/// Case 3: a head, part of the body, then a reset at 1.95 s.
#[tokio::test(start_paused = true)]
async fn case_3_mid_body_resets_are_charged_once_each() {
    let attempt = |peer: &str| {
        let peer: &'static str = Box::leak(peer.to_owned().into_boxed_str());
        timed(peer, BAD_BODY, 10, NEAR_TWO_SECONDS, true)
    };
    twenty_one_attempts("case 3", attempt, StatusCode::BAD_REQUEST).await;
}

/// The 400 of case 1 really is answered at about 2 s, not before.
#[tokio::test(start_paused = true)]
async fn a_near_two_second_body_is_answered_at_1_95_s() {
    let h = harness();
    let start = tokio::time::Instant::now();
    let r = h
        .app
        .clone()
        .oneshot(timed(LAN, BAD_BODY, 10, NEAR_TWO_SECONDS, false))
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_eq!(start.elapsed(), NEAR_TWO_SECONDS);
}
