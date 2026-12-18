//! Adversary round 2 for #717: the per-session fetch count of the capabilities cache, public API only. Synthetic tokens;
//! no network, no clock.
#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code: small counters and a test clock that cannot overflow in these bounded scripts"
)]

use std::collections::BTreeMap;

use proptest::prelude::*;
use wardenlens_ui::stream::capabilities::Capabilities;
use wardenlens_ui::stream::capabilities_cache::{
    Cache, Failure, MAX_ATTEMPTS_PER_SESSION, RETRY_BACKOFF_MS, SESSIONS_KEPT, Step,
};
use wardenlens_ui::stream::plan::Transport;

fn key(i: usize) -> Option<String> {
    (i > 0).then(|| format!("csrf-r2-secret-token-{i:02}-9a8b7c6d5e4f"))
}

/// Asks under every key in `keys` once per round, settling every fetch with `outcome`, moving time past the backoff each
/// round; returns how many fetches each key got.
fn drive(keys: &[usize], rounds: usize, outcome: Failure) -> BTreeMap<usize, u32> {
    let mut cache = Cache::new();
    let mut fetched = BTreeMap::new();
    let mut now = 0u64;
    for _ in 0..rounds {
        for &k in keys {
            now += RETRY_BACKOFF_MS;
            if let Step::Fetch(t) = cache.ask(key(k).as_deref(), now) {
                *fetched.entry(k).or_insert(0u32) += 1;
                assert!(cache.settle(t, Err(outcome), now));
            }
        }
    }
    fetched
}

/// The ADR's bound ("a session gets at most two fetches") with as many interleaved keys as the cache remembers.
#[test]
fn every_session_is_fetched_at_most_twice_with_sessions_kept_keys_rotating() {
    let keys: Vec<usize> = (0..SESSIONS_KEPT).collect();
    for outcome in [Failure::Final, Failure::Transient] {
        let fetched = drive(&keys, 20, outcome);
        for (k, n) in &fetched {
            assert!(
                *n <= u32::from(MAX_ATTEMPTS_PER_SESSION),
                "{outcome:?}: key {k} fetched {n} times"
            );
        }
    }
}

/// One more key than the cache remembers, cycling (the signed-out `None` and four sign-ins that a page revisits): the
/// per-session bound holds only for up to `SESSIONS_KEPT` distinct keys. Beyond that the oldest key is forgotten and
/// starts again, so every key is fetched on every visit; each new key still needs a new CSRF token. This pins the
/// reworded limit of the bound, not a wish.
#[test]
fn beyond_sessions_kept_keys_the_oldest_key_starts_again() {
    let keys: Vec<usize> = (0..=SESSIONS_KEPT).collect();
    let fetched = drive(&keys, 20, Failure::Transient);
    assert!(
        fetched
            .values()
            .all(|n| *n > u32::from(MAX_ATTEMPTS_PER_SESSION)),
        "{} keys cycling 20 rounds: fetches per key {fetched:?}",
        keys.len()
    );
}

/// The clock going back (a monotonic clock should not, but `performance.now()` of another document or a test hook can)
/// must not count as the backoff having passed.
#[test]
fn a_clock_that_goes_back_does_not_retry() {
    let mut cache = Cache::new();
    let Step::Fetch(t) = cache.ask(key(1).as_deref(), 1_000_000) else {
        panic!("first ask must fetch");
    };
    assert!(cache.settle(t, Err(Failure::Transient), 1_000_000));
    for now in [0, 1, 999_999, 1_000_000 + RETRY_BACKOFF_MS - 1] {
        assert_eq!(
            cache.ask(key(1).as_deref(), now),
            Step::Use(Capabilities::NONE),
            "at {now}"
        );
    }
}

/// SEC-6 with the per-session list full: no remembered key prints.
#[test]
fn the_remembered_sessions_never_print() {
    let mut cache = Cache::new();
    let mut now = 0;
    for k in 1..=(SESSIONS_KEPT + 2) {
        now += 1;
        if let Step::Fetch(t) = cache.ask(key(k).as_deref(), now) {
            cache.settle(t, Err(Failure::Final), now);
        }
    }
    let shown = format!("{cache:?} {:#?}", cache.clone());
    for k in 1..=(SESSIONS_KEPT + 2) {
        let token = key(k).unwrap_or_default();
        assert!(!shown.contains(&token), "SEC-6: {token} in {shown}");
        assert!(
            !shown.contains("secret-token"),
            "SEC-6: part of a token in {shown}"
        );
    }
}

/// A late success of an old ticket (the fetch was timed out, a retry runs) never replaces the retry's result, and a late
/// success after a newer session's failure is ignored too.
#[test]
fn a_late_answer_from_an_old_session_changes_nothing() {
    let advice = Capabilities {
        recommended: Some(Transport::Ws),
        ..Capabilities::NONE
    };
    let mut cache = Cache::new();
    let Step::Fetch(old) = cache.ask(key(1).as_deref(), 0) else {
        panic!("fetch");
    };
    assert!(cache.settle(old, Err(Failure::Transient), 5_000));
    let Step::Fetch(new) = cache.ask(key(2).as_deref(), 6_000) else {
        panic!("a new session fetches");
    };
    assert!(!cache.settle(old, Ok(advice), 6_500));
    assert_eq!(cache.ask(key(2).as_deref(), 6_600), Step::Wait);
    assert!(cache.settle(new, Err(Failure::Final), 7_000));
    assert!(!cache.settle(old, Ok(advice), 7_500));
    assert_eq!(cache.document(), None);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// Any order of asks under at most `SESSIONS_KEPT` keys, any outcomes, any time steps: no key is fetched more than
    /// twice, and the total never exceeds two per key.
    #[test]
    fn no_key_is_fetched_more_than_twice_within_the_kept_sessions(
        script in prop::collection::vec(
            (0..SESSIONS_KEPT, any::<bool>(), 0u64..30_000, any::<bool>()),
            1..200,
        )
    ) {
        let mut cache = Cache::new();
        let mut fetched: BTreeMap<usize, u32> = BTreeMap::new();
        let mut now = 0u64;
        let mut in_flight: Option<u32> = None;
        for (k, transient, step, settle_now) in script {
            now += step;
            if let Some(t) = in_flight.filter(|_| settle_now) {
                let f = if transient { Failure::Transient } else { Failure::Final };
                prop_assert!(cache.settle(t, Err(f), now));
                in_flight = None;
            }
            match cache.ask(key(k).as_deref(), now) {
                Step::Fetch(t) => {
                    prop_assert!(in_flight.is_none(), "a second fetch while one is in flight");
                    in_flight = Some(t);
                    let n = fetched.entry(k).or_insert(0);
                    *n += 1;
                    prop_assert!(*n <= u32::from(MAX_ATTEMPTS_PER_SESSION), "key {} fetched {} times", k, n);
                }
                Step::Wait => prop_assert!(in_flight.is_some()),
                Step::Use(c) => prop_assert_eq!(c, Capabilities::NONE),
            }
        }
    }
}
