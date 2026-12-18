//! Adversary round 1 for #717: the capabilities failure cache, public API only. Synthetic tokens; no network, no clock.
#![cfg(not(target_arch = "wasm32"))]

use proptest::prelude::*;
use wardenlens_ui::api::client::{ApiError, TransportError};
use wardenlens_ui::stream::capabilities::Capabilities;
use wardenlens_ui::stream::capabilities_cache::{
    Cache, Failure, MAX_ATTEMPTS_PER_SESSION, RETRY_BACKOFF_MS, Step,
};
use wardenlens_ui::stream::plan::Transport;

const TOKEN: &str = "csrf-0f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn advice() -> Capabilities {
    Capabilities {
        recommended: Some(Transport::Ws),
        ..Capabilities::NONE
    }
}

fn ticket_of(step: Step) -> Option<u32> {
    match step {
        Step::Fetch(t) => Some(t),
        _ => None,
    }
}

// ---- SEC-6: the session key is the raw CSRF token; it must not print.

#[test]
fn the_cache_never_prints_the_csrf_token_in_flight() {
    let mut cache = Cache::new();
    assert!(ticket_of(cache.ask(Some(TOKEN), 0)).is_some());
    let shown = format!("{cache:?}");
    assert!(
        !shown.contains(TOKEN),
        "SEC-6: the CSRF token is in the cache's Debug output: {shown}"
    );
}

#[test]
fn the_cache_never_prints_the_csrf_token_after_a_failure() {
    let mut cache = Cache::new();
    let t = ticket_of(cache.ask(Some(TOKEN), 0)).unwrap();
    assert!(cache.settle(t, Err(Failure::Final), 1));
    let shown = format!("{cache:?}");
    assert!(
        !shown.contains(TOKEN),
        "SEC-6: the CSRF token is in the cache's Debug output: {shown}"
    );
}

// ---- "A session gets at most two fetches" (ADR 0008 section 8, #717 amendment).

/// Session A is interleaved with another key (the signed-out `None`, which `session_token` also returns when the signal's
/// owner is gone). Every fetch fails for good. A is the same session throughout, so it gets at most two fetches.
#[test]
fn one_session_is_fetched_at_most_twice_even_when_another_key_interleaves() {
    let mut cache = Cache::new();
    let mut fetches_under_a = 0u32;
    let mut now = 0u64;
    for _ in 0..10 {
        for key in [Some(TOKEN), None] {
            if let Some(t) = ticket_of(cache.ask(key, now)) {
                if key.is_some() {
                    fetches_under_a += 1;
                }
                assert!(cache.settle(t, Err(Failure::Final), now));
            }
            now += 1;
        }
    }
    assert!(
        fetches_under_a <= u32::from(MAX_ATTEMPTS_PER_SESSION),
        "session A was fetched {fetches_under_a} times"
    );
}

// ---- Liveness and bounds under one session, any times and outcomes.

proptest! {
    /// Under one session the server is asked at most twice whatever the clock and the failures do, and a waiter is
    /// never left without a fetch in flight.
    #[test]
    fn one_session_never_fetches_more_than_twice(
        events in prop::collection::vec((0u64..40_000, any::<bool>(), any::<bool>()), 1..80)
    ) {
        let mut cache = Cache::new();
        let mut fetches = 0u32;
        let mut now = 0u64;
        let mut in_flight: Option<u32> = None;
        for (dt, transient, settle_now) in events {
            now = now.saturating_add(dt);
            match cache.ask(Some(TOKEN), now) {
                Step::Fetch(t) => {
                    prop_assert!(in_flight.is_none(), "a second fetch while {in_flight:?} runs");
                    fetches = fetches.saturating_add(1);
                    in_flight = Some(t);
                }
                Step::Wait => prop_assert!(in_flight.is_some(), "a wait with nothing in flight"),
                Step::Use(c) => prop_assert_eq!(c, Capabilities::NONE),
            }
            if settle_now && let Some(t) = in_flight.take() {
                let f = if transient { Failure::Transient } else { Failure::Final };
                prop_assert!(cache.settle(t, Err(f), now));
                // The timeout's second report changes nothing.
                prop_assert!(!cache.settle(t, Ok(advice()), now));
            }
        }
        prop_assert!(fetches <= u32::from(MAX_ATTEMPTS_PER_SESSION), "{} fetches", fetches);
    }

    /// Once a document is known no ask fetches again, under any session at any time, and no late report replaces it.
    #[test]
    fn a_known_document_is_final(
        asks in prop::collection::vec((prop::option::of("[a-z]{0,4}"), any::<u64>(), any::<u32>()), 1..40)
    ) {
        let mut cache = Cache::new();
        let t = ticket_of(cache.ask(None, 0)).unwrap();
        prop_assert!(cache.settle(t, Ok(advice()), 0));
        for (key, now, ticket) in asks {
            prop_assert_eq!(cache.ask(key.as_deref(), now), Step::Use(advice()));
            prop_assert!(!cache.settle(ticket, Err(Failure::Transient), now));
            prop_assert_eq!(cache.known(), advice());
        }
    }
}

