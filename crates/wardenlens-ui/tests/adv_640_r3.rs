//! #640 round 3 adversary: the session identity the `401` hook uses (`SessionState::after_unauthenticated_from`).

#![expect(
    clippy::expect_used,
    reason = "test code: a fixture that does not parse must fail the test loudly"
)]

use wardenlens_ui::api::types::Bootstrap;
use wardenlens_ui::session::SessionState;

fn boot(user: &str, token: &str) -> Bootstrap {
    serde_json::from_str(&format!(
        r#"{{"user":{{"name":"{user}","role":"viewer"}},"csrf_token":"{token}","environment":"production","idle_expires_at_ms":1,"absolute_expires_at_ms":2,"ui_bundle":null}}"#
    ))
    .expect("bootstrap")
}

fn active(user: &str, token: &str) -> SessionState {
    SessionState::from_bootstrap(Ok(boot(user, token)))
}

#[test]
fn a_late_401_after_a_token_refresh_is_kept_but_the_next_call_ends_the_session() {
    let before = active("ann", "A");
    let captured_before = before.csrf_token();
    let after = before.after_refresh(Some(&boot("ann", "A2")));
    // The residual the doc names: a call started before the refresh does not end it.
    assert_eq!(
        after.after_unauthenticated_from(captured_before.as_deref()),
        after
    );
    // The next call captures the refreshed token, and its own 401 ends the session.
    let captured_next = after.csrf_token();
    assert_eq!(
        after.after_unauthenticated_from(captured_next.as_deref()),
        SessionState::Anonymous
    );
}

#[test]
fn a_late_401_never_ends_a_newer_session_of_another_user_or_the_same_user() {
    let old = active("ann", "OLD");
    let captured = old.csrf_token();
    for newer in [
        active("bob", "NEW"),
        active("ann", "NEW"),
        active("ann", "OLD-"),
    ] {
        assert_eq!(newer.after_unauthenticated_from(captured.as_deref()), newer);
    }
    // Comparison is exact: no prefix, case or whitespace slack.
    for near in ["old", "OLD ", " OLD", "OL", ""] {
        assert_eq!(old.after_unauthenticated_from(Some(near)), old, "{near:?}");
    }
    assert_eq!(
        old.after_unauthenticated_from(Some("OLD")),
        SessionState::Anonymous
    );
}

#[test]
fn ending_is_idempotent_and_a_401_never_signs_anyone_in() {
    let s = active("ann", "T");
    let once = s.after_unauthenticated_from(Some("T"));
    assert_eq!(once, SessionState::Anonymous);
    assert_eq!(
        once.after_unauthenticated_from(Some("T")),
        SessionState::Anonymous
    );
    assert_eq!(
        once.after_unauthenticated_from(None),
        SessionState::Anonymous
    );
    assert!(once.csrf_token().is_none());
}
