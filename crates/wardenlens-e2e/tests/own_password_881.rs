//! The page for the own password (#881, ADR 0020 section 4), through the real bundle in a real Chrome and the real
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
    add_rule, assert_layout, eval, fill, give_up_held, kept, location, log_in_apart, log_in_at,
    ready, rule, sent, start, stop_clock, tap, text, with,
};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, password};

const CHANGE: &str = "/api/v1/me/password";
const PASSKEYS: &str = "/api/v1/me/passkeys";
const KEYS: &str = "/api/v1/me/keys";
const SESSION: &str = "/api/v1/session";
const PAGE: &str = "/settings/password";
const NEW: &str = "synthetic words together";
/// The hang guard of a test that takes ten shots (TEST-5).
const MATRIX_GUARD: Duration = Duration::from_secs(600);

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

/// A user whose password an admin generated.
fn generated() -> World {
    let world = world();
    assert!(world.must_change_password("viewer-1"));
    world
}

async fn open_page(f: &Fixture) {
    log_in_at(f, "/settings", "viewer-1", "settings").await;
    tap(f, "#settings-own-password").await;
    f.wait_for("document.getElementById('own-password')?.dataset.state === 'form'")
        .await
        .unwrap();
    assert_eq!(location(f).await, PAGE);
}

async fn fill_in(f: &Fixture, current: &str, new: &str, again: &str) {
    for (id, value) in [("current", current), ("new", new), ("repeat", again)] {
        fill(f, &format!("own-password-{id}"), value).await;
    }
}

/// Sends the form and waits for what it says.
async fn refused(f: &Fixture) -> String {
    tap(f, "#own-password-submit").await;
    f.wait_for("!!document.getElementById('own-password-error') && document.getElementById('own-password-submit').getAttribute('aria-disabled') === 'false'")
        .await
        .unwrap();
    text(f, "#own-password-error").await
}

async fn wait_done(f: &Fixture) {
    f.wait_for("document.getElementById('own-password')?.dataset.state === 'done' && document.activeElement?.id === 'own-password-done'")
        .await
        .unwrap();
}

async fn active(f: &Fixture) -> Value {
    eval(f, "document.activeElement.id").await
}

/// The form is all there is at every address, no other route is asked, and after the change the page goes on where it was,
/// without a new login.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_user_with_a_generated_password_gets_the_form_first_and_goes_on_after_it() {
    with(generated(), async |f| {
        log_in_at(f, "/cameras", "viewer-1", "own-password").await;
        for path in [
            "/cameras",
            "/settings",
            "/settings/users",
            PAGE,
            "/recent",
        ] {
            f.open(path).await.unwrap();
            ready(f, "own-password").await;
            assert_eq!(text(f, "h1").await, "Choose your own password", "{path}");
            assert_eq!(
                eval(f, "document.querySelectorAll('nav, header, a').length").await,
                0
            );
            let asked = eval(f, "[...new Set(wl.sent.map((s) => s.path).filter((p) => p.startsWith('/api/')))].sort()").await;
            assert_eq!(asked, json!([KEYS, PASSKEYS, SESSION]), "{path}");
        }
        f.open("/cameras").await.unwrap();
        ready(f, "own-password").await;
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        ready(f, "cameras").await;
        assert_eq!(location(f).await, "/cameras");
        f.wait_for("document.body.textContent.includes('Garage')")
            .await
            .unwrap();
        assert_eq!(sent(f, "POST", SESSION).await.len(), 0, "no login");
        assert!(!f.world().users()[0].3);
        assert_eq!(f.world().session_count(), 1);
        // And it stays so.
        f.open("/cameras").await.unwrap();
        ready(f, "cameras").await;
    })
    .await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_form_that_comes_first_lets_the_user_sign_out() {
    with(generated(), async |f| {
        log_in_at(f, "/cameras", "viewer-1", "own-password").await;
        // A sign-out that fails is no sign-out: a login that ends later is announced.
        f.world().answer_503_on(SESSION);
        tap(f, "#logout-button").await;
        f.wait_for("!!document.getElementById('logout-error')")
            .await
            .unwrap();
        f.world().stop_answering_503_on(SESSION);
        f.world().end_sessions();
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        ready(f, "login").await;
        assert!(text(f, "#login-ended").await.contains("has ended"));
        hooked::log_in(f, "viewer-1", password()).await;
        ready(f, "own-password").await;
        tap(f, "#logout-button").await;
        ready(f, "login").await;
        assert_eq!(text(f, "#login-ended").await, "");
        assert_eq!(f.world().session_count(), 0);
        // The next login that ends by itself is announced again.
        hooked::log_in(f, "viewer-1", password()).await;
        ready(f, "own-password").await;
        f.world().end_sessions();
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        ready(f, "login").await;
        assert!(text(f, "#login-ended").await.contains("has ended"));
    })
    .await;
}

