//! #653 round 2 adversary: the event socket's session identity (ADR 0007 W2b).
//!
//! Two parts. The source pins of `tests/event_link_wiring.rs` check that `open`, `on_revoked` and `on_rechecked` *call*
//! `Identity`, but not *what they pass*: `on_revoke(None)` (the round-1 defect: a revoke after a refresh is ignored and the
//! link stops), `on_connect(None)`, `on_signed_out(None)` (a genuine revoke never ends the session), an `Ended` arm that
//! keeps the link alive, and a page that hands the link a token captured at page creation (the defect #653 was filed for)
//! all pass every test in the crate. The pins below close those gaps. Then a proptest drives `Identity` the way
//! `EventLink` does (one socket at a time, the token read at every connect and revoke) over arbitrary refresh, revoke and
//! re-check sequences, and checks it cannot loop.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::expect_used,
    reason = "test code: a missing source file must fail the test loudly"
)]

use std::fs;
use std::path::Path;

use proptest::prelude::*;
use wardenlens_ui::event_stream::{Identity, Recheck, Recovery, Revoke};

fn source(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name);
    fs::read_to_string(&path).expect("a source file of this crate")
}

/// Whitespace-free text, so a pin does not depend on rustfmt's line breaks.
fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The text of `fn name` up to the next method doc comment (as `event_link_wiring.rs` reads it).
fn body(src: &str, name: &str) -> String {
    let start = src
        .find(&format!("fn {name}("))
        .expect("the function exists");
    let rest = &src[start..];
    let next = rest.get(1..).and_then(|tail| tail.find("\n    /// "));
    squash(
        next.and_then(|i| rest.get(..i.saturating_add(1)))
            .unwrap_or(rest),
    )
}

/// The `match` arm of `body` that starts with `pattern`, up to the next arm of the same match (`Revoke::` / `Recovery::`).
fn arm(body: &str, pattern: &str, next_prefix: &str) -> String {
    let start = body.find(pattern).expect("the arm exists");
    let rest = &body[start.saturating_add(pattern.len())..];
    let end = rest.find(next_prefix).unwrap_or(rest.len());
    rest[..end].to_owned()
}

/// The pages hand the link a *live* read of the session token, not one captured when the page was built: that capture is
/// the defect #653 was filed for (a revoke after a same-user CSRF refresh was ignored).
#[test]
fn adv653r2_both_pages_hand_the_link_a_live_token_read() {
    for page in ["live.rs", "recent_page.rs"] {
        let text = squash(&source(page));
        let at = text
            .find("EventLink::new(")
            .expect("the page builds an EventLink");
        let args = &text[at + "EventLink::new(".len()..];
        assert!(
            args.starts_with("move||session_token(session),"),
            "{page}: the first argument of EventLink::new must be `move || session_token(session)`"
        );
        assert!(
            !text.contains("letopened_under=session_token("),
            "{page}: a token captured at page creation is back"
        );
    }
}

/// `open` records the token as it is at this connect, and `on_revoked` compares the token as it is at the revoke: the two
/// reads `Identity`'s verdict depends on.
#[test]
fn adv653r2_connect_and_revoke_pass_the_token_read_at_that_moment() {
    let link = source("event_link.rs");
    let open = body(&link, "open");
    assert!(
        open.contains("lettoken=(self.token_now)();")
            && open.contains("identity.borrow_mut().on_connect(token.as_deref())"),
        "open must pass the token read at this connect to Identity::on_connect"
    );
    let revoked = body(&link, "on_revoked");
    assert!(
        revoked.contains("letnow=(self.token_now)();")
            && revoked.contains("identity.borrow_mut().on_revoke(now.as_deref())"),
        "on_revoked must pass the token read at the revoke to Identity::on_revoke"
    );
    // The Recheck arm starts the re-check, and the awaited answer is the one handed on (raced against a timeout).
    let recheck = arm(&revoked, "Revoke::Recheck=>", "Revoke::");
    assert!(
        recheck.contains("self.run_recheck()"),
        "the Recheck arm runs the re-check"
    );
    let run = body(&link, "run_recheck");
    assert!(
        run.contains("letresult=(answer.recheck)().await;")
            && run.contains("answer.on_rechecked(result)"),
        "the re-check's own answer reaches on_rechecked"
    );
}

/// `EndSession` ends the session the revoked connection was opened under (not `None`, which `after_unauthenticated_from`
/// ignores for an active session), stops the link and tells the page.
#[test]
fn adv653r2_end_session_hands_on_the_connections_token_and_stops() {
    let link = source("event_link.rs");
    let revoked = body(&link, "on_revoked");
    assert!(
        arm(&revoked, "Revoke::EndSession=>", "Revoke::").starts_with("self.end()"),
        "EndSession calls end"
    );
    let end = body(&link, "end");
    for needle in [
        "self.alive.set(false);",
        "letopened_under=self.identity.borrow().opened_under().map(str::to_owned);",
        "(self.on_signed_out)(opened_under.as_deref());",
        "(self.on_state)(LinkState::SignedOut);",
    ] {
        assert!(end.contains(needle), "end: {needle}");
    }
}

