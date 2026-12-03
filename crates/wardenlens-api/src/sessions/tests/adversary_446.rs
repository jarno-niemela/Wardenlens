//! Adversary, #446 deviation (a): the wait for hash units runs inside the spawned job, so a client
//! reset during that wait is charged by the job's own outcome, not by the admission guard. ADR 0009
//! section 5.1 lists "a client reset or close at any point before the job is spawned, the wait for
//! hash units included (the reservation is then released and the guard charges)", and 5.2: "a
//! client that goes away while waiting for units has its reservation released **and** is charged
//! one peer-scope failure". Ordering is by the hash gate and the service's own counters; the only
//! real time is the code's own 2 s `HASH_WAIT`.

use std::net::IpAddr;
use std::sync::atomic::Ordering;

use wardenlens_core::throttle::{Peer, PeerKey};

use super::*;

fn key_of(addr: &str) -> PeerKey {
    Peer::new(addr.parse::<IpAddr>().unwrap()).key()
}

/// The peer-scope failure count of `addr` (mutates the throttle: the last use of that key).
fn peer_count(h: &Harness, addr: &str) -> usize {
    let now = h.svc.now();
    let key = key_of(addr);
    let mut added = 0_usize;
    while h.svc.throttle().peek_peer(now, key).is_ok() {
        h.svc.throttle().record_peer_failure(now, key);
        added = added.saturating_add(1);
        assert!(added <= 20, "the peer key never reached its limit");
    }
    20_usize.saturating_sub(added)
}

async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..6_000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("hang guard: {what}");
}

fn reservations(h: &Harness) -> usize {
    h.svc.throttle().reservations_in_flight()
}

/// Two correct logins hold both hash units behind the closed gate; then `peer` logs in with `pw`
/// and its client goes away while that login waits for units. Returns the two holders.
async fn reset_during_the_hash_wait(
    h: &Harness,
    peer: &'static str,
    pw: &str,
) -> Vec<tokio::task::JoinHandle<StatusCode>> {
    h.codec.probe.close_gate();
    let holders: Vec<_> = ["192.0.2.201:1", "192.0.2.202:1"]
        .into_iter()
        .map(|p| {
            let app = h.app.clone();
            let r = login_req("alice", PW).peer(p).build();
            tokio::spawn(async move { app.oneshot(r).await.unwrap().status() })
        })
        .collect();
    let codec = Arc::clone(&h.codec);
    tokio::task::spawn_blocking(move || codec.probe.wait_running(2))
        .await
        .unwrap();
    let app = h.app.clone();
    let r = login_req("alice", pw).peer(peer).build();
    let waiter = tokio::spawn(async move { app.oneshot(r).await.unwrap().status() });
    until("the third login waits for units", || {
        h.svc.waiting.load(Ordering::SeqCst) == 1
    })
    .await;
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    holders
}

/// Wrong password, reset during the hash wait, units come later: one failure, never two.
#[tokio::test]
async fn adv446_a_reset_in_the_hash_wait_with_a_wrong_password_is_charged_once() {
    let h = harness();
    let holders = reset_during_the_hash_wait(&h, "192.0.2.77:1", "wrong-password-1").await;
    h.codec.probe.open_gate();
    for t in holders {
        assert_eq!(t.await.unwrap(), StatusCode::OK);
    }
    until("every job ended", || reservations(&h) == 0).await;
    assert_eq!(h.svc.admissions.in_flight(), 0);
    assert_eq!(peer_count(&h, "192.0.2.77"), 1);
}

/// Right password, reset during the hash wait: no charge, and the job still logs in (an orphan
/// session, accepted by section 5.2).
#[tokio::test]
async fn adv446_a_reset_in_the_hash_wait_with_the_right_password_is_not_charged() {
    let h = harness();
    let holders = reset_during_the_hash_wait(&h, "192.0.2.78:1", PW).await;
    h.codec.probe.open_gate();
    for t in holders {
        assert_eq!(t.await.unwrap(), StatusCode::OK);
    }
    until("every job ended", || reservations(&h) == 0).await;
    assert_eq!(
        h.fake.sessions(),
        3,
        "the orphan session of the reset login"
    );
    assert_eq!(peer_count(&h, "192.0.2.78"), 0);
}

/// The ADR's own case: the client goes away while waiting for units and **never gets them** (the
/// 2 s wait runs out while both units stay busy). Amended behaviour (ADR 0009 5.1/5.2, #446): the
/// unit wait runs inside the spawned job, a reset during it does not cancel the job, and a wait
/// timeout is the uncharged server-side `503`, the same as for a client that stays connected: the
/// peer is charged nothing and nothing is left pending.
// #446 r2: ruled edit (renamed; asserts the amended behaviour: charge 0, nothing pending)
#[tokio::test]
async fn adv446_a_reset_in_the_hash_wait_that_then_times_out_is_uncharged_and_leaves_nothing_pending()
 {
    let h = harness();
    let holders = reset_during_the_hash_wait(&h, "192.0.2.79:1", "wrong-password-1").await;
    // The third reservation is released when its 2 s wait for units runs out (the gate holds both
    // units until then).
    until("the waiting job gave up", || reservations(&h) == 2).await;
    let charged = peer_count(&h, "192.0.2.79");
    h.codec.probe.open_gate();
    for t in holders {
        assert_eq!(t.await.unwrap(), StatusCode::OK);
    }
    until("every job ended", || reservations(&h) == 0).await;
    assert_eq!(h.svc.admissions.in_flight(), 0, "slot and key released");
    // #446 r2: ruled edit
    assert_eq!(
        charged, 0,
        "a wait timeout is an uncharged 503, with or without the client"
    );
}