/// From the settings: the other logins end, this page goes on, the old password is over and the new one works. Neither is
/// anywhere on the page afterwards.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_change_ends_the_other_logins_and_this_page_goes_on() {
    with(world(), async |f| {
        open_page(f).await;
        assert_eq!(log_in_apart(f, "viewer-1", password()).await, 200);
        assert_eq!(f.world().session_count(), 2);
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        wait_done(f).await;
        assert_eq!(f.world().session_count(), 1);
        let body = json!({ "current": password(), "new": NEW, "remove_passkeys": false, "revoke_keys": false });
        assert_eq!(sent(f, "POST", CHANGE).await, [(body, false)]);
        let kept = kept(f).await;
        assert!(!kept.contains(NEW) && !kept.contains(password()), "{kept}");
        assert_eq!(log_in_apart(f, "viewer-1", password()).await, 401);
        assert_eq!(log_in_apart(f, "viewer-1", NEW).await, 200);
        // The same page, with the new session.
        tap(f, "nav a[href='/cameras']").await;
        ready(f, "cameras").await;
        f.wait_for("document.body.textContent.includes('Garage')")
            .await
            .unwrap();
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 1, "one document");
    })
    .await;
}

/// What the form sees itself: nothing is sent, the text says why and the keyboard is in the field.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_form_that_cannot_work_is_not_sent_and_goes_to_the_field() {
    with(world(), async |f| {
        open_page(f).await;
        for (current, new, again, field, part) in [
            ("", NEW, NEW, "current", "current password"),
            (password(), "too-short", "too-short", "new", "at least 12"),
            (
                password(),
                password(),
                password(),
                "new",
                "same as the current",
            ),
            (password(), NEW, "something else", "repeat", "not the same"),
        ] {
            fill_in(f, current, new, again).await;
            let said = refused(f).await;
            assert!(said.contains(part), "{said}");
            assert_eq!(active(f).await, format!("own-password-{field}"));
        }
        assert_eq!(sent(f, "POST", CHANGE).await, []);
    })
    .await;
}

/// The refusals of the server. A wrong password clears its field alone, so the new one is not typed again.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn every_refusal_says_what_to_do_and_the_next_try_works() {
    with(world(), async |f| {
        open_page(f).await;
        fill_in(f, "not my password", NEW, NEW).await;
        // Shown passwords are hidden again when the form goes out.
        tap(f, "#own-password-reveal").await;
        assert_eq!(refused(f).await, "That is not your current password. Try again.");
        assert_eq!(eval(f, "document.querySelectorAll('#own-password-form input[type=password]').length").await, 3);
        assert_eq!(active(f).await, "own-password-current");
        let values = "['current', 'new', 'repeat'].map((n) => document.getElementById(`own-password-${n}`).value)";
        assert_eq!(eval(f, values).await, json!(["", NEW, NEW]));

        let mut wait = rule("answer", "POST", CHANGE, 429, &json!({ "error": "too_many_attempts" }));
        wait["retry"] = json!("840");
        for (rule, part) in [
            (wait, "Too many wrong passwords. Try again in 14 minutes."),
            (rule("answer", "POST", CHANGE, 422, &json!({ "error": "invalid_password" })), "Choose another one."),
            (rule("answer", "POST", CHANGE, 403, &json!({ "error": "csrf_failed" })), "That did not go through. Try again."),
            (rule("answer", "POST", CHANGE, 503, &json!({ "error": "unavailable" })), "The server did not answer in time."),
        ] {
            add_rule(f, &rule).await;
            fill_in(f, password(), NEW, NEW).await;
            let said = refused(f).await;
            assert!(said.contains(part), "{said}");
        }
        // Nothing was changed by any of them.
        assert_eq!(log_in_apart(f, "viewer-1", password()).await, 200);
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        wait_done(f).await;
    })
    .await;
}