/// A re-check that outlives the page does nothing (`stop` cleared `alive`), and `Ended` stops the link and tells the page.
#[test]
fn adv653r2_a_recheck_answer_after_stop_is_dropped_and_ended_stops_the_link() {
    let link = source("event_link.rs");
    let rechecked = body(&link, "on_rechecked");
    let guard = rechecked
        .find("if!self.alive.get(){return;}")
        .expect("on_rechecked checks alive");
    let decide = rechecked
        .find("on_recheck(")
        .expect("on_rechecked asks Identity");
    assert!(guard < decide, "the alive check comes first");
    let ended = arm(&rechecked, "Recovery::Ended=>", "Recovery::");
    assert!(
        ended.contains("self.alive.set(false);")
            && ended.contains("(self.on_state)(LinkState::SignedOut);"),
        "Ended stops the link and tells the page: {ended}"
    );
}

/// While a stale-token `4401` is being re-checked the socket is closed, but the page is not told: `on_revoked`'s `Recheck`
/// arm calls no `on_state`, so a page that had a snapshot stays `Live` (Live's `data-motion-feed="synced"`, and
/// `MotionLink::synced` stays true, so a listing answered meanwhile drops open events the closed socket is assumed to
/// own) for the whole round trip of `GET_SESSION`, which has no timeout. `EventLink::new`'s docs promise `Connecting`
/// "when a connection is opened or lost".
#[test]
fn adv653r2_a_connection_lost_to_a_rechecked_revoke_is_reported_as_lost() {
    let link = source("event_link.rs");
    let revoked = body(&link, "on_revoked");
    let recheck = arm(&revoked, "Revoke::Recheck=>", "Revoke::");
    assert!(
        recheck.contains("on_state"),
        "the Recheck arm leaves the page showing its last state (Live) over a closed socket: {recheck}"
    );
}

/// One step of the page and its socket, as `EventLink` drives `Identity`.
#[derive(Debug, Clone)]
enum Act {
    /// A CSRF refresh or another sign-in moves the page's token (`None`: the page is signed out).
    Token(Option<u8>),
    /// The open socket is closed with 4401.
    Revoke,
    /// The re-check in flight answers.
    Answer(u8),
}

fn act() -> impl Strategy<Value = Act> {
    prop_oneof![
        prop::option::of(0_u8..4).prop_map(Act::Token),
        Just(Act::Revoke),
        (0_u8..3).prop_map(Act::Answer),
    ]
}

fn token(t: Option<u8>) -> Option<String> {
    t.map(|n| format!("T{n}"))
}

proptest! {
    /// Over any sequence: `Wait` never comes out of the real wiring (one socket at a time, none open during a re-check);
    /// a revoke with no token change since the connect always ends the session; every re-check is paid for by a token
    /// change since the connect, so re-checks cannot outnumber token changes (no loop, no storm); and the link never
    /// connects again after it ended.
    #[test]
    fn adv653r2_identity_driven_like_event_link_cannot_loop(
        first in prop::option::of(0_u8..4),
        acts in prop::collection::vec(act(), 0..60),
    ) {
        let mut id = Identity::new();
        let mut now = token(first);
        id.on_connect(now.as_deref());
        let mut socket_open = true;
        let mut rechecking = false;
        let mut ended = false;
        let mut changed_since_connect = false;
        let mut changes = 0_usize;
        let mut rechecks = 0_usize;
        for a in acts {
            if ended {
                break;
            }
            match a {
                Act::Token(t) => {
                    let t = token(t);
                    if t != now {
                        changes = changes.saturating_add(1);
                        changed_since_connect = true;
                    }
                    now = t;
                }
                Act::Revoke if socket_open => {
                    socket_open = false;
                    let verdict = id.on_revoke(now.as_deref());
                    prop_assert_ne!(verdict, Revoke::Wait);
                    if !changed_since_connect {
                        prop_assert_eq!(verdict, Revoke::EndSession);
                    }
                    match verdict {
                        Revoke::EndSession => ended = true,
                        Revoke::Recheck => {
                            prop_assert!(now.is_some(), "a signed-out page is never re-checked");
                            rechecks = rechecks.saturating_add(1);
                            rechecking = true;
                        }
                        Revoke::Wait => {}
                    }
                }
                Act::Answer(r) if rechecking => {
                    rechecking = false;
                    let result = [Recheck::Active, Recheck::Unauthenticated, Recheck::Failed][usize::from(r)];
                    match id.on_recheck(result) {
                        Recovery::Ended if id.moved_since_recheck(now.as_deref()) => {
                            // A newer token: reconnect under it; that connection's own 4401 decides.
                            id.on_connect(now.as_deref());
                            socket_open = true;
                            changed_since_connect = false;
                        }
                        Recovery::Ended => ended = true,
                        // The re-check failed: it is run again after the backoff, the socket stays closed.
                        Recovery::Backoff => {
                            id.begin_recheck(now.as_deref());
                            rechecking = true;
                        }
                        Recovery::Reconnect | Recovery::ReconnectAfterBackoff => {
                            id.on_connect(now.as_deref());
                            prop_assert_eq!(id.opened_under(), now.as_deref());
                            socket_open = true;
                            changed_since_connect = false;
                        }
                    }
                }
                Act::Revoke | Act::Answer(_) => {}
            }
            prop_assert!(rechecks <= changes, "{} re-checks for {} token changes", rechecks, changes);
        }
    }
}
