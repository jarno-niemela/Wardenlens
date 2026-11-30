//! Unit tests of the throttle policy: every limit and window at its boundary (P5), the named
//! cases of ADR 0009 section 5.3, one test per `Refused` and `Commit` outcome (P6).

#![expect(
    clippy::many_single_char_names,
    clippy::arithmetic_side_effects,
    reason = "short names for a name key, a peer and a throttle keep the table-like cases readable; plain arithmetic builds the instants"
)]

mod model;

use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub(super) const T0: i64 = 1_700_000_000_000;

pub(super) fn ts(ms: i64) -> Timestamp {
    Timestamp::from_unix_millis(ms)
}

pub(super) fn nk(s: &str) -> NameKey {
    NameKey::from_submitted(s)
}

pub(super) fn ip(s: &str) -> Peer {
    Peer::new(s.parse::<IpAddr>().unwrap())
}

/// The `i`th distinct IPv4 peer.
fn v4(i: u32) -> Peer {
    let [_, b, c, d] = i.to_be_bytes();
    Peer::new(IpAddr::V4(Ipv4Addr::new(10, b, c, d)))
}

impl Throttle {
    fn pair_count(&self, now: i64, n: &NameKey, p: &Peer) -> usize {
        self.pair
            .get(&(n.clone(), p.addr()))
            .map_or(0, |c| c.count(now))
    }
    fn username_count(&self, now: i64, n: &NameKey) -> usize {
        self.username.get(n).map_or(0, |c| c.count(now))
    }
    fn ceiling_count(&self, now: i64, n: &NameKey) -> usize {
        self.ceiling.get(n).map_or(0, |c| c.count(now))
    }
    fn peer_count(&self, now: i64, k: PeerKey) -> usize {
        self.peer.get(&k).map_or(0, |c| c.count(now))
    }
    fn global_count(&self, now: i64) -> usize {
        self.global.count(now)
    }
}

/// Reserve and fail one attempt at `now`; panics if refused.
fn fail(t: &mut Throttle, now: i64, n: &NameKey, p: &Peer) {
    let r = t.try_reserve(ts(now), n, p).expect("admitted");
    assert_eq!(t.commit_failure(r, ts(now)), Commit::InTime);
}

// ---- keys -----------------------------------------------------------------------------------

#[test]
fn name_key_lowercases_ascii_and_truncates_at_a_character_boundary() {
    assert_eq!(nk("AlIcE").as_str(), "alice");
    assert_eq!(nk("").as_str(), "");
    // Only ASCII is lowered: a non-ASCII capital stays (the name will not parse anyway).
    assert_eq!(nk("\u{c9}A").as_str(), "\u{c9}a");
    let exactly = "a".repeat(MAX_NAME_KEY_BYTES);
    assert_eq!(nk(&exactly).as_str(), exactly);
    assert_eq!(nk(&"a".repeat(MAX_NAME_KEY_BYTES + 1)).as_str(), exactly);
    assert_eq!(nk(&"A".repeat(1000)).as_str(), exactly);
    // A 2-byte character that straddles byte 64 is dropped whole.
    let straddle = format!("{}\u{e9}", "a".repeat(MAX_NAME_KEY_BYTES - 1));
    assert_eq!(nk(&straddle).as_str(), "a".repeat(MAX_NAME_KEY_BYTES - 1));
    let fits = format!("{}\u{e9}", "a".repeat(MAX_NAME_KEY_BYTES - 2));
    assert_eq!(nk(&fits).as_str(), fits);
    // Two names that differ only after byte 64 share one key.
    assert_eq!(nk(&format!("{exactly}x")), nk(&format!("{exactly}y")));
}

#[test]
fn name_key_debug_never_shows_the_text() {
    let shown = format!("{:?}", nk("hunter2-typed-as-a-name"));
    assert!(!shown.contains("hunter2"), "{shown}");
    assert!(shown.contains("23"), "{shown}");
}

#[test]
fn peer_keys_table() {
    use PeerKey as K;
    let cases: &[(&str, PeerKey)] = &[
        ("127.0.0.1", K::Loopback),
        ("127.255.0.9", K::Loopback),
        ("::1", K::Loopback),
        ("::ffff:127.0.0.1", K::Loopback),
        ("192.0.2.1", K::V4([192, 0, 2, 1])),
        ("::ffff:192.0.2.1", K::V4([192, 0, 2, 1])),
        ("100.64.0.1", K::V4([100, 64, 0, 1])),
        (
            "2001:db8:1:2:3:4:5:6",
            K::V6Net([0x20, 0x01, 0x0d, 0xb8, 0, 1, 0, 2]),
        ),
        (
            "2001:db8:1:2:ffff:ffff:ffff:ffff",
            K::V6Net([0x20, 0x01, 0x0d, 0xb8, 0, 1, 0, 2]),
        ),
        (
            "2001:db8:1:3::1",
            K::V6Net([0x20, 0x01, 0x0d, 0xb8, 0, 1, 0, 3]),
        ),
        ("fe80::1", K::V6Net([0xfe, 0x80, 0, 0, 0, 0, 0, 0])),
        (
            "fd7a:115c:a1e0::1",
            K::V6Full([
                0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1,
            ]),
        ),
        (
            "fd7a:115c:a1e0:ab12::9",
            K::V6Full([
                0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0, 0xab, 0x12, 0, 0, 0, 0, 0, 0, 0, 9,
            ]),
        ),
        // One bit off the prefix is an ordinary /64.
        (
            "fd7a:115c:a1e1::1",
            K::V6Net([0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe1, 0, 0]),
        ),
        (
            "fd7a:115c:a1df::1",
            K::V6Net([0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xdf, 0, 0]),
        ),
        (
            "fd7b:115c:a1e0::1",
            K::V6Net([0xfd, 0x7b, 0x11, 0x5c, 0xa1, 0xe0, 0, 0]),
        ),
    ];
    for (s, want) in cases {
        assert_eq!(ip(s).key(), *want, "{s}");
    }
}