const MAYBE: &str = "The server did not answer in time. Your password may already be changed. If you have to sign in again, or the old password is refused, try the new one first.";
const NOTICE: &str = "Your password may have been changed. Try the new one first.";

async fn unavailable(f: &Fixture, mode: &str) {
    let busy = json!({ "error": "unavailable" });
    add_rule(f, &rule(mode, "POST", CHANGE, 503, &busy)).await;
}

/// The change was made, and the answer says `503` or is lost: the page says what may be, goes on with the new session, and
/// the next login says it too, until somebody has logged in.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_change_whose_answer_is_lost_may_have_been_made_and_the_page_goes_on() {
    for mode in ["after", "lost"] {
        with(world(), async |f| {
            open_page(f).await;
            unavailable(f, mode).await;
            fill_in(f, password(), NEW, NEW).await;
            assert_eq!(refused(f).await, MAYBE);
            assert_eq!(sent(f, "POST", CHANGE).await.len(), 1, "{mode}");
            // The new session is the one of the page.
            tap(f, "nav a[href='/cameras']").await;
            ready(f, "cameras").await;
            tap(f, "#logout-button").await;
            ready(f, "login").await;
            assert_eq!(f.world().session_count(), 0);
            assert_eq!(text(f, "#login-notice").await, NOTICE);
            hooked::log_in(f, "viewer-1", password()).await;
            f.wait_for("!!document.getElementById('login-error')")
                .await
                .unwrap();
            assert_eq!(text(f, "#login-notice").await, NOTICE, "still true");
            hooked::log_in(f, "viewer-1", NEW).await;
            ready(f, "cameras").await;
            tap(f, "#logout-button").await;
            ready(f, "login").await;
            assert_eq!(text(f, "#login-notice").await, "", "said once");
        })
        .await;
    }
}

/// The change was made and the browser never got the new cookie: the login shows and says which password to try.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_change_whose_cookie_is_lost_too_leads_to_a_login_that_says_so() {
    with(world(), async |f| {
        open_page(f).await;
        let page = f.page();
        let mut old = page.send("Network.getCookies", json!({})).await.unwrap();
        unavailable(f, "lost").await;
        add_rule(f, &rule("hold", "GET", SESSION, 0, &Value::Null)).await;
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        f.wait_for("wl.held.length === 1").await.unwrap();
        // The cookie of before, as if the answer had not come.
        page.send("Network.clearBrowserCookies", json!({}))
            .await
            .unwrap();
        for cookie in old["cookies"].as_array_mut().unwrap() {
            let cookie = json!({ "name": cookie["name"], "value": cookie["value"], "domain": cookie["domain"], "path": cookie["path"], "httpOnly": cookie["httpOnly"], "secure": cookie["secure"] });
            page.send("Network.setCookie", cookie).await.unwrap();
        }
        eval(f, "wl.release()").await;
        ready(f, "login").await;
        // Beside the line that says why the login is there.
        assert_eq!(text(f, "#login-notice").await, NOTICE);
        assert!(text(f, "#login-ended").await.contains("has ended"));
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 1);
        hooked::log_in(f, "viewer-1", NEW).await;
        ready(f, "settings").await;
        assert_eq!(location(f).await, PAGE);
    })
    .await;
}

