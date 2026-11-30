//! Adversarial tests for #290, round 3: `resolve` now matches the passed reservation against the
//! stored entry. Each test varies exactly one of the compared fields, so that no single conjunct
//! of the match (nor an `&&` turned `||`) can be dropped unnoticed, and checks that the change kept
//! the late-commit semantics and the overshoot invariant (a) of ADR 0009 5.3.
#![expect(
    clippy::expect_used,
    reason = "adversarial tests: panics are the failure signal"
)]

use std::net::IpAddr;

use wardenlens_core::throttle::{
    Commit, NameKey, PAIR_LIMIT, Peer, RESERVATION_TTL_MS, Scope, Throttle,
};
use wardenlens_core::time::Timestamp;

const T0: i64 = 1_700_000_000_000;

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_unix_millis(ms)
}

fn nk(s: &str) -> NameKey {
    NameKey::from_submitted(s)
}

fn peer(s: &str) -> Peer {
    Peer::new(s.parse::<IpAddr>().expect("test address"))
}

/// Fills the own pair up to its limit with the one held reservation plus `PAIR_LIMIT - 1` more,
/// then checks the next is refused by the pair: the held reservation's pending count survived.
fn own_pending_survives(t: &mut Throttle, name: &NameKey, p: &Peer, now: i64) {
    let more: Vec<_> = (1..PAIR_LIMIT)
        .map(|_| {
            t.try_reserve(ts(now), name, p)
                .expect("below the pair limit")
        })
        .collect();
    let refused = t
        .try_reserve(ts(now), name, p)
        .expect_err("the held reservation still counts");
    assert_eq!(refused.scope, Scope::Pair);
    for r in more {
        assert_eq!(t.release(r, ts(now)), Commit::InTime);
    }
}

/// Same id, same address (so same peer key), other name: only the name differs.
#[test]
fn a_foreign_reservation_differing_only_in_name_is_late_and_removes_nothing() {
    let p = peer("192.0.2.1");
    let (mut a, mut b) = (Throttle::new(), Throttle::new());
    let own = a.try_reserve(ts(T0), &nk("alice"), &p).expect("own");
    let foreign = b.try_reserve(ts(T0), &nk("bob"), &p).expect("foreign");
    assert_eq!(a.release(foreign, ts(T0 + 1)), Commit::Late);
    assert_eq!(a.reservations_in_flight(), 1);
    own_pending_survives(&mut a, &nk("alice"), &p, T0 + 2);
    assert_eq!(a.release(own, ts(T0 + 3)), Commit::InTime);
    assert_eq!(a.reservations_in_flight(), 0);
}

/// Same id, same name, same peer key (one IPv6 /64), other full address: only the address differs.
#[test]
fn a_foreign_reservation_differing_only_in_address_is_late_and_removes_nothing() {
    let (pa, pb) = (peer("2001:db8:1:2::1"), peer("2001:db8:1:2::2"));
    assert_eq!(pa.key(), pb.key(), "one /64, one peer key");
    let n = nk("alice");
    let (mut a, mut b) = (Throttle::new(), Throttle::new());
    let own = a.try_reserve(ts(T0), &n, &pa).expect("own");
    let foreign = b.try_reserve(ts(T0), &n, &pb).expect("foreign");
    assert_eq!(a.commit_failure(foreign, ts(T0 + 1)), Commit::Late);
    assert_eq!(a.reservations_in_flight(), 1);
    assert_eq!(a.release(own, ts(T0 + 2)), Commit::InTime);
}

/// The same with the loopback key: two loopback addresses share the soft key.
#[test]
fn a_foreign_loopback_reservation_differing_only_in_address_is_late() {
    let (pa, pb) = (peer("127.0.0.1"), peer("127.0.0.2"));
    assert_eq!(pa.key(), pb.key());
    let n = nk("alice");
    let (mut a, mut b) = (Throttle::new(), Throttle::new());
    let own = a.try_reserve(ts(T0), &n, &pa).expect("own");
    let foreign = b.try_reserve(ts(T0), &n, &pb).expect("foreign");
    assert_eq!(a.commit_success(foreign, ts(T0 + 1)), Commit::Late);
    assert_eq!(a.reservations_in_flight(), 1);
    assert_eq!(a.release(own, ts(T0 + 2)), Commit::InTime);
}

/// The match must not make an own reservation late: an IPv4-mapped peer canonicalises to the
/// same address, and each of the three resolutions is in time.
#[test]
fn an_own_reservation_is_always_in_time_for_every_resolution() {
    let n = nk("Alice");
    for p in [
        peer("::ffff:192.0.2.9"),
        peer("192.0.2.9"),
        peer("2001:db8::7"),
        peer("::1"),
    ] {
        let mut t = Throttle::new();
        let r = t.try_reserve(ts(T0), &n, &p).expect("r");
        assert_eq!(t.commit_failure(r, ts(T0 + 1)), Commit::InTime, "{p:?}");
        let r = t.try_reserve(ts(T0 + 2), &n, &p).expect("r");
        assert_eq!(t.commit_success(r, ts(T0 + 3)), Commit::InTime, "{p:?}");
        let r = t.try_reserve(ts(T0 + 4), &n, &p).expect("r");
        assert_eq!(
            t.release(r, ts(T0 + 4 + RESERVATION_TTL_MS - 1)),
            Commit::InTime,
            "{p:?} at TTL - 1"
        );
        let r = t.try_reserve(ts(T0 + 10), &n, &p).expect("r");
        assert_eq!(
            t.release(r, ts(T0 + 10 + RESERVATION_TTL_MS)),
            Commit::Late,
            "{p:?} at TTL"
        );
        assert_eq!(t.expired_reservations(), 1);
        assert_eq!(t.reservations_in_flight(), 0);
    }
}

/// Invariant (a) after the change: a late failure is still recorded, exactly once, and a late
/// release records nothing; a foreign late resolution changes no count of the own pair.
#[test]
fn late_commits_still_record_and_foreign_ones_do_not_unpend() {
    let (n, p) = (nk("alice"), peer("198.51.100.4"));
    let mut t = Throttle::new();
    let held: Vec<_> = (0..PAIR_LIMIT)
        .map(|_| t.try_reserve(ts(T0), &n, &p).expect("held"))
        .collect();
    let t1 = T0 + RESERVATION_TTL_MS;
    // All five expired at t1; a foreign reservation for the same keys but another throttle and
    // id 0 would match the stored entry only if it were still live: it is not.
    let mut other = Throttle::new();
    let foreign = other.try_reserve(ts(T0), &n, &p).expect("foreign");
    assert_eq!(t.release(foreign, ts(t1)), Commit::Late);
    assert_eq!(
        t.expired_reservations(),
        u64::try_from(PAIR_LIMIT).expect("small")
    );
    let mut it = held.into_iter();
    // Two late failures: the pair is at 2, so three more are admitted and the sixth is refused.
    for _ in 0..2 {
        assert_eq!(
            t.commit_failure(it.next().expect("r"), ts(t1 + 1)),
            Commit::Late
        );
    }
    for r in it {
        assert_eq!(t.release(r, ts(t1 + 1)), Commit::Late);
    }
    let more: Vec<_> = (0..PAIR_LIMIT - 2)
        .map(|_| t.try_reserve(ts(t1 + 2), &n, &p).expect("below the limit"))
        .collect();
    assert_eq!(
        t.try_reserve(ts(t1 + 2), &n, &p)
            .map(|_| ())
            .map_err(|e| e.scope),
        Err(Scope::Pair)
    );
    drop(more);
}