#[test]
fn peer_address_is_canonical_and_full() {
    assert_eq!(
        ip("::ffff:192.0.2.1").addr(),
        "192.0.2.1".parse::<IpAddr>().unwrap()
    );
    assert_eq!(ip("::ffff:192.0.2.1"), ip("192.0.2.1"));
    // The pair keeps the full address although the peer key is the /64.
    assert_ne!(ip("2001:db8:1:2::1").addr(), ip("2001:db8:1:2::2").addr());
    assert_eq!(ip("2001:db8:1:2::1").key(), ip("2001:db8:1:2::2").key());
}

// ---- pair scope (hard 5) --------------------------------------------------------------------

#[test]
fn pair_is_hard_at_five_and_boundary_is_exact() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    for i in 0..4 {
        fail(&mut t, T0 + i, &n, &p);
    }
    // 4 failures: a 5th attempt is admitted.
    let r = t.try_reserve(ts(T0 + 10), &n, &p).expect("fifth admitted");
    t.commit_failure(r, ts(T0 + 10));
    // 5 failures: the 6th is refused.
    let e = t.try_reserve(ts(T0 + 11), &n, &p).unwrap_err();
    assert_eq!(e.scope, Scope::Pair);
    // The oldest failure (T0) leaves at exactly T0 + WINDOW: refused one ms before, admitted at it.
    assert_eq!(
        t.assess(T0 + WINDOW_MS - 1, &n, &p).unwrap_err().scope,
        Scope::Pair
    );
    assert_eq!(t.assess(T0 + WINDOW_MS, &n, &p), Ok(()));
    // A different peer or a different name is a different pair.
    assert_eq!(t.assess(T0 + 11, &n, &ip("192.0.2.11")), Ok(()));
    assert_eq!(t.assess(T0 + 11, &nk("bob"), &p), Ok(()));
}

#[test]
fn pair_refusal_retry_after_is_when_the_oldest_failure_leaves() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    for i in 0..5 {
        fail(&mut t, T0 + i * 1000, &n, &p);
    }
    // Oldest at T0 leaves at T0 + 900 s. Asked at T0 + 5 s: 895 s.
    let e = t.try_reserve(ts(T0 + 5000), &n, &p).unwrap_err();
    assert_eq!(
        e,
        Refused {
            scope: Scope::Pair,
            retry_after_secs: 895
        }
    );
    // Rounds up: 1 ms into the next second still says the next whole second.
    let e = t.try_reserve(ts(T0 + 5001), &n, &p).unwrap_err();
    assert_eq!(e.retry_after_secs, 895);
    // One ms before it leaves: the minimum, 1 s.
    let e = t.try_reserve(ts(T0 + WINDOW_MS - 1), &n, &p).unwrap_err();
    assert_eq!(e.retry_after_secs, MIN_RETRY_AFTER_SECS);
}

#[test]
fn retry_after_is_clamped_to_900_s() {
    // A clock that stepped back makes failures look newer than now: never above 900 s.
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    for _ in 0..5 {
        fail(&mut t, T0 + 10 * WINDOW_MS, &n, &p);
    }
    let e = t.try_reserve(ts(T0), &n, &p).unwrap_err();
    assert_eq!(e.retry_after_secs, MAX_RETRY_AFTER_SECS);
}

#[test]
fn pending_attempts_count_toward_the_limit_and_say_five_seconds() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    let held: Vec<Reservation> = (0..5)
        .map(|i| t.try_reserve(ts(T0 + i), &n, &p).expect("admitted"))
        .collect();
    let e = t.try_reserve(ts(T0 + 6), &n, &p).unwrap_err();
    assert_eq!(
        e,
        Refused {
            scope: Scope::Pair,
            retry_after_secs: PENDING_RETRY_AFTER_SECS
        }
    );
    // Mixed: 3 failures + 2 pending also refuses.
    let mut t = Throttle::new();
    for i in 0..3 {
        fail(&mut t, T0 + i, &n, &p);
    }
    let a = t.try_reserve(ts(T0 + 10), &n, &p).unwrap();
    let b = t.try_reserve(ts(T0 + 11), &n, &p).unwrap();
    let e = t.try_reserve(ts(T0 + 12), &n, &p).unwrap_err();
    assert_eq!(e.scope, Scope::Pair);
    // Mixed retry: the pending ones do not age, so 1 failure leaving brings the count to 4.
    assert_eq!(e.retry_after_secs, 900); // oldest failure at T0 leaves at T0 + 900 s; asked at T0 + 12 ms.
    t.release(a, ts(T0 + 13));
    t.release(b, ts(T0 + 13));
    drop(held);
}

#[test]
fn release_removes_the_pending_count_and_records_no_failure() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    let r = t.try_reserve(ts(T0), &n, &p).unwrap();
    assert_eq!(t.pair_count(T0, &n, &p), 1);
    assert_eq!(t.peer_count(T0, p.key()), 1);
    assert_eq!(t.global_count(T0), 1);
    assert_eq!(t.release(r, ts(T0 + 1)), Commit::InTime);
    for c in [
        t.pair_count(T0 + 1, &n, &p),
        t.username_count(T0 + 1, &n),
        t.ceiling_count(T0 + 1, &n),
        t.peer_count(T0 + 1, p.key()),
        t.global_count(T0 + 1),
        t.reservations_in_flight(),
    ] {
        assert_eq!(c, 0);
    }
    assert!(
        t.pair.is_empty() && t.username.is_empty() && t.ceiling.is_empty() && t.peer.is_empty()
    );
}

#[test]
fn commit_failure_counts_in_every_scope_and_removes_the_pending() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    fail(&mut t, T0, &n, &p);
    assert_eq!(t.pair_count(T0, &n, &p), 1);
    assert_eq!(t.username_count(T0, &n), 1);
    assert_eq!(t.ceiling_count(T0, &n), 1);
    assert_eq!(t.peer_count(T0, p.key()), 1);
    assert_eq!(t.global_count(T0), 1);
    assert_eq!(t.reservations_in_flight(), 0);
}

// ---- commit_success -------------------------------------------------------------------------