/// The old session still works after an answer that says nothing: the change may come late, so that is no "not changed". A
/// later clear answer ends the doubt.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_old_session_that_still_works_is_no_proof_either() {
    with(world(), async |f| {
        open_page(f).await;
        // A clear "no" leaves no doubt.
        fill_in(f, "not my password", NEW, NEW).await;
        refused(f).await;
        tap(f, "#logout-button").await;
        ready(f, "login").await;
        assert_eq!(text(f, "#login-notice").await, "");
        hooked::log_in(f, "viewer-1", password()).await;
        ready(f, "settings").await;
        unavailable(f, "answer").await;
        fill_in(f, password(), NEW, NEW).await;
        assert_eq!(refused(f).await, MAYBE);
        assert_eq!(log_in_apart(f, "viewer-1", password()).await, 200);
        // A refusal says nothing about the change before it.
        fill_in(f, "not my password", NEW, NEW).await;
        refused(f).await;
        tap(f, "#logout-button").await;
        ready(f, "login").await;
        assert_eq!(text(f, "#login-notice").await, NOTICE);
        hooked::log_in(f, "viewer-1", password()).await;
        ready(f, "settings").await;
        unavailable(f, "answer").await;
        fill_in(f, password(), NEW, NEW).await;
        refused(f).await;
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        wait_done(f).await;
        tap(f, "#logout-button").await;
        ready(f, "login").await;
        assert_eq!(text(f, "#login-notice").await, "");
    })
    .await;
}

/// Who has to choose a password first keeps the form while the server asks for it, and goes on when it does not any more.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_form_that_comes_first_stays_until_the_server_has_the_change() {
    with(generated(), async |f| {
        log_in_at(f, "/cameras", "viewer-1", "own-password").await;
        unavailable(f, "answer").await;
        fill_in(f, password(), NEW, NEW).await;
        assert_eq!(refused(f).await, MAYBE);
        ready(f, "own-password").await;
        unavailable(f, "after").await;
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        ready(f, "cameras").await;
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 2);
        // The server does not ask for one any more, but another tab may have chosen it.
        tap(f, "#logout-button").await;
        ready(f, "login").await;
        assert_eq!(text(f, "#login-notice").await, NOTICE);
    })
    .await;
}

/// A server that never answers: each request is given up, the form can be used again, and nothing is sent twice.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn no_request_of_the_page_waits_for_ever() {
    with(generated(), async |f| {
        f.open("/cameras").await.unwrap();
        ready(f, "login").await;
        stop_clock(f).await;
        add_rule(f, &rule("hold", "POST", SESSION, 0, &Value::Null)).await;
        hooked::log_in(f, "viewer-1", password()).await;
        give_up_held(f).await;
        f.wait_for("!!document.getElementById('login-error')")
            .await
            .unwrap();
        assert!(text(f, "#login-error").await.contains("Try again."));
        hooked::log_in(f, "viewer-1", password()).await;
        ready(f, "own-password").await;
        add_rule(f, &rule("hold", "DELETE", SESSION, 0, &Value::Null)).await;
        tap(f, "#logout-button").await;
        give_up_held(f).await;
        f.wait_for("!!document.getElementById('logout-error')")
            .await
            .unwrap();
        add_rule(f, &rule("hold", "POST", CHANGE, 0, &Value::Null)).await;
        add_rule(f, &rule("hold", "GET", SESSION, 0, &Value::Null)).await;
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        give_up_held(f).await;
        f.wait_for("wl.sent.at(-1).path === '/api/v1/session' && wl.sent.at(-1).method === 'GET'")
            .await
            .unwrap();
        give_up_held(f).await;
        f.wait_for("!!document.getElementById('own-password-error')")
            .await
            .unwrap();
        assert_eq!(text(f, "#own-password-error").await, MAYBE);
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 1);
        tap(f, "#own-password-submit").await;
        ready(f, "cameras").await;
        // The lists of the page in the application.
        for path in [PASSKEYS, KEYS] {
            tap(f, "nav a[href='/settings']").await;
            add_rule(f, &rule("hold", "GET", path, 0, &Value::Null)).await;
            tap(f, "#settings-own-password").await;
            give_up_held(f).await;
            f.wait_for("!!document.querySelector('[data-hook=\"access-failed\"]')")
                .await
                .unwrap();
        }
    })
    .await;
}

/// Without the page's own handler a browser would put the fields of a form into the address, if it were not for `post`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_forms_with_a_password_never_go_into_an_address() {
    with(world(), async |f| {
        f.open("/login").await.unwrap();
        ready(f, "login").await;
        let method = "document.querySelector('form').method";
        assert_eq!(eval(f, method).await, "post");
        open_page(f).await;
        assert_eq!(eval(f, method).await, "post");
    })
    .await;
}

