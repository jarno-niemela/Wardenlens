//! The Users page (#880, ADR 0020 sections 4 and 5), through the real bundle in a real Chrome and the real
//! `wardenlens-api` routes over the fake world. Loopback only, an ephemeral port, no sleeps: every wait is a condition on
//! the page. Run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;
mod hooked;

use std::time::Duration;

use common::{press, press_enter};
use hooked::{
    LIST_AGAIN, add_rule, assert_layout, eval, expire, fill, give_up_held, kept, location,
    log_in_apart, log_in_at, ready, rule, sent, start, stop_clock, tap, text, with,
};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, password};

const PAGE: &str = "/settings/users";
const USERS: &str = "/api/v1/users";
const BEN: &str = "/api/v1/users/2";
const BEN_PASSWORD: &str = "/api/v1/users/2/password";
const VERIFY: &str = "/api/v1/session/verify";
/// The hang guard of a test that takes ten shots (TEST-5).
const MATRIX_GUARD: Duration = Duration::from_secs(600);

fn world() -> World {
    World::new()
        .with_user("root", Role::Admin)
        .unwrap()
        .with_user("ben", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

/// The page of an admin who has just logged in, so the page has the token of a check.
async fn open_page(f: &Fixture) {
    log_in_at(f, PAGE, "root", "settings").await;
    f.wait_for("document.querySelectorAll('#users-list > li').length > 0")
        .await
        .unwrap();
}

/// The same page loaded again: a page that has no token.
async fn open_without_check(f: &Fixture) {
    open_page(f).await;
    f.open(PAGE).await.unwrap();
    f.wait_for("document.querySelectorAll('#users-list > li').length > 0")
        .await
        .unwrap();
}

fn button(user: &str, name: &str) -> String {
    format!("[data-user='{user}'] button[aria-label='{name}: {user}']")
}

/// Waits for the step of the dialog; `idle` is a closed one.
async fn step(f: &Fixture, step: &str) {
    let open = step != "idle";
    f.wait_for(&format!("(() => {{ const d = document.getElementById('users-dialog'); return d.dataset.step === '{step}' && d.open === {open}; }})()"))
        .await
        .unwrap();
}

async fn wait_active(f: &Fixture, id: &str) {
    f.wait_for(&format!("document.activeElement?.id === '{id}'"))
        .await
        .unwrap();
}

/// What the page says that it did. The dialog is closed and the keyboard is there.
async fn done(f: &Fixture) -> String {
    step(f, "idle").await;
    wait_active(f, "users-done").await;
    text(f, "#users-done").await
}

/// Enters the password of the admin in the dialog.
async fn confirm_with(f: &Fixture, secret: &str) {
    step(f, "confirming").await;
    fill(f, "users-password", secret).await;
    tap(f, "#users-confirm").await;
}

/// The generated password of the open dialog, closed afterwards.
async fn take_password(f: &Fixture) -> String {
    step(f, "password").await;
    let made = eval(f, "document.getElementById('users-generated').value").await;
    tap(f, "#users-confirm").await;
    step(f, "idle").await;
    made.as_str().unwrap().to_owned()
}

/// `name role disabled must_change` of every user in the store.
fn stored(f: &Fixture) -> Vec<String> {
    let line = |(name, role, disabled, must_change): (String, Role, bool, bool)| {
        format!("{name} {} {disabled} {must_change}", role.as_str())
    };
    f.world().users().into_iter().map(line).collect()
}

/// The lines of the card of `user`.
async fn card(f: &Fixture, user: &str) -> String {
    text(f, &format!("[data-user='{user}']")).await
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_admin_finds_the_page_in_the_settings_and_a_viewer_does_not() {
    with(world(), async |f| {
        log_in_at(f, "/settings", "root", "settings").await;
        tap(f, "#settings-manage-users").await;
        f.wait_for("document.querySelectorAll('#users-list > li').length === 2").await.unwrap();
        assert_eq!(location(f).await, PAGE);
        let ben = card(f, "ben").await;
        for line in ["Viewer", "Not signed in anywhere", "2026-01-15 12:00:00 UTC"] {
            assert!(ben.contains(line), "{ben}");
        }
        // No words about what nobody has yet.
        assert!(!text(f, "main").await.to_lowercase().contains("passkey"));
        // The own row says why it has no buttons, and leads to the own password.
        let root = card(f, "root").await;
        assert!(root.contains("This is you, and you are the only admin."), "{root}");
        assert_eq!(eval(f, "document.querySelectorAll(\"[data-user='root'] button\").length").await, 0);
        tap(f, "[data-user='root'] a").await;
        f.wait_for("!!document.getElementById('own-password-form')").await.unwrap();
        tap(f, "#logout-button").await;
        ready(f, "login").await;

        hooked::log_in(f, "ben", password()).await;
        ready(f, "settings").await;
        f.open("/settings").await.unwrap();
        ready(f, "settings").await;
        assert_eq!(eval(f, "document.querySelectorAll('#settings-users, #settings-manage-users').length").await, 0);
        assert_eq!(eval(f, "document.querySelectorAll('#settings-index a').length === document.querySelectorAll('.settings-part').length").await, true);
        f.open(PAGE).await.unwrap();
        ready(f, "settings").await;
        assert_eq!(text(f, "#users-notice").await, "Only an admin can see and change the users.");
        assert_eq!(eval(f, "document.querySelectorAll('#users-list, #users-add').length").await, 0);
        assert_eq!(sent(f, "GET", USERS).await, []);
        // The page hides nothing that the server would give.
        let status = f.page().evaluate_awaited("fetch('/api/v1/users').then((r) => r.status)").await.unwrap();
        assert_eq!(status, 403);
    })
    .await;
}

/// The name is checked before anything is asked; the password is shown once and lets the new user in, who has to choose
/// their own.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_new_user_gets_a_password_that_is_shown_once() {
    with(world(), async |f| {
        open_page(f).await;
        for (name, part) in [
            ("", "Enter a name"),
            ("Carol", "small letters"),
            ("carol lee", "Use only"),
        ] {
            fill(f, "users-add-name", name).await;
            tap(f, "#users-add-submit").await;
            f.wait_for(&format!(
                "document.getElementById('users-add-error')?.textContent.includes('{part}')"
            ))
            .await
            .unwrap();
            wait_active(f, "users-add-name").await;
        }
        assert_eq!(sent(f, "POST", USERS).await, []);
        // A name that is taken: the text stays, to be changed.
        fill(f, "users-add-name", "ben").await;
        tap(f, "#users-add-submit").await;
        step(f, "failed").await;
        assert!(
            text(f, "#users-dialog")
                .await
                .contains("There is already a user ben.")
        );
        tap(f, "#users-cancel").await;
        step(f, "idle").await;
        assert_eq!(
            eval(f, "document.getElementById('users-add-name').value").await,
            "ben"
        );

        fill(f, "users-add-name", " carol ").await;
        tap(f, "#users-add input[value='Admin']").await;
        tap(f, "#users-add-submit").await;
        let made = take_password(f).await;
        assert_eq!(done(f).await, "carol is added.");
        assert_eq!(made.len(), 23, "{made}");
        let body = json!({ "name": "carol", "role": "admin" });
        assert_eq!(sent(f, "POST", USERS).await.pop().unwrap(), (body, true));
        assert_eq!(
            eval(f, "document.getElementById('users-add-name').value").await,
            ""
        );
        assert_eq!(stored(f)[2], "carol admin false true");
        f.wait_for("document.querySelectorAll('#users-list > li').length === 3")
            .await
            .unwrap();
        assert!(card(f, "carol").await.contains("Made for the user"));
        // It was shown once.
        assert!(!kept(f).await.contains(&made));
        assert_eq!(log_in_apart(f, "carol", &made).await, 200);
    })
    .await;
}

/// The question about ben for the button `name`. Enter alone does nothing, and the keyboard is back at the button.
async fn ask_and_say_no(f: &Fixture, name: &str, title: &str) {
    let button = button("ben", name);
    tap(f, &button).await;
    step(f, "asking").await;
    assert_eq!(text(f, "#users-dialog-title").await, title);
    assert!(text(f, "#users-dialog p").await.contains("ben"));
    wait_active(f, "users-cancel").await;
    press_enter(&f.page()).await;
    step(f, "idle").await;
    let back = format!(
        "document.activeElement === document.querySelector({})",
        json!(button)
    );
    f.wait_for(&back).await.unwrap();
}

/// Each change: the question names the user, no does nothing, yes does it once, and the list shows it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn each_change_asks_first_and_does_what_it_says() {
    with(world(), async |f| {
        open_page(f).await;
        for (name, title, method, path, body, said, after) in [
            (
                "Make admin",
                "Make ben an admin?",
                "PATCH",
                BEN,
                json!({ "role": "admin" }),
                "ben is an admin now.",
                Some("ben admin false false"),
            ),
            (
                "Make viewer",
                "Make ben a viewer?",
                "PATCH",
                BEN,
                json!({ "role": "viewer" }),
                "ben is a viewer now.",
                Some("ben viewer false false"),
            ),
            (
                "Disable",
                "Disable ben?",
                "PATCH",
                BEN,
                json!({ "disabled": true }),
                "ben is disabled.",
                Some("ben viewer true false"),
            ),
            (
                "Enable",
                "",
                "PATCH",
                BEN,
                json!({ "disabled": false }),
                "ben can sign in again.",
                Some("ben viewer false false"),
            ),
            (
                "Delete",
                "Delete ben?",
                "DELETE",
                BEN,
                Value::Null,
                "ben is deleted.",
                None,
            ),
        ] {
            let before = stored(f);
            let asked = sent(f, method, path).await.len();
            if !title.is_empty() {
                ask_and_say_no(f, name, title).await;
                assert_eq!(stored(f), before);
                assert_eq!(sent(f, method, path).await.len(), asked);
            }
            tap(f, &button("ben", name)).await;
            if !title.is_empty() {
                step(f, "asking").await;
                tap(f, "#users-confirm").await;
            }
            assert_eq!(done(f).await, said);
            let requests = sent(f, method, path).await;
            assert_eq!(requests.len(), asked + 1, "{name}: once");
            assert_eq!(requests[asked], (body, true));
            assert_eq!(stored(f).get(1).map(String::as_str), after);
            let n = 1 + usize::from(after.is_some());
            f.wait_for(&format!(
                "document.querySelectorAll('#users-list > li').length === {n}"
            ))
            .await
            .unwrap();
        }
    })
    .await;
}

/// A page without a check asks for the password and goes on with the action, once. A wrong password asks again.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn without_a_check_the_password_is_asked_and_the_action_goes_on_once() {
    with(world(), async |f| {
        open_without_check(f).await;
        tap(f, &button("ben", "Delete")).await;
        step(f, "asking").await;
        tap(f, "#users-confirm").await;
        step(f, "confirming").await;
        wait_active(f, "users-password").await;
        assert!(text(f, "#users-dialog").await.contains("again to delete ben."));
        assert_eq!(sent(f, "DELETE", BEN).await, []);
        // Nothing entered: nothing sent.
        tap(f, "#users-confirm").await;
        f.wait_for("document.getElementById('users-password-error')?.textContent === 'Enter your password.'").await.unwrap();
        assert_eq!(sent(f, "POST", VERIFY).await, []);

        confirm_with(f, "not my password").await;
        f.wait_for("document.getElementById('users-password-error')?.textContent === 'That is not your current password. Try again.'").await.unwrap();
        wait_active(f, "users-password").await;
        assert_eq!(eval(f, "document.getElementById('users-password').value").await, "");
        assert_eq!(stored(f).len(), 2);

        let mut wait = rule("answer", "POST", VERIFY, 429, &json!({ "error": "too_many_attempts" }));
        wait["retry"] = json!("60");
        add_rule(f, &wait).await;
        confirm_with(f, password()).await;
        f.wait_for("document.getElementById('users-password-error')?.textContent === 'Too many wrong passwords. Try again in 1 minute.'").await.unwrap();

        confirm_with(f, password()).await;
        assert_eq!(done(f).await, "ben is deleted.");
        assert_eq!(sent(f, "DELETE", BEN).await, [(Value::Null, true)]);
        assert_eq!(stored(f).len(), 1);
        assert!(!kept(f).await.contains(password()));
        // The check counts for the next one.
        fill(f, "users-add-name", "carol").await;
        tap(f, "#users-add-submit").await;
        take_password(f).await;
        assert_eq!(sent(f, "POST", VERIFY).await.len(), 3);
    })
    .await;
}