#[test]
fn commit_success_clears_the_pair_and_the_username_soft_counter() {
    let (n, p, q) = (nk("alice"), ip("192.0.2.10"), ip("192.0.2.11"));
    let mut t = Throttle::new();
    fail(&mut t, T0, &n, &p);
    fail(&mut t, T0 + 1, &n, &p);
    fail(&mut t, T0 + 2, &n, &q);
    let r = t.try_reserve(ts(T0 + 3), &n, &p).unwrap();
    assert_eq!(t.commit_success(r, ts(T0 + 4)), Commit::InTime);
    let now = T0 + 4;
    assert_eq!(t.pair_count(now, &n, &p), 0, "pair cleared");
    assert_eq!(
        t.username_count(now, &n),
        0,
        "username soft cleared (every address's failures)"
    );
    assert_eq!(
        t.pair_count(now, &n, &q),
        1,
        "another address's pair is a different key"
    );
}

#[test]
fn commit_success_leaves_the_ceiling_peer_and_global_counts() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    fail(&mut t, T0, &n, &p);
    fail(&mut t, T0 + 1, &n, &p);
    let r = t.try_reserve(ts(T0 + 2), &n, &p).unwrap();
    t.commit_success(r, ts(T0 + 3));
    let now = T0 + 3;
    assert_eq!(
        t.ceiling_count(now, &n),
        2,
        "commit_success does not reduce the hard ceiling count"
    );
    assert_eq!(t.peer_count(now, p.key()), 2);
    assert_eq!(t.global_count(now), 2);
}

#[test]
fn commit_success_clears_only_its_own_pair_not_other_pairs_of_the_name() {
    let (n, p, q) = (nk("alice"), ip("192.0.2.10"), ip("192.0.2.11"));
    let mut t = Throttle::new();
    fail(&mut t, T0, &n, &q);
    let r = t.try_reserve(ts(T0 + 1), &n, &p).unwrap();
    t.commit_success(r, ts(T0 + 2));
    assert_eq!(t.pair_count(T0 + 2, &n, &q), 1);
    assert_eq!(t.username_count(T0 + 2, &n), 0);
}

#[test]
fn commit_success_keeps_other_attempts_pending() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    let a = t.try_reserve(ts(T0), &n, &p).unwrap();
    let b = t.try_reserve(ts(T0 + 1), &n, &p).unwrap();
    t.commit_success(a, ts(T0 + 2));
    assert_eq!(t.pair_count(T0 + 2, &n, &p), 1, "b is still pending");
    t.release(b, ts(T0 + 3));
    assert_eq!(t.pair_count(T0 + 3, &n, &p), 0);
}

// ---- username-wide: soft 20, hard ceiling 100 -----------------------------------------------

/// `count` failures for `n`, one per distinct peer, starting at peer index `from`.
fn spread_failures(t: &mut Throttle, n: &NameKey, from: u32, count: u32, at: i64) {
    for i in from..from + count {
        fail(t, at, n, &v4(i));
    }
}

#[test]
fn username_soft_refuses_only_a_dirty_pair_at_exactly_twenty() {
    let n = nk("alice");
    for (failures, refuses) in [(19u32, false), (20, true), (21, true)] {
        let mut t = Throttle::new();
        spread_failures(&mut t, &n, 0, failures, T0);
        // Peer 0's pair is dirty; peer 1000's pair is clean.
        let dirty = t.assess(T0 + 1, &n, &v4(0));
        let clean = t.assess(T0 + 1, &n, &v4(1000));
        assert_eq!(
            clean,
            Ok(()),
            "a clean pair is still verified at {failures}"
        );
        if refuses {
            assert_eq!(dirty.unwrap_err().scope, Scope::Username, "{failures}");
        } else {
            assert_eq!(dirty, Ok(()), "{failures}");
        }
    }
}

#[test]
fn username_soft_retry_after_is_the_minimum_of_two_clocks() {
    let n = nk("alice");
    let mut t = Throttle::new();
    // 20 failures for alice, the oldest at T0, the rest later; peer 0 failed at T0 + 800 s only.
    spread_failures(&mut t, &n, 1, 19, T0); // peers 1..=19 at T0
    fail(&mut t, T0 + 800_000, &n, &v4(0));
    let now = T0 + 801_000;
    // The scope (20 failures) drops below 20 when the oldest (T0) leaves: at T0 + 900 s = 99 s from now.
    // The pair of peer 0 turns clean at its newest failure (T0 + 800 s) + 900 s = 899 s from now.
    let e = t.assess(now, &n, &v4(0)).unwrap_err();
    assert_eq!(
        e,
        Refused {
            scope: Scope::Username,
            retry_after_secs: 99
        }
    );
    // And the other way round: the pair's own failure is the oldest, the scope would take longer.
    let mut t = Throttle::new();
    fail(&mut t, T0, &n, &v4(0)); // peer 0's pair, oldest
    spread_failures(&mut t, &n, 1, 19, T0 + 500_000);
    let now = T0 + 501_000;
    // scope drops when T0 leaves (the oldest, the pair's) at T0+900 s = 399 s away; pair clean also at 399 s.
    let e = t.assess(now, &n, &v4(0)).unwrap_err();
    assert_eq!(e.retry_after_secs, 399);
    // A pair whose newest failure is late but the scope's oldest is early: min is the scope.
    let mut t = Throttle::new();
    spread_failures(&mut t, &n, 1, 19, T0);
    fail(&mut t, T0 + 100_000, &n, &v4(0));
    fail_ignoring_limits(&mut t, T0 + 400_000, &n, &v4(0)); // pair newest at +400 s
    let e = t.assess(T0 + 401_000, &n, &v4(0)).unwrap_err();
    // 21 failures now: need 2 to leave (T0, T0) -> 499 s; pair clean in 899 s; min 499.
    assert_eq!(e.retry_after_secs, 499);
}