/// The login ended meanwhile (an admin made a new password): the login shows, and the way back is kept.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_login_that_ended_meanwhile_leads_to_the_login() {
    with(world(), async |f| {
        open_page(f).await;
        stop_clock(f).await;
        // The question before the login gets no answer at first.
        add_rule(f, &rule("hold", "GET", SESSION, 0, &Value::Null)).await;
        f.world().end_sessions();
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        give_up_held(f).await;
        ready(f, "session-failed").await;
        tap(f, "#session-retry").await;
        ready(f, "login").await;
        assert!(text(f, "#login-ended").await.contains("has ended"));
        assert_eq!(location(f).await, "/login?next=%2Fsettings%2Fpassword");
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 1);
    })
    .await;
}

/// The page is left while the change is under way, another request of the old session is refused, and the page asks for its
/// session. The change is answered first, so a late "no" to that question is about the old session and signs nobody out.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_late_answer_about_the_old_session_does_not_end_the_new_one() {
    with(world(), async |f| {
        open_page(f).await;
        add_rule(f, &rule("hold", "POST", CHANGE, 0, &Value::Null)).await;
        fill_in(f, password(), NEW, NEW).await;
        tap(f, "#own-password-submit").await;
        f.wait_for("wl.held.length === 1").await.unwrap();
        // Another tap sends nothing.
        tap(f, "#own-password-submit").await;
        common::two_frames(&f.page()).await;
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 1);
        let no = json!({ "error": "unauthorized" });
        add_rule(f, &rule("hold", "GET", SESSION, 401, &no)).await;
        add_rule(f, &rule("answer", "GET", "/api/v1/cameras", 401, &no)).await;
        tap(f, "nav a[href='/cameras']").await;
        f.wait_for("wl.held.length === 2").await.unwrap();
        eval(f, "(() => { wl.held.shift()(); return true; })()").await;
        let shown = "document.body.textContent.includes('Garage')";
        f.wait_for(shown).await.unwrap();
        ready(f, "cameras").await;
        eval(f, "wl.release()").await;
        common::two_frames(&f.page()).await;
        ready(f, "cameras").await;
        assert_eq!(location(f).await, "/cameras");
        assert_eq!(eval(f, shown).await, true);
        assert_eq!(f.world().session_count(), 1);
    })
    .await;
}

fn item(name: &str, used: &Value) -> Value {
    json!({ "name": name, "created_at_ms": 1_768_000_000_000_i64, "last_used_at_ms": used })
}

/// Nothing is said while there are none. When there are (#882, #884): name and dates of each, and they stay unless the user
/// ticks the box.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn passkeys_and_keys_are_shown_with_dates_and_stay_unless_the_user_ticks_them() {
    with(world(), async |f| {
        open_page(f).await;
        let words = text(f, "main").await.to_lowercase();
        assert!(!words.contains("passkey") && !words.contains("api key"), "{words}");
        assert_eq!(eval(f, "document.querySelectorAll('.access').length").await, 0);
        for tick in [None, Some("remove-passkeys"), Some("remove-keys")] {
            tap(f, "nav a[href='/cameras']").await;
            ready(f, "cameras").await;
            let phone = item("phone", &json!(1_768_100_000_000_i64));
            add_rule(f, &rule("answer", "GET", PASSKEYS, 200, &json!({ "passkeys": [phone, item("phone", &Value::Null)] }))).await;
            add_rule(f, &rule("answer", "GET", KEYS, 200, &json!({ "keys": [item("script", &Value::Null)] }))).await;
            tap(f, "nav a[href='/settings']").await;
            tap(f, "#settings-own-password").await;
            f.wait_for("!!document.querySelector('[data-hook=\"access\"]')").await.unwrap();
            let lines = eval(f, "[...document.querySelectorAll('.access-list li')].map((l) => l.innerText.replace('\\n', ': '))").await;
            assert_eq!(
                lines,
                json!([
                    "phone: Added 2026-01-09 23:06:40 UTC, last used 2026-01-11 02:53:20 UTC",
                    "phone: Added 2026-01-09 23:06:40 UTC, never used",
                    "script: Added 2026-01-09 23:06:40 UTC, never used",
                ])
            );
            assert_eq!(eval(f, "document.querySelectorAll('.access input:checked').length").await, 0);
            if let Some(hook) = tick {
                tap(f, &format!("[data-hook='{hook}']")).await;
            }
            add_rule(f, &rule("answer", "POST", CHANGE, 422, &json!({ "error": "invalid_password" }))).await;
            fill_in(f, password(), NEW, NEW).await;
            refused(f).await;
            let body = sent(f, "POST", CHANGE).await.pop().unwrap().0;
            let want = json!([tick == Some("remove-passkeys"), tick == Some("remove-keys")]);
            assert_eq!(json!([body["remove_passkeys"], body["revoke_keys"]]), want);
        }
    })
    .await;
}

