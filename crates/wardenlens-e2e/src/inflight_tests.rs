//! Unit tests of `inflight`: the exclusion matrix and the set's rules. What Chrome's events look like on the
//! wire is covered by the monitor's tests and by `tests/determinism_waits.rs`.

use super::*;

/// Every spelling of a path that the exclusion list must (not) match, one row each (TEST-9): the four routes,
/// their near misses (a different id shape, a trailing slash, a prefix, a longer path, another case, another
/// version), and the query and fragment that must be ignored.
const URL_MATRIX: &[(&str, &str, bool)] = &[
    // The four excluded routes, with the origin of the test server.
    (
        "http://127.0.0.1:1/api/v1/cameras/front/live",
        "Fetch",
        true,
    ),
    (
        "http://127.0.0.1:1/api/v1/cameras/front/live/ws",
        "Fetch",
        true,
    ),
    ("http://127.0.0.1:1/api/v1/events/ws", "Fetch", true),
    ("http://127.0.0.1:1/api/v1/ws", "Fetch", true),
    // The query and the fragment never matter.
    (
        "http://127.0.0.1:1/api/v1/cameras/a/live?token=x",
        "Fetch",
        true,
    ),
    (
        "http://127.0.0.1:1/api/v1/cameras/a/live/ws?x=/api/v1/ws",
        "XHR",
        true,
    ),
    ("http://127.0.0.1:1/api/v1/ws#frag", "Fetch", true),
    ("http://127.0.0.1:1/api/v1/cameras/a/live#/x", "Fetch", true),
    // A query that merely names an excluded path is a different path.
    (
        "http://127.0.0.1:1/api/v1/cameras?next=/api/v1/ws",
        "Fetch",
        false,
    ),
    (
        "http://127.0.0.1:1/api/v1/session?u=http://h/api/v1/ws",
        "Fetch",
        false,
    ),
    // Ids: any one non-empty segment, with the characters of the id pattern and percent escapes.
    (
        "http://127.0.0.1:1/api/v1/cameras/cam-1.a_b~c:d+e/live",
        "Fetch",
        true,
    ),
    (
        "http://127.0.0.1:1/api/v1/cameras/a%2Fb/live",
        "Fetch",
        true,
    ),
    ("http://127.0.0.1:1/api/v1/cameras//live", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/cameras/a/b/live", "Fetch", false),
    // Near misses.
    ("http://127.0.0.1:1/api/v1/cameras/a/live/", "Fetch", false),
    (
        "http://127.0.0.1:1/api/v1/cameras/a/live/ws/x",
        "Fetch",
        false,
    ),
    (
        "http://127.0.0.1:1/api/v1/cameras/a/live/wss",
        "Fetch",
        false,
    ),
    ("http://127.0.0.1:1/api/v1/cameras/a", "Fetch", false),
    (
        "http://127.0.0.1:1/api/v1/cameras/a/snapshot",
        "Fetch",
        false,
    ),
    ("http://127.0.0.1:1/api/v1/cameras", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/events", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/events/ws/", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/events/wss", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/ws/x", "Fetch", false),
    ("http://127.0.0.1:1/api/v2/ws", "Fetch", false),
    ("http://127.0.0.1:1/API/v1/ws", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/Cameras/a/live", "Fetch", false),
    ("http://127.0.0.1:1/x/api/v1/ws", "Fetch", false),
    ("http://127.0.0.1:1/api/v1/session", "Fetch", false),
    ("http://127.0.0.1:1/", "Document", false),
    ("http://127.0.0.1:1", "Document", false),
    ("http://127.0.0.1:1/assets/app.js", "Script", false),
    // The scheme does not matter, nor does a user part or a port.
    ("ws://127.0.0.1:1/api/v1/events/ws", "Fetch", true),
    ("https://u:p@host:9/api/v1/ws", "Fetch", true),
    // A text with no scheme is taken as a path.
    ("/api/v1/ws", "Fetch", true),
    ("/api/v1/ws?x", "Fetch", true),
    ("api/v1/ws", "Fetch", false),
    ("data:text/plain,/api/v1/ws", "Other", false),
    ("", "Fetch", false),
    // The resource types: exact spelling, whatever the URL.
    ("http://127.0.0.1:1/anything", "EventSource", true),
    ("http://127.0.0.1:1/anything", "WebSocket", true),
    ("http://127.0.0.1:1/anything", "Media", true),
    ("http://127.0.0.1:1/anything", "eventsource", false),
    ("http://127.0.0.1:1/anything", "Websocket", false),
    ("http://127.0.0.1:1/anything", "Image", false),
    ("http://127.0.0.1:1/anything", "Fetch", false),
    ("http://127.0.0.1:1/anything", "", false),
];

#[test]
fn the_exclusion_matrix_has_one_row_per_spelling() {
    for (url, kind, excluded) in URL_MATRIX {
        assert_eq!(is_excluded(url, kind), *excluded, "{kind} {url:?}");
    }
    // The table reaches both outcomes of every route (a table of one outcome could not fail).
    assert!(URL_MATRIX.iter().filter(|r| r.2).count() >= 12);
    assert!(URL_MATRIX.iter().filter(|r| !r.2).count() >= 25);
}

#[test]
fn every_constant_route_and_type_is_in_the_matrix_as_excluded() {
    // The constants and the matrix must not drift: one excluded row per entry of each.
    assert_eq!(EXCLUDED_PATHS.len(), 4);
    assert_eq!(EXCLUDED_TYPES, ["EventSource", "WebSocket", "Media"]);
    for kind in EXCLUDED_TYPES {
        assert!(is_excluded("http://h/x", kind), "{kind}");
    }
}

#[test]
fn the_path_of_a_url_drops_the_authority_the_query_and_the_fragment() {
    for (url, path) in [
        ("http://h:1/a/b?q=1#f", "/a/b"),
        ("http://h:1/a/b#f?q", "/a/b"),
        ("http://h:1", ""),
        ("http://h:1?x", ""),
        ("http://h:1/", "/"),
        ("https://u:p@h/a", "/a"),
        ("/a/b?x", "/a/b"),
        ("a:b/c", "a:b/c"),
        ("1x://h/p", "/p"),
        ("://h/p", "://h/p"),
        ("ht tp://h/p", "ht tp://h/p"),
        ("", ""),
        ("?", ""),
        ("héllo://h/é", "héllo://h/é"),
    ] {
        assert_eq!(url_path(url), path, "{url:?}");
    }
}

#[test]
fn a_redirect_repeats_the_id_and_is_one_entry() {
    let s = InFlight::default();
    s.will_be_sent("S", "7", "http://h/r", "Fetch");
    // The same id again, with the redirect target: still one entry, and its URL is the newest.
    s.will_be_sent("S", "7", "http://h/final", "Fetch");
    assert_eq!(s.listed(), ["http://h/final"]);
    assert_eq!(s.inserted(), 1, "a repeat is not a second request");
    // One end removes it: a counter would be left at 1.
    s.ended("S", "7");
    assert!(s.is_empty());
}

#[test]
fn a_redirect_to_a_stream_leaves_the_set() {
    let s = InFlight::default();
    s.will_be_sent("S", "7", "http://h/r", "Fetch");
    s.will_be_sent("S", "7", "http://h/api/v1/events/ws", "Fetch");
    assert!(s.is_empty(), "{:?}", s.listed());
}

#[test]
fn an_excluded_request_is_never_inserted() {
    let s = InFlight::default();
    s.will_be_sent("S", "1", "http://h/api/v1/cameras/a/live", "Fetch");
    s.will_be_sent("S", "2", "http://h/x", "EventSource");
    assert!(s.is_empty());
    assert_eq!(s.inserted(), 0);
}

#[test]
fn finished_and_failed_remove_only_their_own_id_in_their_own_session() {
    let s = InFlight::default();
    s.will_be_sent("S1", "1", "http://h/a", "Fetch");
    s.will_be_sent("S1", "2", "http://h/b", "Fetch");
    s.will_be_sent("S2", "1", "http://h/c", "Fetch");
    s.ended("S1", "1");
    assert_eq!(s.listed(), ["http://h/b", "http://h/c"]);
    // An id nobody sent, or the other session's id, removes nothing.
    s.ended("S1", "9");
    s.ended("S3", "2");
    assert_eq!(s.listed().len(), 2);
    s.ended("S1", "2");
    s.ended("S2", "1");
    assert!(s.is_empty());
}

#[test]
fn a_detached_session_takes_its_requests_and_only_its_own() {
    let s = InFlight::default();
    s.will_be_sent("S1", "1", "http://h/a", "Fetch");
    s.will_be_sent("S2", "1", "http://h/b", "Fetch");
    s.forget_session("S1");
    assert_eq!(s.listed(), ["http://h/b"]);
    s.forget_session("never-seen");
    assert_eq!(s.listed(), ["http://h/b"]);
    s.forget_session("S2");
    assert!(s.is_empty());
}

#[test]
fn a_listed_url_is_escaped_and_cut_like_every_peer_text() {
    let s = InFlight::default();
    s.will_be_sent(
        "S",
        "1",
        &format!("http://h/{}\u{1b}[31m", "a".repeat(400)),
        "Fetch",
    );
    let listed = s.listed();
    assert_eq!(listed.len(), 1);
    assert!(!listed[0].contains('\u{1b}'));
    assert!(listed[0].ends_with("..."), "{}", listed[0]);
    s.will_be_sent("S", "2", "http://h/\u{1b}[31mred", "Fetch");
    assert!(
        s.listed().iter().any(|u| u.contains("\\u{1b}")),
        "{:?}",
        s.listed()
    );
}

#[test]
fn an_empty_set_lists_nothing() {
    let s = InFlight::default();
    assert!(s.is_empty());
    assert!(s.listed().is_empty());
    assert_eq!(s.inserted(), 0);
}

#[test]
fn the_summary_lists_twenty_then_counts_the_rest() {
    let s = InFlight::default();
    for n in 0..LISTED {
        s.will_be_sent("S", &n.to_string(), &format!("http://h/{n}"), "Fetch");
    }
    assert_eq!(s.summary().len(), LISTED, "exactly the cap: no remark");
    s.will_be_sent("S", "x", "http://h/x", "Fetch");
    let sum = s.summary();
    assert_eq!(sum.len(), LISTED + 1);
    assert_eq!(sum.last().unwrap(), "and 1 more");
    for n in 0..5 {
        s.will_be_sent("S", &format!("y{n}"), "http://h/y", "Fetch");
    }
    assert_eq!(s.summary().last().unwrap(), "and 6 more");
    assert!(InFlight::default().summary().is_empty());
}

/// Past the bound the extra requests are counted, not stored: the set is not empty until as many ends have come,
/// and the summary says how many were not tracked.
#[test]
fn the_set_is_bounded_and_the_overflow_is_counted() {
    let s = InFlight::default();
    for n in 0..MAX_OPEN {
        s.will_be_sent("S", &n.to_string(), "http://h/a", "Fetch");
    }
    assert_eq!(s.listed().len(), MAX_OPEN);
    s.will_be_sent("S", "over1", "http://h/b", "Fetch");
    s.will_be_sent("S", "over2", "http://h/b", "Fetch");
    assert_eq!(
        s.listed().len(),
        MAX_OPEN,
        "nothing is added past the bound"
    );
    assert!(
        s.summary()
            .last()
            .unwrap()
            .contains("2 requests were not tracked")
    );
    // A repeat of a tracked id (a redirect) is an update, not an overflow.
    s.will_be_sent("S", "0", "http://h/c", "Fetch");
    assert_eq!(
        s.summary()
            .iter()
            .filter(|l| l.contains("not tracked"))
            .count(),
        1
    );
    assert_eq!(s.inserted(), u64::try_from(MAX_OPEN).unwrap());
    // Everything tracked ends, and so do the two that were not: the overflow is sticky for the session.
    for n in 0..MAX_OPEN {
        s.ended("S", &n.to_string());
    }
    s.ended("S", "over1");
    s.ended("S", "over2");
    assert!(!s.is_empty(), "the set cannot say the untracked ones ended");
    assert!(s.summary().last().unwrap().contains("overflowed"));
    // Another session is unaffected; the detach clears this one.
    s.will_be_sent("T", "1", "http://h/t", "Fetch");
    s.forget_session("S");
    assert_eq!(s.listed(), ["http://h/t"]);
    s.ended("T", "1");
    assert!(s.is_empty());
}

// ---- Adversary round 2 (#494): the overflow count is not keyed, so ends and detaches that do not belong to
// an over-the-cap request must not move it. Each test fills the set to the cap with one session, then pushes
// one request past it, so one real request is untracked and still in flight.

fn full_plus_one(s: &InFlight, session: &str) {
    for n in 0..MAX_OPEN {
        s.will_be_sent(session, &format!("t{n}"), "http://127.0.0.1:1/a", "Fetch");
    }
    s.will_be_sent(session, "over", "http://127.0.0.1:1/over", "Fetch");
    for n in 0..MAX_OPEN {
        s.ended(session, &format!("t{n}"));
    }
}

/// The end of an **excluded** request (an `EventSource` that closes: its id was never inserted) is not the end
/// of the over-the-cap request; the set must stay non-empty until `over` itself ends.
#[test]
fn the_end_of_an_excluded_request_does_not_cancel_an_untracked_one() {
    let s = InFlight::default();
    full_plus_one(&s, "S");
    assert!(!s.is_empty(), "`over` is still in flight");
    s.will_be_sent(
        "S",
        "es",
        "http://127.0.0.1:1/api/v1/events/ws",
        "EventSource",
    );
    s.ended("S", "es");
    assert!(
        !s.is_empty(),
        "an EventSource's end emptied the set while `over` is still in flight: {:?}",
        s.summary()
    );
}

/// The end of a request that was redirected to a stream (removed from the set by the repeat of
/// `requestWillBeSent`) is likewise not an over-the-cap request's end.
#[test]
fn the_end_of_a_request_redirected_to_a_stream_does_not_cancel_an_untracked_one() {
    let s = InFlight::default();
    full_plus_one(&s, "S");
    s.will_be_sent("S", "r", "http://127.0.0.1:1/r", "Fetch");
    s.will_be_sent("S", "r", "http://127.0.0.1:1/api/v1/ws", "Fetch");
    s.ended("S", "r");
    assert!(
        !s.is_empty(),
        "a redirected stream's end emptied the set while `over` is still in flight: {:?}",
        s.summary()
    );
}

/// A target that detaches takes its requests with it (the module's own rule), the over-the-cap ones included:
/// their ends never arrive, so a count that survives the detach holds every later wait to its guard.
#[test]
fn a_detached_session_takes_its_untracked_requests_with_it() {
    let s = InFlight::default();
    full_plus_one(&s, "popup");
    s.forget_session("popup");
    assert!(
        s.is_empty(),
        "the popup is gone but the set is not empty for ever: {:?}",
        s.summary()
    );
}