#[test]
fn username_ceiling_at_one_hundred_refuses_every_pair() {
    let n = nk("alice");
    let mut t = Throttle::new();
    spread_failures(&mut t, &n, 0, 99, T0);
    assert_eq!(
        t.assess(T0 + 1, &n, &v4(5000)),
        Ok(()),
        "99: a fresh pair is still verified"
    );
    spread_failures(&mut t, &n, 99, 1, T0);
    for peer in [v4(0), v4(5000), ip("2001:db8::1"), ip("127.0.0.1")] {
        let e = t.assess(T0 + 1, &n, &peer).unwrap_err();
        assert_eq!(e.scope, Scope::UsernameCeiling, "{peer:?}");
        assert_eq!(e.retry_after_secs, 900, "the oldest failures were at T0");
    }
    // Another name is unaffected.
    assert_eq!(t.assess(T0 + 1, &nk("bob"), &v4(5000)), Ok(()));
    // The ceiling's own window edge, exactly.
    assert!(t.assess(T0 + WINDOW_MS - 1, &n, &v4(5000)).is_err());
    assert_eq!(t.assess(T0 + WINDOW_MS, &n, &v4(5000)), Ok(()));
}

#[test]
fn a_success_does_not_reduce_the_ceiling_so_it_still_locks_at_one_hundred() {
    let n = nk("alice");
    let mut t = Throttle::new();
    spread_failures(&mut t, &n, 0, 99, T0);
    let r = t.try_reserve(ts(T0 + 1), &n, &v4(7000)).unwrap();
    t.commit_success(r, ts(T0 + 2));
    assert_eq!(t.ceiling_count(T0 + 2, &n), 99);
    assert_eq!(
        t.username_count(T0 + 2, &n),
        0,
        "the soft counter was cleared"
    );
    spread_failures(&mut t, &n, 99, 1, T0 + 3);
    assert_eq!(
        t.assess(T0 + 4, &n, &v4(9000)).unwrap_err().scope,
        Scope::UsernameCeiling
    );
}

// ---- peer scope -----------------------------------------------------------------------------

#[test]
fn peer_is_hard_at_twenty_and_a_different_address_has_its_own_bucket() {
    let p = ip("192.0.2.10");
    let mut t = Throttle::new();
    for i in 0..19 {
        fail(&mut t, T0, &nk(&format!("user{i}")), &p);
    }
    assert_eq!(t.assess(T0 + 1, &nk("fresh"), &p), Ok(()), "19: admitted");
    fail(&mut t, T0, &nk("user19"), &p);
    let e = t.assess(T0 + 1, &nk("fresh"), &p).unwrap_err();
    assert_eq!(e.scope, Scope::Peer, "20: even a fresh pair is refused");
    assert_eq!(e.retry_after_secs, 900);
    assert_eq!(
        t.assess(T0 + 1, &nk("fresh"), &ip("192.0.2.11")),
        Ok(()),
        "two IPv4 addresses have separate buckets"
    );
    assert!(t.assess(T0 + WINDOW_MS - 1, &nk("fresh"), &p).is_err());
    assert_eq!(t.assess(T0 + WINDOW_MS, &nk("fresh"), &p), Ok(()));
}

#[test]
fn a_global_unicast_ipv6_peer_shares_its_slash_64_and_rotation_is_bounded_at_twenty() {
    let mut t = Throttle::new();
    for i in 0..20u32 {
        // Twenty different hosts of one /64 (so twenty different pairs), one failure each.
        let p = ip(&format!("2001:db8:1:2::{:x}", i + 1));
        fail(&mut t, T0, &nk("alice"), &p);
    }
    let same_net = ip("2001:db8:1:2:aaaa::1");
    assert_eq!(
        t.assess(T0 + 1, &nk("bob"), &same_net).unwrap_err().scope,
        Scope::Peer
    );
    assert_eq!(
        t.assess(T0 + 1, &nk("bob"), &ip("2001:db8:1:3::1")),
        Ok(()),
        "another /64"
    );
    assert_eq!(t.peer_count(T0 + 1, same_net.key()), 20);
}

#[test]
fn tailnet_peers_never_share_a_bucket_while_other_addresses_of_one_slash_64_do() {
    let mut t = Throttle::new();
    // Two tailnet peers in the same /64 of the prefix: separate keys, 20 failures of one leave the other free.
    for i in 0..20 {
        fail(&mut t, T0, &nk(&format!("u{i}")), &ip("fd7a:115c:a1e0::1"));
    }
    assert_eq!(
        t.assess(T0 + 1, &nk("x"), &ip("fd7a:115c:a1e0::1"))
            .unwrap_err()
            .scope,
        Scope::Peer
    );
    assert_eq!(t.assess(T0 + 1, &nk("x"), &ip("fd7a:115c:a1e0::2")), Ok(()));
    // Outside the prefix the same /64 is one bucket.
    let mut t = Throttle::new();
    for i in 0..20 {
        fail(&mut t, T0, &nk(&format!("u{i}")), &ip("fd7a:115c:a1e1::1"));
    }
    assert_eq!(
        t.assess(T0 + 1, &nk("x"), &ip("fd7a:115c:a1e1::2"))
            .unwrap_err()
            .scope,
        Scope::Peer
    );
}

#[test]
fn loopback_over_twenty_with_a_fresh_pair_is_still_verified() {
    let lo = ip("127.0.0.1");
    let mut t = Throttle::new();
    for i in 0..20 {
        fail(&mut t, T0, &nk(&format!("user{i}")), &lo);
    }
    assert_eq!(t.peer_count(T0 + 1, PeerKey::Loopback), 20);
    assert_eq!(
        t.assess(T0 + 1, &nk("fresh"), &lo),
        Ok(()),
        "soft: a clean pair passes"
    );
    assert_eq!(
        t.assess(T0 + 1, &nk("fresh"), &ip("::ffff:127.0.0.1")),
        Ok(())
    );
    // A dirty pair (user0 from loopback has a failure) is refused.
    let e = t.assess(T0 + 1, &nk("user0"), &lo).unwrap_err();
    assert_eq!(e.scope, Scope::Peer);
    // The soft retry is the minimum of the peer scope dropping and the pair cleaning: both at T0 + 900 s.
    assert_eq!(e.retry_after_secs, 900);
    // Nor does a peek ever refuse the loopback key.
    assert_eq!(t.peek_peer(ts(T0 + 1), PeerKey::Loopback), Ok(()));
}

