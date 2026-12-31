//! Attacks on the pages of the own password (#881) and of the users (#880): answers that come in another order than the
//! requests, answers that are lost twice, and a password that is shown while it is sent. Loopback only, no sleeps.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;
#[expect(dead_code, reason = "this binary uses some of the helpers")]
mod hooked;

use hooked::{add_rule, eval, fill, log_in_apart, log_in_at, ready, rule, sent, tap, text, with};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, password};

const USERS_PAGE: &str = "/settings/users";
const OWN_PAGE: &str = "/settings/password";
const USERS: &str = "/api/v1/users";
const SESSION: &str = "/api/v1/session";
const VERIFY: &str = "/api/v1/session/verify";
const CHANGE: &str = "/api/v1/me/password";
const NEW: &str = "synthetic new pass 7";

fn world() -> World {
    World::new()
        .with_user("root", Role::Admin)
        .unwrap()
        .with_user("ben", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

async fn step(f: &Fixture, step: &str) {
    f.wait_for(&format!(
        "document.getElementById('users-dialog')?.dataset.step === '{step}'"
    ))
    .await
    .unwrap();
}

async fn send_own_password(f: &Fixture) {
    for (id, value) in [("current", password()), ("new", NEW), ("repeat", NEW)] {
        fill(f, &format!("own-password-{id}"), value).await;
    }
    tap(f, "#own-password-submit").await;
}

/// The answer of a request of the page has had its turn.
async fn settled(f: &Fixture) {
    f.page()
        .evaluate_awaited("fetch('/api/v1/health').then((r) => r.text())")
        .await
        .unwrap();
    common::two_frames(&f.page()).await;
}

/// The first list is slow, and the admin adds a user meanwhile: the form is there before the list. The old list comes last
/// and must not take the place of the new one.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_older_list_does_not_replace_a_newer_one() {
    with(world(), async |f| {
        log_in_at(f, "/settings", "root", "settings").await;
        let user = |id: u32, name: &str, role: &str| {
            json!({ "id": id, "name": name, "role": role, "disabled": false, "created_at_ms": 1_768_000_000_000_i64,
                "must_change_password": false, "password_enabled": true, "passkeys": 0, "active_keys": 0, "active_logins": 0 })
        };
        let old = json!({ "users": [user(1, "root", "admin"), user(2, "ben", "viewer")] });
        add_rule(f, &rule("hold", "GET", USERS, 200, &old)).await;
        tap(f, "#settings-manage-users").await;
        f.wait_for("wl.held.length === 1").await.unwrap();
        fill(f, "users-add-name", "carol").await;
        tap(f, "#users-add-submit").await;
        step(f, "password").await;
        tap(f, "#users-confirm").await;
        let count = "document.querySelectorAll('#users-list > li').length";
        f.wait_for(&format!("{count} === 3")).await.unwrap();
        eval(f, "wl.release()").await;
        settled(f).await;
        assert_eq!(eval(f, count).await, 3, "carol is a user");
    })
    .await;
}

/// The change was made, its answer is lost, and the question for the session is not answered either. The page does not know,
/// and has to say that the new password may count already: else the person goes on with the old one.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_change_that_nobody_can_confirm_is_said_to_be_possible() {
    with(world(), async |f| {
        log_in_at(f, OWN_PAGE, "ben", "settings").await;
        let busy = json!({ "error": "unavailable" });
        add_rule(f, &rule("after", "POST", CHANGE, 503, &busy)).await;
        let mut no = rule("answer", "GET", SESSION, 503, &busy);
        no["times"] = json!(9);
        add_rule(f, &no).await;
        send_own_password(f).await;
        f.wait_for("!!document.getElementById('own-password-error')")
            .await
            .unwrap();
        assert_eq!(log_in_apart(f, "ben", NEW).await, 200, "it was made");
        let said = text(f, "#own-password-error").await;
        assert!(said.contains("may"), "{said}");
    })
    .await;
}

/// The person signed in again in another tab, and the change never reached the server. Another session than before is no
/// proof that the password was changed.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_login_in_another_tab_is_not_taken_for_a_changed_password() {
    with(world(), async |f| {
        log_in_at(f, OWN_PAGE, "ben", "settings").await;
        let body = json!({ "username": "ben", "password": password() }).to_string();
        let again = f.page().evaluate_awaited(&format!("fetch('{SESSION}', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {} }}).then((r) => r.text().then(() => r.status))", json!(body))).await.unwrap();
        assert_eq!(again, 200);
        let busy = json!({ "error": "unavailable" });
        add_rule(f, &rule("answer", "POST", CHANGE, 503, &busy)).await;
        send_own_password(f).await;
        f.wait_for("!!document.getElementById('own-password-error') || !!document.getElementById('own-password-done')").await.unwrap();
        assert_eq!(log_in_apart(f, "ben", password()).await, 200, "the old one still counts");
        assert_eq!(text(f, "#own-password-done").await, "");
    })
    .await;
}

/// A browser may keep what a text field held when its form goes. The login and the own password hide a shown password before
/// they send it (#919).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_password_that_is_asked_again_is_hidden_when_it_is_sent() {
    with(world(), async |f| {
        log_in_at(f, USERS_PAGE, "root", "settings").await;
        f.open(USERS_PAGE).await.unwrap();
        ready(f, "settings").await;
        tap(f, "[data-user='ben'] button[aria-label='Delete: ben']").await;
        step(f, "asking").await;
        tap(f, "#users-confirm").await;
        step(f, "confirming").await;
        fill(f, "users-password", password()).await;
        tap(f, "#users-password-reveal").await;
        add_rule(f, &rule("hold", "POST", VERIFY, 0, &Value::Null)).await;
        eval(
            f,
            "(() => { wl.field = document.getElementById('users-password'); return true; })()",
        )
        .await;
        assert_eq!(eval(f, "wl.field.type").await, "text");
        tap(f, "#users-confirm").await;
        step(f, "checking").await;
        let left = eval(f, "wl.field.type").await;
        // The step comes before the request.
        f.wait_for("wl.held.length === 1").await.unwrap();
        eval(f, "wl.release()").await;
        step(f, "idle").await;
        assert_eq!(sent(f, "DELETE", "/api/v1/users/2").await.len(), 1);
        assert_eq!(left, "password");
    })
    .await;
}