/// A transient failure at the very end of the clock: the backoff never wraps into an early retry.
#[test]
fn a_failure_near_u64_max_does_not_retry_early() {
    let mut cache = Cache::new();
    let start = u64::MAX - 5;
    let t = ticket_of(cache.ask(Some(TOKEN), start)).unwrap();
    assert!(cache.settle(t, Err(Failure::Transient), start));
    assert_eq!(
        cache.ask(Some(TOKEN), u64::MAX),
        Step::Use(Capabilities::NONE)
    );
    assert_eq!(cache.ask(Some(TOKEN), 0), Step::Use(Capabilities::NONE));
}

/// The backoff boundary at -1, exact, +1 (TEST-8 caps).
#[test]
fn the_backoff_is_exact() {
    for (delta, fetches) in [
        (RETRY_BACKOFF_MS - 1, false),
        (RETRY_BACKOFF_MS, true),
        (RETRY_BACKOFF_MS + 1, true),
    ] {
        let mut cache = Cache::new();
        let t = ticket_of(cache.ask(Some(TOKEN), 100)).unwrap();
        assert!(cache.settle(t, Err(Failure::Transient), 200));
        assert_eq!(
            ticket_of(cache.ask(Some(TOKEN), 200 + delta)).is_some(),
            fetches,
            "delta {delta}"
        );
    }
}

/// A final failure under the empty token and under `None` are different sessions (an empty token is not "signed out").
#[test]
fn an_empty_token_is_not_the_signed_out_session() {
    let mut cache = Cache::new();
    let t = ticket_of(cache.ask(Some(""), 0)).unwrap();
    assert!(cache.settle(t, Err(Failure::Final), 0));
    assert!(ticket_of(cache.ask(None, 1)).is_some());
}

/// Every error the client can return is classified, and only a server-side or network hiccup is transient.
#[test]
fn failure_classification_table() {
    let cases: Vec<(ApiError, Failure)> = vec![
        (ApiError::Unauthenticated, Failure::Final),
        (ApiError::Status(400), Failure::Final),
        (ApiError::Status(403), Failure::Final),
        (ApiError::Status(404), Failure::Final),
        (ApiError::Status(428), Failure::Final),
        (ApiError::Status(429), Failure::Transient),
        (ApiError::Status(430), Failure::Final),
        (ApiError::Status(499), Failure::Final),
        (ApiError::Status(500), Failure::Transient),
        (ApiError::Status(503), Failure::Transient),
        (ApiError::Status(599), Failure::Transient),
        (ApiError::Status(600), Failure::Final),
        (ApiError::Status(0), Failure::Final),
        (ApiError::Status(u16::MAX), Failure::Final),
        (ApiError::Decode, Failure::Final),
        (ApiError::TooLarge, Failure::Final),
        (
            ApiError::Transport(TransportError::Network),
            Failure::Transient,
        ),
        (
            ApiError::Transport(TransportError::TooLarge),
            Failure::Final,
        ),
    ];
    for (error, want) in cases {
        assert_eq!(Failure::of(&error), want, "{error:?}");
    }
}