/// Lists that cannot be read are never passed over in silence, and the password can still be changed.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn lists_that_cannot_be_read_are_said_and_the_form_still_works() {
    for path in [PASSKEYS, KEYS] {
        with(world(), async |f| {
            log_in_at(f, "/settings", "viewer-1", "settings").await;
            f.world().answer_503_on(path);
            tap(f, "#settings-own-password").await;
            f.wait_for("!!document.querySelector('[data-hook=\"access-failed\"]')")
                .await
                .unwrap();
            fill_in(f, password(), NEW, NEW).await;
            tap(f, "#own-password-submit").await;
            wait_done(f).await;
        })
        .await;
    }
}

/// The names a screen reader says, what a password manager reads, and the whole form by keyboard.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_form_has_names_autofill_values_and_works_by_keyboard() {
    with(world(), async |f| {
        open_page(f).await;
        let fields = eval(f, "[...document.querySelectorAll('#own-password-form input')].map((i) => [i.labels[0]?.textContent, i.type, i.autocomplete, i.readOnly, i.name !== ''])").await;
        assert_eq!(
            fields,
            json!([
                ["Username", "text", "username", true, true],
                ["Current password", "password", "current-password", false, true],
                ["New password", "password", "new-password", false, true],
                ["New password again", "password", "new-password", false, true],
            ])
        );
        assert_eq!(eval(f, "document.getElementById('own-password-username').value").await, "viewer-1");
        fill_in(f, password(), NEW, NEW).await;
        let page = f.page();
        eval(f, "document.getElementById('own-password-username').focus()").await;
        let mut order = Vec::new();
        for _ in 0..5 {
            press(&page, "Tab", 9, false).await;
            order.push(active(f).await);
        }
        let want = ["current", "new", "repeat", "reveal", "submit"].map(|n| format!("own-password-{n}"));
        assert_eq!(json!(order), json!(want));
        // The one button shows and hides all three.
        let types = "[...document.querySelectorAll('#own-password-form input')].slice(1).map((i) => i.type).join() + document.getElementById('own-password-reveal').getAttribute('aria-pressed')";
        assert_eq!(eval(f, types).await, "password,password,passwordfalse");
        tap(f, "#own-password-reveal").await;
        assert_eq!(eval(f, types).await, "text,text,texttrue");
        eval(f, "document.getElementById('own-password-new').focus()").await;
        press_enter(&page).await;
        wait_done(f).await;
        assert_eq!(sent(f, "POST", CHANGE).await.len(), 1);
    })
    .await;
}

/// The page in the application and the form that comes first, at every width in both themes.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn both_forms_match_their_baselines() {
    tokio::time::timeout(MATRIX_GUARD, async {
        for (world, path, route, name) in [
            (world(), PAGE, "settings", "own-password"),
            (generated(), "/live", "own-password", "own-password-first"),
        ] {
            let f = start(world).await;
            f.run(async |f| {
                log_in_at(f, path, "viewer-1", route).await;
                let baselines = f.baselines().unwrap();
                f.matrix(name, &baselines, async |f, _width, _theme| {
                    assert_layout(f, "main").await;
                    Ok(())
                })
                .await
                .unwrap();
            })
            .await
            .unwrap();
        }
    })
    .await
    .expect("the test hung");
}
