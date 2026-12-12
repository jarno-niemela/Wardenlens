//! The login page (task #475), through the real Leptos bundle in a real Chrome and the real `wardenlens-api` session routes
//! over a fake world. Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Session, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const WRONG: &str = "not the password";
/// The message of a refused login (`LoginFailure::Refused`): one text for every cause.
const REFUSED: &str = "Sign-in failed. Check the username and password and try again.";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

async fn start() -> Fixture {
    Fixture::start(world(), dist::load_default().unwrap())
        .await
        .unwrap()
}

/// Opens `/login` signed out and waits for the form.
async fn open_login(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
}

/// Types into a field of the login form like a user does (the page reads the `input` event).
async fn type_into(page: &Session, id: &str, value: &str) {
    page.evaluate(&format!(
        "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
    ))
    .await
    .unwrap();
}

/// Fills the form and presses the submit button.
async fn submit(f: &Fixture, user: &str, pass: &str) {
    let page = f.page();
    type_into(&page, "login-username", user).await;
    type_into(&page, "login-password", pass).await;
    click(&page, f.browser().layers(), "#login-submit").await;
}

/// The path and query the browser is at.
async fn location(page: &Session) -> String {
    page.evaluate("location.pathname + location.search")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// The text of the error paragraph, or null when there is none.
async fn error_text(page: &Session) -> serde_json::Value {
    page.evaluate("document.getElementById('login-error')?.textContent ?? null")
        .await
        .unwrap()
}

async fn log_in(f: &Fixture, ready: &str) {
    submit(f, "viewer-1", password()).await;
    f.wait_for(&format!("{READY} === {ready:?}")).await.unwrap();
}

/// A wrong password shows the one error and stays on login with the password field cleared; the right one then lands on
/// Live (the error gone), and logout goes back to login.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_wrong_password_shows_the_error_the_right_one_lands_on_live_and_logout_returns_to_login()
{
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            open_login(f).await;
            assert_eq!(
                error_text(&page).await,
                json!(null),
                "no error before a try"
            );

            submit(f, "viewer-1", WRONG).await;
            f.wait_for("document.getElementById('login-error') !== null")
                .await
                .unwrap();
            assert_eq!(error_text(&page).await, json!(REFUSED));
            assert_eq!(location(&page).await, "/login");
            assert_eq!(
                f.world().session_count(),
                0,
                "a refused login starts no session"
            );
            f.wait_for("document.getElementById('login-password').value === ''")
                .await
                .unwrap();

            log_in(f, "live").await;
            assert_eq!(location(&page).await, "/live");
            assert_eq!(f.world().session_count(), 1);
            assert_eq!(
                page.evaluate("document.getElementById('login-error')")
                    .await
                    .unwrap(),
                json!(null)
            );

            click(&page, f.browser().layers(), "#logout-button").await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            // The page was at /live, so the guard keeps that route for the next login.
            assert_eq!(location(&page).await, "/login?next=%2Flive");
            assert_eq!(f.world().session_count(), 0, "logout ends the session");
            // The old session is gone: the guard sends a fresh visit to /archive back to login.
            f.open("/archive").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(&page).await, "/login?next=%2Farchive");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The password field asks the browser for `current-password` (and is a password field), and after a refused try and a login
/// nothing is in localStorage or sessionStorage and no input holds the password.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_password_field_is_current_password_and_no_browser_storage_holds_anything_after_login()
{
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            open_login(f).await;
            assert_eq!(
                page.evaluate("(() => { const e = document.getElementById('login-password'); return [e.getAttribute('autocomplete'), e.type, e.autocomplete]; })()")
                    .await
                    .unwrap(),
                json!(["current-password", "password", "current-password"])
            );
            assert_eq!(
                page.evaluate("document.getElementById('login-username').getAttribute('autocomplete')").await.unwrap(),
                "username"
            );
            let storage = "[localStorage.length, sessionStorage.length]";
            assert_eq!(page.evaluate(storage).await.unwrap(), json!([0, 0]), "before the login");
            submit(f, "viewer-1", WRONG).await;
            f.wait_for("document.getElementById('login-error') !== null").await.unwrap();
            assert_eq!(page.evaluate(storage).await.unwrap(), json!([0, 0]), "after a refused login");
            log_in(f, "live").await;
            assert_eq!(page.evaluate(storage).await.unwrap(), json!([0, 0]), "after the login");
            // No form field still holds the password (the form is gone after the login, so none does).
            assert_eq!(
                page.evaluate(&format!("[...document.querySelectorAll('input')].some((e) => e.value === {:?})", password()))
                    .await
                    .unwrap(),
                json!(false)
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A `401` from a call a page makes after load (the session ended on the server) returns to `/login?next=<route>`, and a
/// login then lands on that route. One row per page.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_401_from_a_page_call_returns_to_login_with_the_route_and_a_login_returns_to_it() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            open_login(f).await;
            log_in(f, "live").await;
            // (route, the ready value, the page's own element, the action that makes a call, the encoded next)
            let rows = [
                (
                    "/recent",
                    "recent",
                    "document.getElementById('recent-page')",
                    "(() => { const s = document.getElementById('recent-kind'); s.value = 'person'; s.dispatchEvent(new Event('change', { bubbles: true })); })()",
                    "/login?next=%2Frecent",
                ),
                (
                    "/archive",
                    "archive",
                    "document.getElementById('archive-page')",
                    "document.querySelector(\".archive-day[data-date='2026-01-14']\").click()",
                    "/login?next=%2Farchive",
                ),
            ];
            for (route, ready, element, act, login_path) in rows {
                // In the page: signed in, at the route (`open` navigates fully, so the page loads signed in; the 401 then comes from the call the action makes, not from the load).
                f.open(route).await.unwrap();
                f.wait_for(&format!("{READY} === {ready:?} && {element} !== null")).await.unwrap();
                assert_eq!(f.world().end_sessions(), 1, "{route}: one session to end");
                page.evaluate(act).await.unwrap();
                f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
                assert_eq!(location(&page).await, login_path, "{route}");
                assert_eq!(f.world().session_count(), 0);
                log_in(f, ready).await;
                assert_eq!(location(&page).await, route, "{route}: back where it was");
                assert_eq!(f.world().session_count(), 1);
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A `401` from the preferences call alone, while the camera list answers, still ends the session: Live goes to
/// `/login?next=%2Flive` (#640). The fake world refuses only that one path.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_401_from_the_preferences_call_alone_returns_to_login_with_the_live_route() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            open_login(f).await;
            log_in(f, "live").await;
            f.world().answer_401_on("/api/v1/me/preferences");
            // A full load of Live: signed in, so the cameras answer; only the preferences are refused. Only the requests
            // this load makes count (the login already loaded the camera list once).
            let before = f.world().requests().len();
            let cameras_before = f
                .world()
                .requests()
                .iter()
                .filter(|r| r.split('?').next() == Some("/api/v1/cameras"))
                .count();
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(&page).await, "/login?next=%2Flive");
            // The login shows on the preferences' `401`; the camera request goes out
            // beside it and may reach the server after the login shows, so wait on the log (event-driven, under the hang guard) before reading it.
            f.world()
                .wait_for_path_requests("/api/v1/cameras", cameras_before + 1)
                .await;
            let all = f.world().requests();
            let after = &all[before.min(all.len())..];
            // The cameras are not switched, so the list was asked and answered; the preferences were asked and refused.
            // Both came from the load that met the `401`, so the session ended on the preferences alone.
            for path in ["/api/v1/cameras", "/api/v1/me/preferences"] {
                assert!(
                    after.iter().any(|r| r.split('?').next() == Some(path)),
                    "{path} was not asked by the load: {after:?}"
                );
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Asserts the login page's layout at `width`: the viewport, no overflow, both inputs labelled, and every control a 44x44 CSS px touch target
/// (the check the Archive and Recent tests make).
async fn layout(f: &Fixture, width: u32) {
    let got = f
        .page()
        .evaluate(&format!(
            "(() => {{ const r = (s) => document.querySelector(s).getBoundingClientRect(); const form = r('#login-form'); return {{ width: innerWidth === {width}, noOverflow: document.documentElement.scrollWidth <= innerWidth && form.left >= -0.5 && form.right <= innerWidth + 0.5, labelled: document.getElementById('login-username').labels.length === 1 && document.getElementById('login-password').labels.length === 1, targets: [...document.querySelectorAll('#login-form input, #login-form button, #login-form a')].length === 3 && [...document.querySelectorAll('#login-form input, #login-form button, #login-form a')].every((c) => {{ const b = c.getBoundingClientRect(); return b.height >= 44 && b.width >= 44; }}) }}; }})()"
        ))
        .await
        .unwrap();
    assert_eq!(
        got,
        json!({ "width": true, "noOverflow": true, "labelled": true, "targets": true }),
        "the login page at {width} px"
    );
}

/// The login page at every width and theme (`login.<width>.<theme>`, ADR 0011 sections 6 and 7), empty and with the refusal
/// shown. `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_login_page_shots_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open_login(f).await;
            let baselines = f.baselines().unwrap();
            f.matrix("login", &baselines, async |f, width, _theme| {
                f.wait_for(&format!(
                    "{READY} === 'login' && document.getElementById('login-error') === null"
                ))
                .await?;
                layout(f, width).await;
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

/// The same with the refusal shown (`login-error.<width>.<theme>`).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_login_error_page_shots_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open_login(f).await;
            let baselines = f.baselines().unwrap();
            submit(f, "viewer-1", WRONG).await;
            f.wait_for("document.getElementById('login-error') !== null")
                .await
                .unwrap();
            f.matrix("login-error", &baselines, async |f, width, _theme| {
                f.wait_for(&format!("{READY} === 'login'")).await?;
                layout(f, width).await;
                assert_eq!(error_text(&f.page()).await, json!(REFUSED));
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