#[test]
fn twenty_failures_behind_a_collapsed_loopback_peer_let_a_clean_pair_through() {
    // The tailscale-serve shape: every client is the loopback key; each (name, 127.0.0.1) pair is separate.
    let mut t = Throttle::new();
    for i in 0..25 {
        fail(&mut t, T0, &nk(&format!("u{i}")), &ip("::1"));
    }
    assert_eq!(t.assess(T0 + 1, &nk("newcomer"), &ip("127.0.0.1")), Ok(()));
    let r = t.try_reserve(ts(T0 + 1), &nk("newcomer"), &ip("127.0.0.1"));
    assert!(r.is_ok());
}

// ---- global soft ----------------------------------------------------------------------------

#[test]
fn global_soft_at_sixty_refuses_only_a_dirty_pair() {
    for (failures, refuses) in [(59u32, false), (60, true)] {
        let mut t = Throttle::new();
        for i in 0..failures {
            fail(&mut t, T0, &nk(&format!("u{i}")), &v4(i));
        }
        assert_eq!(
            t.assess(T0 + 1, &nk("fresh"), &v4(9000)),
            Ok(()),
            "clean pair at {failures}"
        );
        let dirty = t.assess(T0 + 1, &nk("u0"), &v4(0));
        if refuses {
            let e = dirty.unwrap_err();
            assert_eq!(e.scope, Scope::Global);
            assert_eq!(e.retry_after_secs, 900);
        } else {
            assert_eq!(dirty, Ok(()));
        }
    }
}

// ---- refusal combinations -------------------------------------------------------------------

#[test]
fn several_refusing_scopes_report_the_longest_wait() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    // The pair fills early (5 failures at T0..T0+4); the peer's bucket holds those 5, 15 more at
    // T0 + 600 s and one at T0 + 700 s: 21, so TWO must leave for the peer, one for the pair.
    for i in 0..5 {
        fail(&mut t, T0 + i, &n, &p);
    }
    for i in 0..15 {
        fail(&mut t, T0 + 600_000, &nk(&format!("o{i}")), &p);
    }
    let now = T0 + 701_000;
    fail_ignoring_limits(&mut t, T0 + 700_000, &nk("zz"), &p);
    // Pair: its oldest (T0) leaves in 199 s. Peer: its second oldest (T0 + 1) leaves in 199.001 s,
    // which rounds up to 200 s: the longer wait wins, since a retry needs both to have cleared.
    let e = t.assess(now, &n, &p).unwrap_err();
    assert_eq!(
        e,
        Refused {
            scope: Scope::Peer,
            retry_after_secs: 200
        }
    );
    // With only the pair full (peer under its limit) the pair's own 199 s is reported.
    let mut t = Throttle::new();
    for i in 0..5 {
        fail(&mut t, T0 + i, &n, &p);
    }
    let e = t.assess(now, &n, &p).unwrap_err();
    assert_eq!(
        e,
        Refused {
            scope: Scope::Pair,
            retry_after_secs: 199
        }
    );
}

/// Records a failure without the admission check (the unverified-login charge and late commits do).
fn fail_ignoring_limits(t: &mut Throttle, now: i64, n: &NameKey, p: &Peer) {
    // A reservation made on a fresh throttle clone is not possible; push the failure into every scope directly.
    slot(&mut t.pair, &(n.clone(), p.addr())).push_failure(now, PAIR_LIMIT);
    slot(&mut t.username, n).push_failure(now, USERNAME_SOFT_LIMIT);
    slot(&mut t.ceiling, n).push_failure(now, USERNAME_CEILING);
    slot(&mut t.peer, &p.key()).push_failure(now, PEER_LIMIT);
    t.global.push_failure(now, GLOBAL_SOFT_LIMIT);
}

#[test]
fn refusal_display_and_error() {
    let e = Refused {
        scope: Scope::Pair,
        retry_after_secs: 12,
    };
    assert!(e.to_string().contains("12 s"));
    let _: &dyn std::error::Error = &e;
}

// ---- reservation expiry and late commits ----------------------------------------------------

#[test]
fn a_reservation_expires_at_exactly_thirty_seconds() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    for (dt, in_flight) in [
        (RESERVATION_TTL_MS - 1, 1usize),
        (RESERVATION_TTL_MS, 0),
        (RESERVATION_TTL_MS + 1, 0),
    ] {
        let mut t = Throttle::new();
        let _leaked = t.try_reserve(ts(T0), &n, &p).unwrap();
        // Any call drives the expiry; a peek does not mutate, so use a record on another key.
        t.record_peer_failure(ts(T0 + dt), PeerKey::V4([1, 2, 3, 4]));
        assert_eq!(t.reservations_in_flight(), in_flight, "dt {dt}");
        assert_eq!(t.pair_count(T0 + dt, &n, &p), in_flight, "dt {dt}");
        assert_eq!(
            t.expired_reservations(),
            u64::from(in_flight == 0),
            "dt {dt}"
        );
    }
}

#[test]
fn a_late_commit_failure_still_records_and_reports_late() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    let r = t.try_reserve(ts(T0), &n, &p).unwrap();
    // 30 s later the commit arrives: the expiry ran first, so it is Late, and still counted.
    assert_eq!(
        t.commit_failure(r, ts(T0 + RESERVATION_TTL_MS)),
        Commit::Late
    );
    assert_eq!(t.pair_count(T0 + RESERVATION_TTL_MS, &n, &p), 1);
    assert_eq!(t.peer_count(T0 + RESERVATION_TTL_MS, p.key()), 1);
    assert_eq!(t.expired_reservations(), 1);
    // One ms earlier it would have been in time.
    let mut t = Throttle::new();
    let r = t.try_reserve(ts(T0), &n, &p).unwrap();
    assert_eq!(
        t.commit_failure(r, ts(T0 + RESERVATION_TTL_MS - 1)),
        Commit::InTime
    );
    assert_eq!(t.expired_reservations(), 0);
}

