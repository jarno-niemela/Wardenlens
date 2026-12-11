//! #653: `EventLink` (wasm only) is the one driver of `event_stream::Identity`, and a native test cannot run it, so this pins
//! the wiring by its source: the revoke is decided by `Identity`, never by stopping the link directly, and both pages hand
//! the link the session re-check. The decision itself is tested in `event_stream_tests.rs` and `adv_653_r1.rs`; the browser
//! run is the e2e row of #653.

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
fn the_link_asks_identity_at_every_connect_revoke_and_recheck() {
    let link = source("event_link.rs");
    for (function, call) in [
        ("open", "identity.borrow_mut().on_connect("),
        ("on_revoked", "identity.borrow_mut().on_revoke("),
        ("on_rechecked", "identity.borrow_mut().on_recheck("),
    ] {
        assert!(
            body(&link, function).contains(call),
            "{function} must call {call}"
        );
    }
}

#[test]
fn a_4401_reaches_the_identity_decision_and_does_not_stop_the_link_by_itself() {
    let link = source("event_link.rs");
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
        "(link.recheck)().await",
    ] {
        assert!(revoked.contains(needle), "on_revoked: {needle}");
    }
    let rechecked = body(&link, "on_rechecked");
    for needle in [
        "Recovery::Reconnect => self.open()",
        "Recovery::Ended",
        "Recovery::Backoff",
    ] {
        assert!(rechecked.contains(needle), "on_rechecked: {needle}");
    }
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