/// The page thinks that its check still counts and the server says no: the password is asked, and the action goes on.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_check_that_is_too_old_is_asked_for_and_the_action_goes_on() {
    with(world(), async |f| {
        open_page(f).await;
        add_rule(
            f,
            &rule(
                "answer",
                "PATCH",
                BEN,
                403,
                &json!({ "error": "fresh_check_required" }),
            ),
        )
        .await;
        tap(f, &button("ben", "Disable")).await;
        step(f, "asking").await;
        tap(f, "#users-confirm").await;
        confirm_with(f, password()).await;
        assert_eq!(done(f).await, "ben is disabled.");
        let body = json!({ "disabled": true });
        assert_eq!(
            sent(f, "PATCH", BEN).await,
            [(body.clone(), true), (body, true)]
        );
        assert_eq!(stored(f)[1], "ben viewer true false");
        // Cancelled at the password: the old token is forgotten, so the next action asks at once.
        add_rule(
            f,
            &rule(
                "answer",
                "PATCH",
                BEN,
                403,
                &json!({ "error": "fresh_check_required" }),
            ),
        )
        .await;
        tap(f, &button("ben", "Enable")).await;
        step(f, "confirming").await;
        tap(f, "#users-cancel").await;
        step(f, "idle").await;
        tap(f, &button("ben", "Enable")).await;
        step(f, "confirming").await;
        assert_eq!(sent(f, "PATCH", BEN).await.len(), 3);
    })
    .await;
}

