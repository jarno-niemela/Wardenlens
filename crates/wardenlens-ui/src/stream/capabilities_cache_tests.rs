//! The capabilities cache: each transition, the backoff boundary and the once-per-session limit (#717).

use super::*;
use crate::stream::plan::Transport;

const A: Option<&str> = Some("token-a");
const B: Option<&str> = Some("token-b");

fn advice() -> Capabilities {
    Capabilities {
        recommended: Some(Transport::Ws),
        ..Capabilities::NONE
    }
}

/// Asks and expects a fetch; returns its ticket.
fn fetch(cache: &mut Cache, session: Option<&str>, now: u64) -> u32 {
    let step = cache.ask(session, now);
    assert!(
        matches!(step, Step::Fetch(_)),
        "expected a fetch, got {step:?}"
    );
    if let Step::Fetch(ticket) = step {
        ticket
    } else {
        0
    }
}

/// A cache whose first fetch under `A` at time 0 failed transiently at time 0.
fn failed_transient() -> Cache {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    assert!(cache.settle(t, Err(Failure::Transient), 0));
    cache
}

#[test]
fn the_first_ask_fetches_and_the_others_wait() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    assert_eq!(cache.ask(A, 1), Step::Wait);
    assert_eq!(cache.ask(B, 2), Step::Wait, "even under another session");
    assert_eq!(cache.known(), Capabilities::NONE);
    assert!(cache.settle(t, Ok(advice()), 3));
    assert_eq!(cache.known(), advice());
}

#[test]
fn a_success_is_kept_for_the_page_whatever_the_session_or_the_time() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    assert!(cache.settle(t, Ok(advice()), 0));
    for (session, now) in [(A, 1), (B, 2), (None, 3), (A, u64::MAX)] {
        assert_eq!(cache.ask(session, now), Step::Use(advice()));
    }
}

#[test]
fn a_known_document_is_not_replaced_by_a_late_report() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    assert!(cache.settle(t, Ok(advice()), 0));
    assert!(
        !cache.settle(t, Err(Failure::Transient), 1),
        "the timeout's report"
    );
    assert_eq!(cache.known(), advice());
}

#[test]
fn a_final_failure_is_kept_for_its_session_and_cleared_by_another() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, None, 0);
    assert!(
        cache.settle(t, Err(Failure::Final), 0),
        "a 401 while not signed in"
    );
    for now in [1, RETRY_BACKOFF_MS, RETRY_BACKOFF_MS * 100] {
        assert_eq!(cache.ask(None, now), Step::Use(Capabilities::NONE), "{now}");
    }
    // The session changes (a sign-in): asked again, at once.
    let t = fetch(&mut cache, A, 5);
    assert!(cache.settle(t, Ok(advice()), 6));
    assert_eq!(cache.ask(A, 7), Step::Use(advice()));
}

#[test]
fn a_transient_failure_is_kept_until_the_backoff_and_asked_again_at_its_edge() {
    let mut cache = failed_transient();
    assert_eq!(cache.ask(A, 0), Step::Use(Capabilities::NONE));
    assert_eq!(
        cache.ask(A, RETRY_BACKOFF_MS - 1),
        Step::Use(Capabilities::NONE),
        "one millisecond early"
    );
    assert!(
        matches!(cache.ask(A, RETRY_BACKOFF_MS), Step::Fetch(_)),
        "at the edge"
    );
}

#[test]
fn the_backoff_counts_from_the_failure_not_from_the_first_ask() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    assert!(
        cache.settle(t, Err(Failure::Transient), 4_000),
        "the fetch ended at 4 s"
    );
    assert_eq!(
        cache.ask(A, 4_000 + RETRY_BACKOFF_MS - 1),
        Step::Use(Capabilities::NONE)
    );
    assert!(matches!(
        cache.ask(A, 4_000 + RETRY_BACKOFF_MS),
        Step::Fetch(_)
    ));
}

#[test]
fn a_clock_that_went_back_does_not_retry() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 100);
    assert!(cache.settle(t, Err(Failure::Transient), 100));
    assert_eq!(cache.ask(A, 0), Step::Use(Capabilities::NONE));
}

#[test]
fn a_session_is_asked_at_most_twice() {
    let mut cache = failed_transient();
    let t = fetch(&mut cache, A, RETRY_BACKOFF_MS);
    assert!(cache.settle(t, Err(Failure::Transient), RETRY_BACKOFF_MS));
    for now in [RETRY_BACKOFF_MS * 2, RETRY_BACKOFF_MS * 50, u64::MAX] {
        assert_eq!(cache.ask(A, now), Step::Use(Capabilities::NONE), "{now}");
    }
    assert_eq!(MAX_ATTEMPTS_PER_SESSION, 2, "the first ask and one retry");
}