#[test]
fn late_release_and_late_success_are_reported_and_harmless() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    fail(&mut t, T0, &n, &p);
    let r = t.try_reserve(ts(T0 + 1), &n, &p).unwrap();
    assert_eq!(t.release(r, ts(T0 + 1 + RESERVATION_TTL_MS)), Commit::Late);
    assert_eq!(
        t.pair_count(T0 + 1 + RESERVATION_TTL_MS, &n, &p),
        1,
        "the earlier failure stays; pending is not double-removed"
    );
    let r = t
        .try_reserve(ts(T0 + 2 + RESERVATION_TTL_MS), &n, &p)
        .unwrap();
    assert_eq!(
        t.commit_success(r, ts(T0 + 3 + 2 * RESERVATION_TTL_MS)),
        Commit::Late
    );
    assert_eq!(
        t.pair_count(T0 + 3 + 2 * RESERVATION_TTL_MS, &n, &p),
        0,
        "a late success still clears"
    );
}

/// ADR 0009 5.3 invariant (a): the overshoot of a hard scope equals exactly the number of
/// reservations that expired and were then committed.
#[test]
fn overshoot_equals_the_number_of_expired_then_committed_reservations() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    for late in 0..=5usize {
        let mut t = Throttle::new();
        let first: Vec<Reservation> = (0..PAIR_LIMIT)
            .map(|i| {
                t.try_reserve(ts(T0 + i64::try_from(i).unwrap()), &n, &p)
                    .unwrap()
            })
            .collect();
        let t1 = T0 + RESERVATION_TTL_MS + 100;
        // The first five expired; five new ones are admitted (pending was removed).
        let second: Vec<Reservation> = (0..PAIR_LIMIT)
            .map(|_| t.try_reserve(ts(t1), &n, &p).unwrap())
            .collect();
        assert_eq!(t.pair_count(t1, &n, &p), PAIR_LIMIT);
        let mut committed_late = 0;
        for (i, r) in first.into_iter().enumerate() {
            if i < late {
                assert_eq!(t.commit_failure(r, ts(t1 + 1)), Commit::Late);
                committed_late += 1;
            } else {
                assert_eq!(t.release(r, ts(t1 + 1)), Commit::Late);
            }
        }
        assert_eq!(t.pair_count(t1 + 1, &n, &p), PAIR_LIMIT + committed_late);
        drop(second);
    }
}

#[test]
fn a_reservation_never_expires_while_the_clock_steps_backwards() {
    let (n, p) = (nk("alice"), ip("192.0.2.10"));
    let mut t = Throttle::new();
    let _r = t.try_reserve(ts(T0), &n, &p).unwrap();
    t.record_peer_failure(ts(T0 - 10 * RESERVATION_TTL_MS), PeerKey::V4([1, 2, 3, 4]));
    assert_eq!(t.reservations_in_flight(), 1);
}

// ---- record_peer_failure and the peek -------------------------------------------------------

#[test]
fn record_peer_failure_adds_to_the_peer_scope_and_no_other() {
    for p in [ip("192.0.2.10"), ip("127.0.0.1"), ip("2001:db8::1")] {
        let n = nk("alice");
        let mut t = Throttle::new();
        t.record_peer_failure(ts(T0), p.key());
        assert_eq!(t.peer_count(T0, p.key()), 1, "{p:?}");
        assert_eq!(t.pair_count(T0, &n, &p), 0);
        assert_eq!(t.username_count(T0, &n), 0);
        assert_eq!(t.ceiling_count(T0, &n), 0);
        assert_eq!(t.global_count(T0), 0);
        assert!(t.pair.is_empty() && t.username.is_empty() && t.ceiling.is_empty());
    }
}

#[test]
fn twenty_peer_charges_fill_a_peer_key_and_the_peek_bites_at_exactly_twenty() {
    let p = ip("192.0.2.10");
    let mut t = Throttle::new();
    for i in 0..19 {
        t.record_peer_failure(ts(T0 + i), p.key());
    }
    assert_eq!(
        t.peek_peer(ts(T0 + 100), p.key()),
        Ok(()),
        "19 charges: admitted"
    );
    t.record_peer_failure(ts(T0 + 19), p.key());
    let e = t.peek_peer(ts(T0 + 100), p.key()).unwrap_err();
    // The oldest (T0) leaves at T0 + 900 s; asked at T0 + 100 ms: 900 s (rounded up).
    assert_eq!(
        e,
        Refused {
            scope: Scope::Peer,
            retry_after_secs: 900
        }
    );
    // Window edge for the peek: the oldest failure ages out at exactly T0 + WINDOW.
    assert!(t.peek_peer(ts(T0 + WINDOW_MS - 1), p.key()).is_err());
    assert_eq!(t.peek_peer(ts(T0 + WINDOW_MS), p.key()), Ok(()));
    // Another key is free, the peek reserved nothing and changed nothing.
    assert_eq!(t.peek_peer(ts(T0 + 100), PeerKey::V4([9, 9, 9, 9])), Ok(()));
    assert_eq!(t.reservations_in_flight(), 0);
    assert_eq!(t.peer_count(T0 + 100, p.key()), 20);
}

#[test]
fn the_peek_counts_pending_like_the_scope_and_never_refuses_loopback() {
    let p = ip("192.0.2.10");
    let mut t = Throttle::new();
    let held: Vec<Reservation> = (0..20)
        .map(|i| t.try_reserve(ts(T0), &nk(&format!("u{i}")), &p).unwrap())
        .collect();
    let e = t.peek_peer(ts(T0 + 1), p.key()).unwrap_err();
    assert_eq!(e.retry_after_secs, PENDING_RETRY_AFTER_SECS);
    drop(held);
    let lo = ip("127.0.0.1");
    for i in 0..30 {
        t.record_peer_failure(ts(T0), lo.key());
        assert_eq!(t.peek_peer(ts(T0), lo.key()), Ok(()), "{i}");
    }
}