/// Cancel while the password is on its way, by the button or by Escape: the action never goes out. The same for a page that
/// is left.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_cancelled_check_does_not_go_on() {
    for way in ["button", "escape", "leave"] {
        with(world(), async |f| {
            open_without_check(f).await;
            add_rule(f, &rule("hold", "POST", VERIFY, 0, &Value::Null)).await;
            tap(f, &button("ben", "Delete")).await;
            step(f, "asking").await;
            tap(f, "#users-confirm").await;
            confirm_with(f, password()).await;
            f.wait_for("wl.held.length === 1").await.unwrap();
            step(f, "checking").await;
            match way {
                "button" => tap(f, "#users-cancel").await,
                "escape" => press(&f.page(), "Escape", 27, false).await,
                _ => {
                    // The links are out of reach behind the dialog; the browser's own way back is not.
                    eval(f, "(() => { history.pushState(null, '', '/settings'); dispatchEvent(new PopStateEvent('popstate')); return true; })()").await;
                }
            }
            if way == "leave" {
                f.wait_for("!document.getElementById('users-page')").await.unwrap();
            } else {
                step(f, "idle").await;
            }
            eval(f, "wl.release()").await;
            // The answer has arrived when the server has it in its log and the page had its turn.
            f.world().wait_for_path_requests(VERIFY, 1).await;
            f.page().evaluate_awaited("fetch('/api/v1/health').then((r) => r.text())").await.unwrap();
            common::two_frames(&f.page()).await;
            assert_eq!(sent(f, "DELETE", BEN).await, [], "{way}");
            assert_eq!(stored(f).len(), 2, "{way}");
        })
        .await;
    }
}