#[test]
fn a_new_session_gets_its_own_two_asks() {
    let mut cache = failed_transient();
    let t = fetch(&mut cache, A, RETRY_BACKOFF_MS);
    assert!(cache.settle(t, Err(Failure::Transient), RETRY_BACKOFF_MS));
    // B: a first ask at once (the session changed), then one retry after the backoff, then none.
    let t = fetch(&mut cache, B, RETRY_BACKOFF_MS + 1);
    assert!(cache.settle(t, Err(Failure::Transient), RETRY_BACKOFF_MS + 1));
    assert_eq!(
        cache.ask(B, RETRY_BACKOFF_MS + 2),
        Step::Use(Capabilities::NONE)
    );
    let later = RETRY_BACKOFF_MS * 2 + 1;
    let t = fetch(&mut cache, B, later);
    assert!(cache.settle(t, Err(Failure::Transient), later));
    assert_eq!(cache.ask(B, later * 10), Step::Use(Capabilities::NONE));
}

#[test]
fn going_back_to_an_earlier_session_is_a_change_too_until_it_has_had_its_two() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    assert!(cache.settle(t, Err(Failure::Final), 0));
    let t = fetch(&mut cache, B, 1);
    assert!(cache.settle(t, Err(Failure::Final), 1));
    // A is back: its second (and last) fetch.
    let t = fetch(&mut cache, A, 2);
    assert!(cache.settle(t, Err(Failure::Final), 2));
    let t = fetch(&mut cache, B, 3);
    assert!(cache.settle(t, Err(Failure::Final), 3), "B's second");
    // Both have had their two: nothing more, whatever the order.
    assert_eq!(cache.ask(A, 4), Step::Use(Capabilities::NONE));
    assert_eq!(cache.ask(B, 5), Step::Use(Capabilities::NONE));
}

/// The ADR's "at most two fetches per session" holds when another key interleaves (the adversary's attack): the count is
/// per session, so a switch of key does not reset it.
#[test]
fn a_session_keeps_its_count_when_another_key_interleaves() {
    let mut cache = Cache::new();
    let mut under_a = 0;
    let mut under_none = 0;
    for round in 0..10_u64 {
        for key in [A, None] {
            if let Step::Fetch(t) = cache.ask(key, round) {
                if key.is_some() {
                    under_a += 1;
                } else {
                    under_none += 1;
                }
                assert!(cache.settle(t, Err(Failure::Final), round));
            }
        }
    }
    assert_eq!(
        (under_a, under_none),
        (
            usize::from(MAX_ATTEMPTS_PER_SESSION),
            usize::from(MAX_ATTEMPTS_PER_SESSION)
        )
    );
}

/// The memory is bounded: only the last [`SESSIONS_KEPT`] sessions are counted, the oldest is forgotten first.
#[test]
fn only_the_last_sessions_are_counted() {
    let mut cache = Cache::new();
    let tokens: Vec<String> = (0..=SESSIONS_KEPT).map(|i| format!("token-{i}")).collect();
    for (at, token) in (0_u64..).zip(&tokens) {
        let t = fetch(&mut cache, Some(token), at);
        assert!(cache.settle(t, Err(Failure::Final), at));
    }
    assert_eq!(cache.tried.len(), SESSIONS_KEPT);
    // The first token was forgotten: it starts again at one, not two.
    let first = Some(tokens[0].as_str());
    let t = fetch(&mut cache, first, 100);
    assert!(cache.settle(t, Err(Failure::Final), 100));
    assert!(matches!(
        cache.ask(Some(tokens[SESSIONS_KEPT].as_str()), 101),
        Step::Fetch(_)
    ));
}

/// SEC-6: the session key is the CSRF token; no `Debug` output of the cache shows it, in any state.
#[test]
fn the_cache_never_prints_the_token() {
    const TOKEN: &str = "csrf-0f1e2d3c4b5a69788796a5b4c3d2e1f0";
    let mut cache = Cache::new();
    let t = fetch(&mut cache, Some(TOKEN), 0);
    assert!(!format!("{cache:?}").contains(TOKEN), "in flight");
    assert!(cache.settle(t, Err(Failure::Final), 1));
    assert!(!format!("{cache:?}").contains(TOKEN), "failed");
    assert!(format!("{cache:?}").contains("redacted"));
}

#[test]
fn the_document_is_reported_once_known() {
    let mut cache = Cache::new();
    assert_eq!(cache.document(), None);
    let t = fetch(&mut cache, A, 0);
    assert_eq!(cache.document(), None, "in flight");
    assert!(cache.settle(t, Err(Failure::Transient), 1));
    assert_eq!(cache.document(), None, "failed");
    let t = fetch(&mut cache, A, RETRY_BACKOFF_MS + 1);
    assert!(cache.settle(t, Ok(Capabilities::NONE), RETRY_BACKOFF_MS + 2));
    assert_eq!(cache.document(), Some(Capabilities::NONE));
}

