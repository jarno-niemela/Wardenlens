//! Attacks on round 2 of the own password (#881): what the page says at the second and third try after a change that nobody
//! could confirm, a question for the session that is never answered, and a first password that another tab has chosen.
//! Loopback only, no sleeps.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;
#[expect(dead_code, reason = "this binary uses some of the helpers")]
mod hooked;

use hooked::{
    LIMIT, add_rule, eval, fill, log_in_apart, log_in_at, ready, rule, sent, stop_clock, tap, text,
    with,
};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, password};

const OWN_PAGE: &str = "/settings/password";
const SESSION: &str = "/api/v1/session";
const CHANGE: &str = "/api/v1/me/password";
const NEW: &str = "synthetic new pass 7";

fn world() -> World {
    World::new()
        .with_user("ben", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

/// Sends the form and gives what it says.
async fn refused(f: &Fixture) -> String {
    for (id, value) in [("current", password()), ("new", NEW), ("repeat", NEW)] {
        fill(f, &format!("own-password-{id}"), value).await;
    }
    tap(f, "#own-password-submit").await;
    f.wait_for("!!document.getElementById('own-password-error') && document.getElementById('own-password-submit').getAttribute('aria-disabled') === 'false'")
        .await
        .unwrap();
    text(f, "#own-password-error").await
}

async fn busy(f: &Fixture, mode: &str, method: &str, path: &str, times: u32) {
    let mut rule = rule(mode, method, path, 503, &json!({ "error": "unavailable" }));
    rule.as_object_mut()
        .unwrap()
        .insert("times".to_owned(), json!(times));
    add_rule(f, &rule).await;
}

/// The change was made and both answers are lost. The person tries again, as the form asks: now the old password is refused
/// because the new one counts. The page knows of the doubt and must not only say "wrong, try again".
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_second_try_after_a_change_in_doubt_still_points_to_the_new_password() {
    with(world(), async |f| {
        log_in_at(f, OWN_PAGE, "ben", "settings").await;
        busy(f, "after", "POST", CHANGE, 1).await;
        busy(f, "answer", "GET", SESSION, 2).await;
        assert!(refused(f).await.contains("may already be changed"));
        assert_eq!(log_in_apart(f, "ben", NEW).await, 200, "it was made");
        eval(f, "(() => { wl.rules = []; return true; })()").await;
        let mut said = refused(f).await;
        if !said.contains("not your current password") {
            said = refused(f).await;
        }
        assert_eq!(
            said,
            "That is not your current password. The new password from your earlier try may already be the current one. If so, sign out and sign in with it."
        );
    })
    .await;
}

/// An action is refused with `401` and the question before the login gets no answer. Every limit passes, and the person must
/// have something else than "Loading".
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_question_before_the_login_does_not_wait_for_ever() {
    with(world(), async |f| {
        log_in_at(f, OWN_PAGE, "ben", "settings").await;
        stop_clock(f).await;
        add_rule(f, &rule("hold", "GET", SESSION, 0, &Value::Null)).await;
        f.world().end_sessions();
        for (id, value) in [("current", password()), ("new", NEW), ("repeat", NEW)] {
            fill(f, &format!("own-password-{id}"), value).await;
        }
        tap(f, "#own-password-submit").await;
        f.wait_for("wl.held.length === 1").await.unwrap();
        eval(f, &format!("wl.expire({LIMIT})")).await;
        f.page()
            .evaluate_awaited("fetch('/api/v1/health').then((r) => r.text())")
            .await
            .unwrap();
        common::two_frames(&f.page()).await;
        let state = "document.getElementById('app-root').dataset.sessionState";
        assert_ne!(eval(f, state).await, "loading");
    })
    .await;
}

/// Two tabs show the form for a generated password. The other one chose a password; the change of this one never reached the
/// server. That the server asks for none any more does not prove that this one was made.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_first_password_chosen_in_another_tab_leaves_the_doubt() {
    let world = world();
    assert!(world.must_change_password("ben"));
    with(world, async |f| {
        log_in_at(f, "/cameras", "ben", "own-password").await;
        let other = json!({ "current": password(), "new": "synthetic other pass 8", "remove_passkeys": false, "revoke_keys": false }).to_string();
        let status = f.page().evaluate_awaited(&format!("fetch('{SESSION}').then((r) => r.json()).then((s) => fetch('{CHANGE}', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json', 'X-Wardenlens-Csrf': s.csrf_token }}, body: {} }})).then((r) => r.text().then(() => r.status))", json!(other))).await.unwrap();
        assert_eq!(status, 200);
        busy(f, "answer", "POST", CHANGE, 1).await;
        for (id, value) in [("current", password()), ("new", NEW), ("repeat", NEW)] {
            fill(f, &format!("own-password-{id}"), value).await;
        }
        tap(f, "#own-password-submit").await;
        ready(f, "cameras").await;
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 2);
        assert_eq!(log_in_apart(f, "ben", NEW).await, 401, "it was not made");
        tap(f, "#logout-button").await;
        ready(f, "login").await;
        assert_ne!(text(f, "#login-notice").await, "");
    })
    .await;
}