/// The login of the admin ended while the password was asked: the login shows, and nothing was done.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_login_that_ended_meanwhile_leads_to_the_login_and_does_nothing() {
    with(world(), async |f| {
        open_without_check(f).await;
        tap(f, &button("ben", "Delete")).await;
        step(f, "asking").await;
        tap(f, "#users-confirm").await;
        step(f, "confirming").await;
        f.world().end_sessions();
        confirm_with(f, password()).await;
        ready(f, "login").await;
        assert_eq!(location(f).await, "/login?next=%2Fsettings%2Fusers");
        assert_eq!(sent(f, "DELETE", BEN).await, []);
        assert_eq!(stored(f).len(), 2);
        // After the login the page is there again, with nothing waiting.
        hooked::log_in(f, "root", password()).await;
        ready(f, "settings").await;
        step(f, "idle").await;
        assert_eq!(stored(f).len(), 2);
    })
    .await;
}

/// The server did it and the answer did not say so: the page says that it may be done, and the list shows it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_lost_answer_is_said_and_the_list_is_read_again() {
    for mode in ["after", "lost"] {
        with(world(), async |f| {
            open_page(f).await;
            let lists = sent(f, "GET", USERS).await.len();
            add_rule(
                f,
                &rule(mode, "DELETE", BEN, 503, &json!({ "error": "unavailable" })),
            )
            .await;
            tap(f, &button("ben", "Delete")).await;
            step(f, "asking").await;
            tap(f, "#users-confirm").await;
            step(f, "unknown").await;
            let said = text(f, "#users-dialog").await;
            assert!(
                said.contains("It may be done all the same: look at the list."),
                "{said}"
            );
            f.wait_for("document.querySelectorAll('#users-list > li').length === 1")
                .await
                .unwrap();
            assert_eq!(sent(f, "GET", USERS).await.len(), lists + 1);
            assert_eq!(sent(f, "DELETE", BEN).await.len(), 1, "{mode}: never twice");
        })
        .await;
    }
}

/// The server was slow, and does it after the page has said that nobody knows: the list is read once more meanwhile.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn what_is_done_late_is_in_the_list_while_the_dialog_is_open() {
    with(world(), async |f| {
        open_page(f).await;
        stop_clock(f).await;
        let lists = sent(f, "GET", USERS).await.len();
        let busy = json!({ "error": "unavailable" });
        add_rule(f, &rule("answer", "PATCH", BEN, 503, &busy)).await;
        tap(f, &button("ben", "Disable")).await;
        step(f, "asking").await;
        tap(f, "#users-confirm").await;
        step(f, "unknown").await;
        f.world().wait_for_path_requests(USERS, lists + 1).await;
        assert!(f.world().set_disabled("ben", true));
        expire(f, LIST_AGAIN).await;
        f.wait_for("document.querySelector(\"[data-user='ben']\").dataset.disabled === 'true'")
            .await
            .unwrap();
        step(f, "unknown").await;
        assert_eq!(sent(f, "GET", USERS).await.len(), lists + 2);
        assert_eq!(sent(f, "PATCH", BEN).await.len(), 1);
    })
    .await;
}

