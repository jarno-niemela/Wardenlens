//! #653: `EventLink` (wasm only) is the one driver of `event_stream::Identity`, and a native test cannot run it, so this pins
//! the wiring by its source: the revoke is decided by `Identity`, never by stopping the link directly, and both pages hand
//! the link the session re-check. What each call passes (the live token read, the connection's own token) is pinned in
//! `adv_653_r2.rs`. The decision itself is tested in `event_stream_tests.rs` and `adv_653_r1.rs`; the browser run is the e2e
//! row of #653.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a missing source file must fail the test loudly"
)]

use std::fs;
use std::path::Path;

fn source(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    fs::read_to_string(&path).expect("a source file of this crate")
}

/// The text of `fn name` up to the next top-level function of the file (an indented `    fn` or a `    /// ` doc starts it).
fn body<'a>(src: &'a str, name: &str) -> &'a str {
    let start = src
        .find(&format!("fn {name}("))
        .expect("the function exists");
    let rest = &src[start..];
    // The next doc comment at method indentation starts the next function; the first character is skipped so a match at 0 is
    // not the function's own doc.
    let next = rest.get(1..).and_then(|tail| tail.find("\n    /// "));
    next.and_then(|i| rest.get(..i.saturating_add(1)))
        .unwrap_or(rest)
}

#[test]
fn a_4401_reaches_the_identity_decision_and_does_not_stop_the_link_by_itself() {
    let link = link_src();
    let closed = body(&link, "on_closed");
    assert!(
        closed.contains("self.on_revoked()"),
        "on_closed hands a 4401 to on_revoked"
    );
    assert!(
        !closed.contains("alive.set(false)") && !closed.contains("on_signed_out"),
        "on_closed must not end the link or the session itself"
    );
    // The two ways the link ends are the verdicts `EndSession` and the re-check's `Ended`; the recheck is awaited.
    let revoked = body(&link, "on_revoked");
    for needle in [
        "Revoke::EndSession",
        "Revoke::Recheck",
        "Revoke::Wait",
        "self.run_recheck()",
    ] {
        assert!(revoked.contains(needle), "on_revoked: {needle}");
    }
    let rechecked = body(&link, "on_rechecked");
    for needle in [
        "Recovery::Reconnect => self.open()",
        "Recovery::ReconnectAfterBackoff => self.reconnect_later(false)",
        "Recovery::Ended",
        "Recovery::Backoff",
    ] {
        assert!(rechecked.contains(needle), "on_rechecked: {needle}");
    }
}

/// Whitespace-free text, so a pin does not depend on rustfmt's line breaks.
fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The text of `arm` in `text` up to `next` (both squashed).
fn between<'a>(text: &'a str, arm: &str, next: &str) -> &'a str {
    let start = text
        .find(arm)
        .expect("the arm exists")
        .saturating_add(arm.len());
    let rest = &text[start..];
    &rest[..rest.find(next).unwrap_or(rest.len())]
}

#[test]
fn a_rechecked_revoke_tells_the_page_the_connection_is_lost_before_the_recheck_runs() {
    let revoked = squash(body(&link_src(), "on_revoked"));
    let arm = between(&revoked, "Revoke::Recheck=>", "Revoke::");
    let waiting = arm
        .find("self.waiting.set(LinkState::Connecting);")
        .expect("waiting is set");
    let state = arm
        .find("(self.on_state)(LinkState::Connecting);")
        .expect("the page is told");
    let run = arm.find("self.run_recheck()").expect("the re-check runs");
    assert!(waiting < state && state < run, "{arm}");
}

fn link_src() -> String {
    source("event_link.rs")
}

#[test]
fn the_recheck_is_raced_against_a_timeout_that_counts_as_failed() {
    let run = squash(body(&link_src(), "run_recheck"));
    for needle in [
        "sleep_ms(RECHECK_TIMEOUT_MS).await;",
        "link.on_rechecked(Recheck::Failed)",
        "!settled.replace(true)",
        "!answered.replace(true)",
    ] {
        assert!(run.contains(needle), "run_recheck: {needle}");
    }
}

#[test]
fn only_an_active_recheck_reopens_the_socket_and_a_failed_one_is_rechecked_again() {
    let rechecked = squash(body(&link_src(), "on_rechecked"));
    let backoff = between(&rechecked, "Recovery::Backoff=>", "Recovery::");
    assert!(
        backoff.contains("self.recheck_later()")
            && !backoff.contains("reconnect_later")
            && !backoff.contains("open()"),
        "Backoff re-runs the re-check: {backoff}"
    );
    let later = squash(body(&link_src(), "recheck_later"));
    for needle in [
        "sleep_ms(delay).await;",
        "if!link.running(){return;}",
        "begin_recheck(now.as_deref())",
        "link.run_recheck()",
    ] {
        assert!(later.contains(needle), "recheck_later: {needle}");
    }
    assert!(
        !later.contains("link.open()"),
        "the socket stays closed until a re-check says Active"
    );
}

#[test]
fn a_token_that_moved_during_the_recheck_reconnects_instead_of_stopping() {
    let rechecked = squash(body(&link_src(), "on_rechecked"));
    let ended = between(&rechecked, "Recovery::Ended=>", "Recovery::");
    let now = ended
        .find("letnow=(self.token_now)();")
        .expect("token read");
    let moved = ended
        .find("identity.borrow().moved_since_recheck(now.as_deref())")
        .expect("the comparison");
    let open = ended.find("self.open();").expect("reconnect");
    let stop = ended.find("self.alive.set(false);").expect("stop");
    assert!(now < moved && moved < open && open < stop, "{ended}");
}

#[test]
fn both_pages_give_the_link_the_session_recheck() {
    for page in ["live.rs", "recent_page.rs"] {
        assert!(
            source(page).contains("Box::pin(recheck_session(session))"),
            "{page} must pass recheck_session"
        );
    }
}