// ---- clear on a user-row change -------------------------------------------------------------

#[test]
fn clear_name_removes_failures_of_pair_username_and_ceiling_and_keeps_pending() {
    let (n, p, q) = (nk("alice"), ip("192.0.2.10"), ip("192.0.2.11"));
    let other = nk("bob");
    let mut t = Throttle::new();
    for i in 0..5 {
        fail(&mut t, T0 + i, &n, &p);
    }
    fail(&mut t, T0 + 10, &n, &q);
    fail(&mut t, T0 + 11, &other, &p);
    let pending = t.try_reserve(ts(T0 + 20), &n, &q).unwrap();
    t.clear_name(ts(T0 + 30), &n);
    let now = T0 + 30;
    assert_eq!(t.pair_count(now, &n, &p), 0);
    assert_eq!(t.pair_count(now, &n, &q), 1, "pending kept");
    assert_eq!(t.username_count(now, &n), 1);
    assert_eq!(t.ceiling_count(now, &n), 1);
    // Another name, and the peer and global scopes, are untouched.
    assert_eq!(t.pair_count(now, &other, &p), 1);
    assert_eq!(t.ceiling_count(now, &other), 1);
    assert_eq!(t.peer_count(now, p.key()), 6);
    assert_eq!(t.global_count(now), 7 + 1);
    // The kept pending still resolves normally.
    assert_eq!(t.commit_failure(pending, ts(now + 1)), Commit::InTime);
    assert_eq!(t.pair_count(now + 1, &n, &q), 1);
}

#[test]
fn clear_name_recovers_a_locked_name_at_the_ceiling() {
    let n = nk("alice");
    let mut t = Throttle::new();
    spread_failures(&mut t, &n, 0, 100, T0);
    assert_eq!(
        t.assess(T0 + 1, &n, &v4(5000)).unwrap_err().scope,
        Scope::UsernameCeiling
    );
    t.clear_name(ts(T0 + 2), &n);
    assert_eq!(t.assess(T0 + 3, &n, &v4(5000)), Ok(()));
    assert!(
        t.try_reserve(ts(T0 + 3), &n, &v4(0)).is_ok(),
        "the pair of peer 0 was cleared too"
    );
}

#[test]
fn clear_name_on_an_unknown_name_is_a_no_op() {
    let mut t = Throttle::new();
    fail(&mut t, T0, &nk("alice"), &ip("192.0.2.10"));
    t.clear_name(ts(T0 + 1), &nk("nobody"));
    assert_eq!(t.global_count(T0 + 1), 1);
}

// ---- bounds ---------------------------------------------------------------------------------

#[test]
fn reservations_are_capped_and_the_refusal_is_a_five_second_capacity_answer() {
    let mut t = Throttle::new();
    let mut held = Vec::new();
    for i in 0..u32::try_from(MAX_RESERVATIONS).unwrap() {
        held.push(
            t.try_reserve(ts(T0), &nk(&format!("u{i}")), &v4(i))
                .unwrap(),
        );
    }
    let e = t
        .try_reserve(ts(T0), &nk("one-more"), &v4(9999))
        .unwrap_err();
    assert_eq!(
        e,
        Refused {
            scope: Scope::Capacity,
            retry_after_secs: PENDING_RETRY_AFTER_SECS
        }
    );
    let first = held.remove(0);
    t.release(first, ts(T0));
    assert!(t.try_reserve(ts(T0), &nk("one-more"), &v4(9999)).is_ok());
}

/// 4096 keys per map; the 4097th evicts the key with nothing pending whose newest failure is
/// oldest, and a key with an attempt in flight is never the victim (a pending-only key has no
/// failure at all, so it would otherwise be the first victim).
#[test]
fn a_full_map_evicts_the_oldest_key_with_nothing_pending() {
    let mut t = Throttle::new();
    let keys = u32::try_from(MAX_KEYS).unwrap();
    let held = t.try_reserve(ts(T0), &nk("held"), &v4(5000)).unwrap();
    for i in 0..keys - 1 {
        fail(&mut t, T0 + i64::from(i), &nk(&format!("u{i}")), &v4(i));
    }
    assert_eq!(t.pair.len(), MAX_KEYS);
    assert_eq!(t.peer.len(), MAX_KEYS);
    assert_eq!(t.username.len(), MAX_KEYS);
    assert_eq!(t.ceiling.len(), MAX_KEYS);
    let now = T0 + i64::from(keys) + 10;
    fail(&mut t, now, &nk("new"), &v4(keys + 1));
    assert_eq!(t.pair.len(), MAX_KEYS);
    assert_eq!(t.peer.len(), MAX_KEYS);
    assert_eq!(t.username.len(), MAX_KEYS);
    assert_eq!(t.ceiling.len(), MAX_KEYS);
    assert_eq!(
        t.pair_count(now, &nk("held"), &v4(5000)),
        1,
        "the key with an attempt in flight is kept"
    );
    assert_eq!(
        t.pair_count(now, &nk("u0"), &v4(0)),
        0,
        "u0 evicted: the oldest newest-failure, its budget reset"
    );
    assert_eq!(t.ceiling_count(now, &nk("u0")), 0);
    assert_eq!(t.peer_count(now, v4(0).key()), 0);
    assert_eq!(t.pair_count(now, &nk("u1"), &v4(1)), 1, "u1 kept");
    assert_eq!(t.pair_count(now, &nk("new"), &v4(keys + 1)), 1);
    t.release(held, ts(now));
}

#[test]
fn resolved_keys_do_not_linger() {
    let mut t = Throttle::new();
    for i in 0..50u32 {
        let r = t
            .try_reserve(ts(T0 + i64::from(i)), &nk(&format!("u{i}")), &v4(i))
            .unwrap();
        t.release(r, ts(T0 + i64::from(i)));
    }
    assert!(
        t.pair.is_empty() && t.username.is_empty() && t.ceiling.is_empty() && t.peer.is_empty()
    );
    // A failure's key ages out and is removed when next touched.
    fail(&mut t, T0, &nk("a"), &v4(1));
    let r = t.try_reserve(ts(T0 + WINDOW_MS), &nk("a"), &v4(1)).unwrap();
    t.release(r, ts(T0 + WINDOW_MS));
    assert!(t.pair.is_empty());
}