/// A server that never answers: each request is given up and the dialog can be closed. The action goes out once.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn no_request_of_the_page_waits_for_ever() {
    with(world(), async |f| {
        open_without_check(f).await;
        tap(f, "nav a[href='/settings']").await;
        stop_clock(f).await;
        let hold = |method, path| rule("hold", method, path, 0, &Value::Null);
        add_rule(f, &hold("GET", USERS)).await;
        tap(f, "#settings-manage-users").await;
        give_up_held(f).await;
        tap(f, "#users-retry").await;
        add_rule(f, &hold("GET", "/api/v1/users/2/access")).await;
        tap(f, &button("ben", "New password")).await;
        step(f, "asking").await;
        give_up_held(f).await;
        f.wait_for("!!document.querySelector('[data-hook=\"access-failed\"]')")
            .await
            .unwrap();
        add_rule(f, &hold("POST", VERIFY)).await;
        tap(f, "#users-confirm").await;
        confirm_with(f, password()).await;
        step(f, "checking").await;
        give_up_held(f).await;
        step(f, "confirming").await;
        let said = text(f, "#users-password-error").await;
        assert_eq!(
            said,
            "The server did not answer in time. Try again in a moment."
        );
        add_rule(f, &hold("POST", BEN_PASSWORD)).await;
        confirm_with(f, password()).await;
        step(f, "working").await;
        give_up_held(f).await;
        step(f, "unknown").await;
        assert_eq!(sent(f, "POST", BEN_PASSWORD).await.len(), 1);
        press(&f.page(), "Escape", 27, false).await;
        step(f, "idle").await;
    })
    .await;
}

/// The text for a disabled user, what Delete leaves, and a form that a browser never puts into an address.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_dialogs_say_what_a_disabled_user_needs_and_what_delete_leaves() {
    let world = world();
    assert!(world.set_disabled("ben", true));
    with(world, async |f| {
        open_without_check(f).await;
        tap(f, &button("ben", "Delete")).await;
        step(f, "asking").await;
        let said = text(f, "#users-dialog").await;
        assert!(said.contains("Recordings stay."), "{said}");
        tap(f, "#users-cancel").await;
        step(f, "idle").await;
        tap(f, &button("ben", "New password")).await;
        f.wait_for(
            "document.getElementById('users-confirm')?.getAttribute('aria-disabled') === 'false'",
        )
        .await
        .unwrap();
        tap(f, "#users-confirm").await;
        step(f, "confirming").await;
        assert_eq!(
            eval(f, "document.querySelector('#users-dialog form').method").await,
            "post"
        );
        confirm_with(f, password()).await;
        step(f, "password").await;
        let said = text(f, "#users-dialog").await;
        assert!(
            said.contains("sign in only once you enable them again"),
            "{said}"
        );
    })
    .await;
}

/// A new password: the lists of what else lets the user in, the default to keep it, and the password itself.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_new_password_shows_what_else_lets_the_user_in_and_keeps_it_by_default() {
    with(world(), async |f| {
        open_page(f).await;
        let access = "/api/v1/users/2/access";
        let item = |name: &str| json!({ "name": name, "created_at_ms": 1_768_000_000_000_i64, "last_used_at_ms": null });
        for (rule_for_list, tick) in [
            (None, None),
            (Some(rule("answer", "GET", access, 200, &json!({ "passkeys": [item("phone")], "keys": [item("script")] }))), None),
            (Some(rule("answer", "GET", access, 200, &json!({ "passkeys": [item("phone")], "keys": [item("script")] }))), Some("remove-passkeys")),
            (Some(rule("answer", "GET", access, 200, &json!({ "passkeys": [item("phone")], "keys": [item("script")] }))), Some("remove-keys")),
            (Some(rule("answer", "GET", access, 503, &json!({ "error": "unavailable" }))), None),
        ] {
            let listed = rule_for_list.as_ref().is_some_and(|r| r["status"] == 200);
            let failed = rule_for_list.as_ref().is_some_and(|r| r["status"] == 503);
            if let Some(rule) = &rule_for_list {
                add_rule(f, rule).await;
            }
            tap(f, &button("ben", "New password")).await;
            step(f, "asking").await;
            f.wait_for("document.getElementById('users-confirm').getAttribute('aria-disabled') === 'false'").await.unwrap();
            let said = text(f, "#users-dialog").await;
            assert!(said.contains("This cannot be undone."), "{said}");
            assert_eq!(said.contains("phone") && said.contains("script") && said.contains("Added 2026-01-09"), listed);
            assert_eq!(said.contains("could not be read"), failed);
            assert_eq!(said.contains("can also get in"), listed);
            assert_eq!(said.to_lowercase().contains("passkey"), listed || failed, "{said}");
            assert_eq!(eval(f, "document.querySelectorAll('#users-dialog input:checked').length").await, 0);
            if let Some(hook) = tick {
                tap(f, &format!("#users-dialog [data-hook='{hook}']")).await;
            }
            tap(f, "#users-confirm").await;
            let made = take_password(f).await;
            assert_eq!(done(f).await, "ben has a new password.");
            let body = json!({ "remove_passkeys": tick == Some("remove-passkeys"), "revoke_keys": tick == Some("remove-keys") });
            assert_eq!(sent(f, "POST", BEN_PASSWORD).await.pop().unwrap().0, body);
            assert_eq!(log_in_apart(f, "ben", &made).await, 200);
        }
        assert_eq!(log_in_apart(f, "ben", password()).await, 401);
        assert_eq!(stored(f)[1], "ben viewer false true");
    })
    .await;
}

