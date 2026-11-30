//! Adversarial tests for #290, round 2: the duplicate-key refusal of the preferences visitor
//! (reached only by a format that, unlike TOML, passes duplicates through, as JSON does), the
//! peek's expiry at every scope boundary, eviction around late commits, and a reservation used
//! on a throttle that did not issue it. Expected values come from ADR 0009 and the rustdoc.
#![expect(
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "adversarial tests: panics are the failure signal"
)]

use std::net::IpAddr;

use serde::Deserialize;
use serde::de::IntoDeserializer;
use serde::de::value::{Error as DeError, MapDeserializer};
use wardenlens_core::preferences::UiPreferences;
use wardenlens_core::throttle::{
    Commit, MAX_KEYS, NameKey, PEER_LIMIT, Peer, RESERVATION_TTL_MS, Scope, Throttle, WINDOW_MS,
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

fn v4(i: u32) -> Peer {
    Peer::new(IpAddr::V4((0x0a00_0000 + i).into()))
}

// ---------------------------------------------------------------- preferences, map shape

fn from_pairs(pairs: &[(&'static str, u64)]) -> Result<UiPreferences, DeError> {
    let de: MapDeserializer<'_, _, DeError> = MapDeserializer::new(
        pairs
            .iter()
            .map(|&(k, v)| (k.into_deserializer(), v.into_deserializer())),
    );
    UiPreferences::deserialize(de)
}

/// "Unknown and duplicate keys refused". TOML refuses a duplicate itself, so the unit test that
/// uses TOML never reaches the visitor's own check; JSON (the stored column) passes duplicates
/// to the visitor. A generic map with a repeated key must be refused, for every field, whether
/// the second value is valid, invalid or equal.
#[test]
fn a_duplicate_key_from_a_map_that_allows_duplicates_is_refused() {
    let fields = [
        ("grid_max", 4u64, 5u64),
        ("tile_min_width", 400, 500),
        ("tile_min_height", 200, 300),
        ("recent_motion_minutes", 20, 30),
        ("recap_speed", 3, 4),
    ];
    for (f, a, b) in fields {
        assert!(from_pairs(&[(f, a), (f, b)]).is_err(), "{f} twice");
        assert!(
            from_pairs(&[(f, a), (f, a)]).is_err(),
            "{f} twice, same value"
        );
        assert!(
            from_pairs(&[(f, a), ("grid_max", 8), (f, 0)]).is_err() || f == "grid_max",
            "{f} twice around another key"
        );
    }
    // The control: each key once is accepted, in any order.
    let p = from_pairs(&[
        ("recap_speed", 3),
        ("grid_max", 4),
        ("recent_motion_minutes", 20),
        ("tile_min_height", 200),
        ("tile_min_width", 400),
    ])
    .expect("each key once");
    assert_eq!(
        (
            p.grid_max(),
            p.tile_min_width(),
            p.tile_min_height(),
            p.recent_motion_minutes(),
            p.recap_speed()
        ),
        (4, 400, 200, 20, 3)
    );
    assert!(from_pairs(&[]).is_ok(), "the empty map is the defaults");
    assert!(from_pairs(&[("bogus", 1)]).is_err(), "an unknown key");
    assert!(
        from_pairs(&[("Grid_Max", 1)]).is_err(),
        "keys are case sensitive"
    );
    assert!(from_pairs(&[("grid_max", 256)]).is_err(), "out of u8");
}

// ---------------------------------------------------------------- peek vs try_reserve

/// The peek and `try_reserve` agree at TTL-1, TTL and TTL+1 for 20 leaked reservations (no
/// failures at all): the pending-only count is the whole limit until the expiry.
#[test]
fn twenty_leaked_reservations_hold_the_peer_until_exactly_the_ttl_for_the_peek() {
    for dt in [
        RESERVATION_TTL_MS - 1,
        RESERVATION_TTL_MS,
        RESERVATION_TTL_MS + 1,
    ] {
        let mut t = Throttle::new();
        let p = peer("198.51.100.7");
        let mut held = Vec::new();
        for i in 0..PEER_LIMIT {
            held.push(
                t.try_reserve(ts(T0), &nk(&format!("u{i}")), &p)
                    .expect("under the limit"),
            );
        }
        let peek = t.peek_peer(ts(T0 + dt), p.key());
        if dt < RESERVATION_TTL_MS {
            let r = peek.expect_err("20 pending is the limit");
            assert_eq!(r.scope, Scope::Peer);
            assert_eq!(r.retry_after_secs, 5, "a pending-only count says 5");
        } else {
            assert_eq!(peek, Ok(()), "dt {dt}: every reservation expired");
            assert_eq!(t.reservations_in_flight(), 0, "the peek ran the expiry");
            assert_eq!(t.expired_reservations(), PEER_LIMIT as u64);
        }
        // Every late commit is Late and records its failure: the peek after it refuses again.
        for r in held {
            let want = if dt < RESERVATION_TTL_MS {
                Commit::InTime
            } else {
                Commit::Late
            };
            assert_eq!(t.commit_failure(r, ts(T0 + dt)), want, "dt {dt}");
        }
        assert!(t.peek_peer(ts(T0 + dt), p.key()).is_err(), "20 failures");
        assert!(
            t.peek_peer(ts(T0 + dt + WINDOW_MS), p.key()).is_ok(),
            "the failures age out at exactly the window"
        );
    }
}

/// A peek that expires reservations must also release the pair, username and global pending
/// counts, not only the peer's: right after a peek-driven expiry, the same name may reserve on
/// the same pair five times again.
#[test]
fn the_peek_driven_expiry_frees_every_scope() {
    let mut t = Throttle::new();
    let p = peer("203.0.113.9");
    let mut leaked = Vec::new();
    for _ in 0..5 {
        leaked.push(t.try_reserve(ts(T0), &nk("alice"), &p).expect("pair"));
    }
    assert!(
        t.try_reserve(ts(T0), &nk("alice"), &p).is_err(),
        "pair full"
    );
    assert_eq!(t.peek_peer(ts(T0 + RESERVATION_TTL_MS), p.key()), Ok(()));
    assert_eq!(t.reservations_in_flight(), 0);
    for i in 0..5 {
        let r = t
            .try_reserve(ts(T0 + RESERVATION_TTL_MS), &nk("alice"), &p)
            .unwrap_or_else(|e| panic!("reserve {i} after the expiry: {e:?}"));
        t.release(r, ts(T0 + RESERVATION_TTL_MS));
    }
    drop(leaked);
}

// ---------------------------------------------------------------- eviction and late commits

/// A late `commit_failure` re-creates keys through the eviction path. With every map full of
/// keys that are pending, the late commit must not evict a pending key: the pending key keeps
/// counting (ADR 0009 5.3, "chosen among keys with nothing pending").
#[test]
fn a_flood_of_late_failures_never_evicts_a_pending_peer_key() {
    let mut t = Throttle::new();
    let target = peer("192.0.2.200");
    // 20 attempts in flight on the target: the peer key is at its hard limit, pending only.
    let mut held = Vec::new();
    for i in 0..PEER_LIMIT {
        held.push(
            t.try_reserve(ts(T0), &nk(&format!("t{i}")), &target)
                .expect("target under its limit"),
        );
    }
    // A flood of distinct peers with one failure each, more than MAX_KEYS of them, at later
    // instants (so every one of them is newer than the target's no-failure key).
    for i in 0..(MAX_KEYS as u32 + 50) {
        t.record_peer_failure(ts(T0 + 1 + i64::from(i % 1000)), v4(i).key());
    }
    let r = t
        .peek_peer(ts(T0 + 2_000), target.key())
        .expect_err("20 pending survive the flood");
    assert_eq!(r.scope, Scope::Peer);
    drop(held);
}

// ---------------------------------------------------------------- reservation provenance

/// "It ... belongs to the Throttle that issued it." Nothing enforces that: a reservation from
/// another throttle (two throttles in one process, or one rebuilt while attempts are in flight)
/// carries an id that collides with this throttle's own. Resolving it must not silently remove
/// this throttle's live reservation while leaving that reservation's pending counts behind: such
/// counts are never expired (the live entry is gone), so the peer key is refused for ever.
#[test]
fn a_foreign_reservation_never_leaves_a_permanent_pending_count() {
    let mut a = Throttle::new();
    let mut b = Throttle::new();
    let victim = peer("192.0.2.77");
    let other = peer("198.51.100.1");
    let mut own = Vec::new();
    for i in 0..PEER_LIMIT {
        own.push(
            b.try_reserve(ts(T0), &nk(&format!("v{i}")), &victim)
                .expect("b admits"),
        );
    }
    for i in 0..PEER_LIMIT {
        let foreign = a
            .try_reserve(ts(T0), &nk(&format!("x{i}")), &other)
            .expect("a admits");
        let _ = b.release(foreign, ts(T0 + 1));
    }
    // B's own 20 reservations are leaked (never resolved): they must expire after 30 s, so a
    // day later the victim key is free.
    let day = T0 + 86_400_000;
    assert_eq!(
        b.peek_peer(ts(day), victim.key()),
        Ok(()),
        "the victim peer key is refused a day later: its pending counts were orphaned"
    );
    drop(own);
}