#[test]
fn a_fetch_made_under_a_session_that_has_since_changed_fails_for_that_session() {
    let mut cache = Cache::new();
    let t = fetch(&mut cache, A, 0);
    // The session is B by the time the answer (a 401 of the old session) comes back.
    assert_eq!(cache.ask(B, 1), Step::Wait);
    assert!(cache.settle(t, Err(Failure::Final), 2));
    assert!(
        matches!(cache.ask(B, 3), Step::Fetch(_)),
        "B is asked afresh"
    );
}

#[test]
fn only_the_fetch_in_flight_settles() {
    let mut cache = Cache::new();
    let first = fetch(&mut cache, A, 0);
    assert!(
        cache.settle(first, Err(Failure::Transient), 5_000),
        "the fetch's own failure"
    );
    assert!(
        !cache.settle(first, Err(Failure::Transient), 5_001),
        "its timeout, reporting again"
    );
    let retry = fetch(&mut cache, A, 5_000 + RETRY_BACKOFF_MS);
    assert_ne!(first, retry);
    // The first fetch's timer fires while the retry runs: it must not end the retry.
    assert!(!cache.settle(first, Err(Failure::Transient), 5_000 + RETRY_BACKOFF_MS + 1));
    assert_eq!(cache.ask(A, 5_000 + RETRY_BACKOFF_MS + 2), Step::Wait);
    assert!(cache.settle(retry, Ok(advice()), 5_000 + RETRY_BACKOFF_MS + 3));
    assert_eq!(cache.known(), advice());
}

#[test]
fn a_report_before_any_ask_changes_nothing() {
    let mut cache = Cache::new();
    assert!(!cache.settle(0, Ok(advice()), 0));
    assert_eq!(cache, Cache::new());
}

#[test]
fn a_retry_that_succeeds_is_kept_for_good() {
    let mut cache = failed_transient();
    let t = fetch(&mut cache, A, RETRY_BACKOFF_MS);
    assert!(cache.settle(t, Ok(advice()), RETRY_BACKOFF_MS));
    assert_eq!(cache.ask(B, u64::MAX), Step::Use(advice()));
}

#[test]
fn tickets_wrap_instead_of_overflowing() {
    let mut cache = Cache {
        next_ticket: u32::MAX,
        ..Cache::new()
    };
    assert_eq!(fetch(&mut cache, A, 0), u32::MAX);
    assert!(cache.settle(u32::MAX, Err(Failure::Final), 0));
    assert_eq!(fetch(&mut cache, B, 1), 0);
}

#[test]
fn failures_are_classified_from_the_error() {
    let cases = [
        (ApiError::Status(503), Failure::Transient),
        (ApiError::Status(500), Failure::Transient),
        (ApiError::Status(599), Failure::Transient),
        (ApiError::Status(429), Failure::Transient),
        (ApiError::Status(499), Failure::Final),
        (ApiError::Status(404), Failure::Final),
        (ApiError::Status(403), Failure::Final),
        (ApiError::Unauthenticated, Failure::Final),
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
    for (error, expected) in cases {
        assert_eq!(Failure::of(&error), expected, "{error:?}");
    }
}

#[test]
fn a_list_below_its_bound_only_grows() {
    let mut list = vec![1, 2];
    push_bounded(&mut list, 3, 8);
    assert_eq!(list, [1, 2, 3]);
}

#[test]
fn the_ninth_watcher_drops_the_oldest_and_the_list_stays_at_eight() {
    let mut list = Vec::new();
    for i in 1..=8 {
        push_bounded(&mut list, i, 8);
    }
    assert_eq!(list, [1, 2, 3, 4, 5, 6, 7, 8], "the eighth still fits");
    push_bounded(&mut list, 9, 8);
    assert_eq!(list, [2, 3, 4, 5, 6, 7, 8, 9]);
    push_bounded(&mut list, 10, 8);
    assert_eq!(list, [3, 4, 5, 6, 7, 8, 9, 10]);
}

#[test]
fn a_list_already_over_its_bound_is_cut_back_to_it() {
    let mut list = vec![1, 2, 3, 4, 5];
    push_bounded(&mut list, 6, 3);
    assert_eq!(list, [4, 5, 6]);
}

#[test]
fn a_bound_of_zero_keeps_nothing_and_does_not_panic() {
    let mut list = vec![1_u8];
    push_bounded(&mut list, 2, 0);
    assert_eq!(list, Vec::<u8>::new());
    let mut one = vec![1];
    push_bounded(&mut one, 2, 1);
    assert_eq!(one, [2]);
}