/// Until it is known what else lets the user in, the question cannot be answered with yes.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_new_password_waits_for_the_lists() {
    with(world(), async |f| {
        open_page(f).await;
        add_rule(
            f,
            &rule("hold", "GET", "/api/v1/users/2/access", 0, &Value::Null),
        )
        .await;
        tap(f, &button("ben", "New password")).await;
        step(f, "asking").await;
        tap(f, "#users-confirm").await;
        common::two_frames(&f.page()).await;
        step(f, "asking").await;
        assert_eq!(sent(f, "POST", BEN_PASSWORD).await, []);
        eval(f, "wl.release()").await;
        f.wait_for(
            "document.getElementById('users-confirm').getAttribute('aria-disabled') === 'false'",
        )
        .await
        .unwrap();
        tap(f, "#users-confirm").await;
        take_password(f).await;
    })
    .await;
}

async fn make_password(f: &Fixture) -> String {
    tap(f, &button("ben", "New password")).await;
    step(f, "asking").await;
    f.wait_for(
        "document.getElementById('users-confirm').getAttribute('aria-disabled') === 'false'",
    )
    .await
    .unwrap();
    tap(f, "#users-confirm").await;
    step(f, "password").await;
    let made = eval(f, "document.getElementById('users-generated').value").await;
    made.as_str().unwrap().to_owned()
}

/// Copy works in the click; a browser that refuses, and a page without a clipboard (no HTTPS), select the password and say
/// how to copy it by hand.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_copy_button_copies_or_says_how_to_do_it_by_hand() {
    with(world(), async |f| {
        open_page(f).await;
        for (clipboard, works) in [
            ("{ writeText: async (t) => { wl.copied.push([t, navigator.userActivation.isActive]); } }", true),
            ("{ writeText: async () => { throw new DOMException('no', 'NotAllowedError'); } }", false),
            ("undefined", false),
        ] {
            eval(f, &format!("(() => {{ Object.defineProperty(navigator, 'clipboard', {{ configurable: true, value: {clipboard} }}); return true; }})()")).await;
            let made = make_password(f).await;
            wait_active(f, "users-copy").await;
            tap(f, "#users-copy").await;
            f.wait_for("document.getElementById('users-copied').textContent !== ''").await.unwrap();
            let said = text(f, "#users-copied").await;
            if works {
                assert_eq!(said, "Copied.");
                assert_eq!(eval(f, "wl.copied").await, json!([[made, true]]));
            } else {
                assert!(said.contains("did not allow the copy") && said.contains("selected"), "{said}");
                let selected = eval(f, "(() => { const i = document.getElementById('users-generated'); return [document.activeElement === i, i.value.slice(i.selectionStart, i.selectionEnd)]; })()").await;
                assert_eq!(selected, json!([true, made]));
            }
            tap(f, "#users-confirm").await;
            done(f).await;
        }
    })
    .await;
}