#[test]
fn failure_instants_per_key_are_bounded_even_when_the_caller_floods() {
    let p = ip("192.0.2.10");
    let mut t = Throttle::new();
    for i in 0..10_000 {
        t.record_peer_failure(ts(T0 + i), p.key());
    }
    let kept = t
        .peer
        .get(&p.key())
        .map_or(0, |c| c.failures_in_window(T0 + 10_000));
    assert_eq!(kept, PEER_LIMIT + MAX_OVERSHOOT);
    // The instants kept are the newest: once the first 9,900 have aged out, 100 of the last 276
    // are still counted and the peer is refused (the oldest 276 would all have aged out).
    let later = T0 + 9_999 + WINDOW_MS - 100;
    assert!(t.peek_peer(ts(later), p.key()).is_err());
    assert_eq!(t.peer_count(later, p.key()), 100);
}

#[test]
fn ipv6_literals_in_tests_parse_as_expected() {
    assert!("fd7a:115c:a1e0::1".parse::<Ipv6Addr>().is_ok());
}

/// SEC-10: the throttle's tailnet prefix is the classifier's default one, not a second copy.
#[test]
fn the_tailnet_prefix_is_the_classifiers_default() {
    use crate::live::classify::ClassifierConfig;
    let v6: Vec<_> = ClassifierConfig::default()
        .tailnet_networks
        .into_iter()
        .filter(|n| {
            n.contains(IpAddr::V6(Ipv6Addr::new(
                0xfd7a, 0x115c, 0xa1e0, 0, 0, 0, 0, 1,
            )))
        })
        .collect();
    assert_eq!(v6.len(), 1);
    assert_eq!(Some(v6[0]), crate::live::classify::tailnet_v6());
    // Every address of every default IPv6 tailnet prefix is keyed on the full address.
    for last in [0u16, 1, 0xffff] {
        let a = Ipv6Addr::new(0xfd7a, 0x115c, 0xa1e0, 0xffff, 0, 0, 0, last);
        assert!(v6[0].contains(IpAddr::V6(a)));
        assert!(matches!(Peer::new(IpAddr::V6(a)).key(), PeerKey::V6Full(_)));
    }
}

/// ADR 0009 numbers, pinned literally so a change shows in review.
#[test]
fn throttle_caps_are_the_adr_numbers() {
    assert_eq!(RESERVATION_TTL_MS, 30_000);
    assert_eq!(MAX_KEYS, 4096);
    assert_eq!(MAX_RESERVATIONS, 1024);
    assert_eq!(MAX_NAME_KEY_BYTES, 64);
    assert_eq!(WINDOW_MS, 900_000);
    assert_eq!(
        (PAIR_LIMIT, USERNAME_SOFT_LIMIT, USERNAME_CEILING),
        (5, 20, 100)
    );
    assert_eq!((PEER_LIMIT, GLOBAL_SOFT_LIMIT), (20, 60));
}

/// `clear_name` runs the expiry: a leaked reservation past its TTL is gone right after it.
#[test]
fn clear_name_expires_leaked_reservations() {
    let mut t = Throttle::new();
    let _leaked = t
        .try_reserve(ts(T0), &nk("alice"), &ip("192.0.2.1"))
        .unwrap();
    t.clear_name(ts(T0 + RESERVATION_TTL_MS - 1), &nk("bob"));
    assert_eq!(t.reservations_in_flight(), 1);
    t.clear_name(ts(T0 + RESERVATION_TTL_MS), &nk("bob"));
    assert_eq!(t.reservations_in_flight(), 0);
}

/// The peek and `try_reserve` count the same attempts: 19 failures plus one leaked reservation
/// is the limit until the reservation's TTL, and not after it, for both.
#[test]
fn the_peek_and_try_reserve_agree_around_a_leaked_reservations_expiry() {
    let p = ip("192.0.2.10");
    for dt in [
        RESERVATION_TTL_MS - 1,
        RESERVATION_TTL_MS,
        RESERVATION_TTL_MS + 1,
    ] {
        let mut t = Throttle::new();
        for i in 0..19 {
            t.record_peer_failure(ts(T0 + i), p.key());
        }
        let _leaked = t.try_reserve(ts(T0 + 19), &nk("x"), &p).unwrap();
        let now = T0 + 19 + dt;
        let peek = t.peek_peer(ts(now), p.key());
        let reserve = t.try_reserve(ts(now), &nk("fresh"), &p).map(|_| ());
        assert_eq!(peek.is_err(), reserve.is_err(), "dt {dt}");
        assert_eq!(peek.is_err(), dt < RESERVATION_TTL_MS, "dt {dt}");
    }
}

/// A reservation of another throttle (same id, other keys) resolves nothing here and decrements
/// nothing: the pending count of the throttle's own entry stays until it is resolved or expires.
#[test]
fn a_foreign_reservation_is_late_and_removes_nothing() {
    let (mut a, mut b) = (Throttle::new(), Throttle::new());
    let (pa, pb) = (ip("192.0.2.1"), ip("192.0.2.2"));
    let own = a.try_reserve(ts(T0), &nk("alice"), &pa).unwrap();
    let foreign = b.try_reserve(ts(T0), &nk("bob"), &pb).unwrap();
    assert_eq!(a.release(foreign, ts(T0 + 1)), Commit::Late);
    assert_eq!(a.reservations_in_flight(), 1);
    assert_eq!(a.pair_count(T0 + 1, &nk("alice"), &pa), 1);
    assert_eq!(a.peer_count(T0 + 1, pa.key()), 1);
    assert_eq!(a.release(own, ts(T0 + 2)), Commit::InTime);
    assert_eq!(a.peer_count(T0 + 2, pa.key()), 0);
}
