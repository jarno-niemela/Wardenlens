//! #653 round 1 adversary: the event socket's session identity (ADR 0007 W2b).
//!
//! `EventLink` is wasm-only, so these rows drive what it drives (adapted in round 2 from the round-1 model, which assumed a
//! `4401` always stops the link): `Identity` decides, `EndSession` stops the link and ends the session with
//! `after_unauthenticated_from(token captured at the connect)`, `Recheck` keeps the link going.

#![expect(
    clippy::expect_used,
    reason = "test code: a fixture that does not parse must fail the test loudly"
)]

use wardenlens_ui::api::types::Bootstrap;
use wardenlens_ui::event_stream::{CloseAction, Identity, Revoke, close_action};
use wardenlens_ui::session::SessionState;

fn boot(user: &str, token: &str) -> Bootstrap {
    serde_json::from_str(&format!(
        r#"{{"user":{{"name":"{user}","role":"viewer"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2,"ui_bundle":null}}"#
    ))
    .expect("bootstrap")
}

/// What the page is left with after the socket opened under `captured` is closed with `4401` while the page holds `now`: the
/// session, and whether the link still runs (a `Recheck` keeps it going: it reconnects, or backs off).
fn after_4401(now: &SessionState, captured: Option<&str>) -> (SessionState, bool) {
    assert_eq!(close_action(4401), CloseAction::SignedOut);
    let mut id = Identity::new();
    id.on_connect(captured);
    match id.on_revoke(now.csrf_token().as_deref()) {
        Revoke::EndSession => (now.after_unauthenticated_from(captured), false),
        Revoke::Recheck | Revoke::Wait => (now.clone(), true),
    }
}

/// ADR 0009 section 3.2: `auth rotate-csrf-key` changes every session's CSRF token while the session itself (the cookie)
/// stays. The page's next unsafe call gets `403 csrf_failed`, the bootstrap is re-fetched (`after_refresh`, same user, so
/// the view and its open socket are kept), and the socket, opened before the rotation, is not reconnected. When that
/// session is then revoked, the server closes the socket with `4401` (W2b). The link stops for good, so the page must
/// end the session (login prompt); it ignores the revoke instead and stays "signed in" with a dead feed.
#[test]
fn adv653_a_revoke_on_a_socket_opened_before_a_same_session_csrf_refresh_shows_the_login_prompt() {
    let before = SessionState::from_bootstrap(Ok(boot("ann", "T1")));
    // The connect reads the token (`token_now`, at `open`).
    let captured_at_connect = before.csrf_token();
    // The key is rotated; the page re-fetches the bootstrap and keeps its view (same user, role, environment).
    let after = before.after_refresh(Some(&boot("ann", "T1-rotated")));
    assert_eq!(
        after.view_key(),
        before.view_key(),
        "the page and its socket survive"
    );
    // The session is revoked; the same socket is closed with 4401.
    let (state, link_runs) = after_4401(&after, captured_at_connect.as_deref());
    assert!(
        state == SessionState::Anonymous || link_runs,
        "the page stays signed in ({}) with a stopped event link: no login prompt, no feed",
        state.name()
    );
}

/// The general shape: whatever a `4401` decides about the session, the page must not be left signed in with a link that
/// never reconnects. Rows: every captured token the per-connect read can hold against a session that is still active.
#[test]
fn adv653_a_4401_never_leaves_an_active_page_with_a_dead_feed() {
    let now = SessionState::from_bootstrap(Ok(boot("ann", "NOW")));
    let mut dead: Vec<&str> = Vec::new();
    for (captured, why) in [
        (Some("NOW"), "the connection's own token"),
        (Some("OLD"), "a connection opened before a refresh"),
    ] {
        let (state, link_runs) = after_4401(&now, captured);
        if matches!(state, SessionState::Active(_)) && !link_runs {
            dead.push(why);
        }
    }
    assert_eq!(
        dead,
        Vec::<&str>::new(),
        "rows that leave the page signed in with a dead feed"
    );
}

/// Kept from the PR's table, as a regression row: a revoke on a connection opened after the refresh ends the session.
#[test]
fn adv653_a_revoke_on_a_socket_reconnected_after_the_refresh_ends_the_session() {
    let after =
        SessionState::from_bootstrap(Ok(boot("ann", "T1"))).after_refresh(Some(&boot("ann", "T2")));
    let (state, _) = after_4401(&after, after.csrf_token().as_deref());
    assert_eq!(state, SessionState::Anonymous);
}