/// No Escape loses a password that is shown once, however often it is pressed. When the page is left or put away, it is gone.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_shown_password_survives_escape_and_is_gone_when_the_page_is_left() {
    with(world(), async |f| {
        open_page(f).await;
        let made = make_password(f).await;
        for _ in 0..4 {
            press(&f.page(), "Escape", 27, false).await;
        }
        common::two_frames(&f.page()).await;
        step(f, "password").await;
        assert_eq!(eval(f, "document.getElementById('users-generated').value").await, json!(made));
        // The browser puts the page away and may bring it back as it was.
        eval(f, "dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }))").await;
        done(f).await;
        assert!(!kept(f).await.contains(&made));

        let made = make_password(f).await;
        eval(f, "(() => { history.pushState(null, '', '/settings'); dispatchEvent(new PopStateEvent('popstate')); return true; })()").await;
        f.wait_for("!document.getElementById('users-page')").await.unwrap();
        assert!(!kept(f).await.contains(&made));
        tap(f, "#settings-manage-users").await;
        f.wait_for("document.querySelectorAll('#users-list > li').length === 2").await.unwrap();
        step(f, "idle").await;
        assert!(!kept(f).await.contains(&made));
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_list_that_cannot_be_read_says_so_and_is_read_again() {
    with(world(), async |f| {
        log_in_at(f, "/settings", "root", "settings").await;
        f.world().answer_503_on(USERS);
        tap(f, "#settings-manage-users").await;
        f.wait_for("!!document.getElementById('users-retry')").await.unwrap();
        assert_eq!(text(f, "#users-notice").await, "Could not read the users.");
        f.world().stop_answering_503_on(USERS);
        tap(f, "#users-retry").await;
        f.wait_for("document.querySelectorAll('#users-list > li').length === 2 && !document.getElementById('users-retry')").await.unwrap();
        assert_eq!(eval(f, "document.getElementById('users-notice').hidden").await, true);
    })
    .await;
}

/// The names for a screen reader, the autofill values, and an action by keyboard alone, which cannot leave the dialog.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_page_has_names_and_works_by_keyboard() {
    with(world(), async |f| {
        open_without_check(f).await;
        assert_eq!(
            eval(f, "[...document.querySelectorAll(\"[data-user='ben'] button\")].map((b) => b.getAttribute('aria-label'))").await,
            json!(["New password: ben", "Make admin: ben", "Disable: ben", "Delete: ben"])
        );
        assert_eq!(
            eval(f, "[...document.querySelectorAll('#users-add input')].map((i) => [i.labels[0].innerText.split(' ')[0], i.autocomplete])").await,
            json!([["Name", "off"], ["Viewer", ""], ["Admin", ""]])
        );
        let page = f.page();
        eval(f, &format!("document.querySelector({}).focus()", json!(button("ben", "Delete")))).await;
        press_enter(&page).await;
        step(f, "asking").await;
        assert_eq!(eval(f, "(() => { const d = document.getElementById('users-dialog'); return [d.matches(':modal'), document.getElementById(d.getAttribute('aria-labelledby')).textContent]; })()").await, json!([true, "Delete ben?"]));
        wait_active(f, "users-cancel").await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, "users-confirm").await;
        press_enter(&page).await;
        step(f, "confirming").await;
        wait_active(f, "users-password").await;
        assert_eq!(
            eval(f, "[...document.querySelectorAll('#users-dialog input')].map((i) => [i.labels[0].textContent, i.type, i.autocomplete, i.value])").await,
            json!([["Username", "text", "username", "root"], ["Your password", "password", "current-password", ""]])
        );
        // Around the dialog and never behind it.
        for _ in 0..8 {
            press(&page, "Tab", 9, false).await;
            let inside = "document.activeElement === document.body || document.getElementById('users-dialog').contains(document.activeElement)";
            assert_eq!(eval(f, inside).await, true);
        }
        tap(f, "#users-password-reveal").await;
        assert_eq!(eval(f, "document.getElementById('users-password').type").await, "text");
        fill(f, "users-password", password()).await;
        eval(f, "document.getElementById('users-password').focus()").await;
        press_enter(&page).await;
        assert_eq!(done(f).await, "ben is deleted.");
        assert_eq!(stored(f), ["root admin false false"]);
    })
    .await;
}

/// Holds the animation frames back while `act` is done, until the dialog is at `step`. So the page is as it is in the moment
/// before the next frame, which a fast user can hit.
async fn before_the_frame(f: &Fixture, act: &str, step: &str) {
    let script = format!(
        r"(async () => {{
            const real = window.requestAnimationFrame;
            window.__held = [];
            window.requestAnimationFrame = (then) => window.__held.push(then);
            const turn = () => new Promise((ok) => {{ const c = new MessageChannel(); c.port1.onmessage = ok; c.port2.postMessage(0); }});
            const end = performance.now() + 15000;
            const d = document.getElementById('users-dialog');
            {act};
            while (!(d.dataset.step === '{step}' && d.open === {open}) && performance.now() < end) {{ await turn(); }}
            await turn();
            window.requestAnimationFrame = real;
            return d.dataset.step === '{step}' && window.__held.length > 0;
        }})()",
        open = step != "idle"
    );
    let is_there = f.page().evaluate_awaited(&script).await.unwrap();
    assert_eq!(is_there, true, "{step}");
}

/// Runs the frames that were held back.
async fn the_frame(f: &Fixture) {
    eval(
        f,
        "window.__held.splice(0).map((then) => then(performance.now())).length",
    )
    .await;
}

/// The page puts the keyboard where the dialog wants it in the next frame: a user who has moved it by then is left there,
/// and one who has not is not forgotten (#991).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_dialog_leaves_the_keyboard_where_a_fast_user_has_moved_it() {
    const ACTIVE: &str = "document.activeElement.id";
    with(world(), async |f| {
        open_page(f).await;
        for is_fast in [true, false] {
            // Loaded again, so that the password is asked.
            f.open(PAGE).await.unwrap();
            f.wait_for("document.querySelectorAll('#users-list > li').length > 0")
                .await
                .unwrap();
            let page = f.page();
            let ask = format!(
                "document.querySelector({}).click()",
                json!(button("ben", "Disable"))
            );
            before_the_frame(f, &ask, "asking").await;
            if is_fast {
                assert_eq!(eval(f, ACTIVE).await, "users-cancel");
                press(&page, "Tab", 9, false).await;
                assert_eq!(eval(f, ACTIVE).await, "users-confirm");
            }
            the_frame(f).await;
            let id = if is_fast {
                "users-confirm"
            } else {
                "users-cancel"
            };
            assert_eq!(eval(f, ACTIVE).await, id);

            // The next step of an open dialog.
            before_the_frame(
                f,
                "document.getElementById('users-confirm').click()",
                "confirming",
            )
            .await;
            if is_fast {
                eval(
                    f,
                    "document.getElementById('users-password-reveal').focus()",
                )
                .await;
            }
            the_frame(f).await;
            let id = if is_fast {
                "users-password-reveal"
            } else {
                "users-password"
            };
            assert_eq!(eval(f, ACTIVE).await, id);

            // The dialog is gone, and what was done is said.
            fill(f, "users-password", password()).await;
            before_the_frame(
                f,
                "document.getElementById('users-confirm').click()",
                "idle",
            )
            .await;
            if is_fast {
                eval(f, "document.getElementById('users-add-name').focus()").await;
            }
            the_frame(f).await;
            let id = if is_fast {
                "users-add-name"
            } else {
                "users-done"
            };
            assert_eq!(eval(f, ACTIVE).await, id);
            assert_eq!(text(f, "#users-done").await, "ben is disabled.");
            assert!(f.world().set_disabled("ben", false));
        }
    })
    .await;
}

/// The list with every kind of user, and the three dialogs that a person reads.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_page_and_its_dialogs_match_their_baselines() {
    tokio::time::timeout(MATRIX_GUARD, async {
        let world = world()
            .with_user("carol", Role::Admin)
            .unwrap()
            .with_user("a-very-long-name-of-32-letters-x", Role::Viewer)
            .unwrap();
        assert!(world.must_change_password("a-very-long-name-of-32-letters-x"));
        assert!(world.set_disabled("carol", true));
        let f = start(world).await;
        f.run(async |f| {
            open_without_check(f).await;
            let baselines = f.baselines().unwrap();
            f.matrix("users", &baselines, async |f, _width, _theme| {
                assert_layout(f, "main").await;
                Ok(())
            })
            .await
            .unwrap();
            tap(f, &button("ben", "Delete")).await;
            step(f, "asking").await;
            wait_active(f, "users-cancel").await;
            f.matrix("users-question", &baselines, async |f, _width, _theme| {
                assert_layout(f, "#users-dialog").await;
                Ok(())
            })
            .await
            .unwrap();
            tap(f, "#users-confirm").await;
            step(f, "confirming").await;
            wait_active(f, "users-password").await;
            f.matrix("users-confirm", &baselines, async |f, _width, _theme| {
                assert_layout(f, "#users-dialog").await;
                Ok(())
            })
            .await
            .unwrap();
            tap(f, "#users-cancel").await;
            step(f, "idle").await;
            // A fixed password, or no shot would be like the last.
            add_rule(f, &rule("answer", "POST", BEN_PASSWORD, 200, &json!({ "password": "0123a-4567b-89cde-fghjk" }))).await;
            tap(f, &button("ben", "New password")).await;
            f.wait_for("document.getElementById('users-confirm')?.getAttribute('aria-disabled') === 'false'").await.unwrap();
            tap(f, "#users-confirm").await;
            confirm_with(f, password()).await;
            step(f, "password").await;
            wait_active(f, "users-copy").await;
            f.matrix("users-password", &baselines, async |f, _width, _theme| {
                assert_layout(f, "#users-dialog").await;
                Ok(())
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
