//! #879 (ADR 0020 section 2): a `401` no longer clears the cookie, so before the page shows the login it asks
//! `GET /api/v1/session` once. A login in another tab is then found; a session that has really ended leads to the login.
//! And what a user sees who must change a generated password, until the page has a form for it (#880).
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.
//! Loopback only, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, two_frames};
use serde_json::json;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const SESSION: &str = "/api/v1/session";
const CAMERAS: &str = "/api/v1/cameras";

async fn start() -> Fixture {
    let world = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap();
    Fixture::start(world, dist::load_default().unwrap())
        .await
        .unwrap()
}

/// A login from the page's own origin, as another tab does it: the browser has the new cookie, this page does not know.
async fn log_in_elsewhere(f: &Fixture) {
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('{SESSION}', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

/// Fills the form as a user does (the page reads the `input` event) and sends it.
async fn log_in_by_the_form(f: &Fixture) {
    let page = f.page();
    for (id, value) in [
        ("login-username", "viewer-1"),
        ("login-password", password()),
    ] {
        page.evaluate(&format!(
            "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }})()"
        ))
        .await
        .unwrap();
    }
    click(&page, f.browser().layers(), "#login-submit").await;
}

/// Signed in and at the settings, a page that asks nothing by itself.
async fn at_settings(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    log_in_elsewhere(f).await;
    f.open("/settings").await.unwrap();
    f.wait_for(&format!("{READY} === 'settings'"))
        .await
        .unwrap();
}

async fn location(f: &Fixture) -> String {
    let page = f.page();
    let value = page.evaluate("location.pathname + location.search");
    value.await.unwrap().as_str().unwrap().to_owned()
}

/// Goes to Cameras by its link, so that the page stays the same and asks for the list.
async fn go_to_cameras(f: &Fixture) {
    click(&f.page(), f.browser().layers(), "nav a[href='/cameras']").await;
}

/// The questions for the session since the request number `from`.
fn questions(f: &Fixture, from: usize) -> usize {
    let asked = &f.world().requests()[from..];
    asked.iter().filter(|r| r.as_str() == SESSION).count()
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_401_of_the_old_session_finds_the_login_of_another_tab() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            at_settings(f).await;
            log_in_elsewhere(f).await;
            let from = f.world().requests().len();
            f.world().answer_401_once_on(CAMERAS);
            go_to_cameras(f).await;
            // The list is there, read with the new session; the page never went to the login.
            f.wait_for(&format!(
                "{READY} === 'cameras' && document.body.textContent.includes('Garage')"
            ))
            .await
            .unwrap();
            assert_eq!(location(f).await, "/cameras");
            assert_eq!(questions(f, from), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_session_that_is_over_is_asked_about_once_and_then_the_login_shows() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            at_settings(f).await;
            assert_eq!(f.world().end_sessions(), 1);
            let from = f.world().requests().len();
            go_to_cameras(f).await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(f).await, "/login?next=%2Fcameras");
            assert_eq!(questions(f, from), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A server that says `401` to one route and still knows the session: the login shows, and the page does not go round.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_401_from_a_session_that_still_lives_shows_the_login_and_does_not_go_round() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            at_settings(f).await;
            f.world().answer_401_on(CAMERAS);
            let from = f.world().requests().len();
            go_to_cameras(f).await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(f).await, "/login?next=%2Fcameras");
            assert_eq!(questions(f, from), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Two requests of the old session: the first is refused only while the question is under way, and does not bring the
/// login either.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_second_401_during_the_question_does_not_show_the_login() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            at_settings(f).await;
            log_in_elsewhere(f).await;
            let page = f.page();
            page.evaluate(&format!(
                "(() => {{
                    const real = window.fetch.bind(window);
                    const refused = () => new Response('{{\"error\":\"unauthorized\"}}',
                        {{ status: 401, headers: {{ 'Content-Type': 'application/json' }} }});
                    let lists = 0;
                    window.wlAsked = [];
                    window.fetch = (url, init) => {{
                        const path = new URL(url, location.href).pathname;
                        if (path === '{CAMERAS}' && lists < 2) {{
                            lists += 1;
                            if (lists === 2) return Promise.resolve(refused());
                            return new Promise((r) => {{ window.wlLate = () => r(refused()); }});
                        }}
                        if (path !== '{SESSION}') return real(url, init);
                        if (!window.wlAsked) return real(url, init);
                        return new Promise((r) => window.wlAsked.push(() => r(real(url, init))));
                    }};
                }})()"
            ))
            .await
            .unwrap();
            go_to_cameras(f).await;
            f.wait_for("!!window.wlLate").await.unwrap();
            click(&page, f.browser().layers(), "nav a[href='/live']").await;
            f.wait_for("window.wlAsked.length > 0").await.unwrap();
            page.evaluate("window.wlLate()").await.unwrap();
            two_frames(&page).await;
            assert_eq!(location(f).await, "/live");
            // The event connection of the page may have asked as well, so all of them get their answer.
            page.evaluate(
                "(() => { const asked = window.wlAsked; window.wlAsked = null; asked.forEach((go) => go()); })()",
            )
            .await
            .unwrap();
            f.wait_for(&format!(
                "{READY} === 'live' && document.body.textContent.includes('Garage')"
            ))
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A confirmed logout asks nothing, and only that logout.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_logout_shows_the_login_without_a_question() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            at_settings(f).await;
            let from = f.world().requests().len();
            click(&f.page(), f.browser().layers(), "#logout-button").await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            // The one request is the logout itself.
            assert_eq!(questions(f, from), 1);
            assert_eq!(f.world().session_count(), 0);
            // It counts for that logout only: the end of the next login is asked about.
            log_in_by_the_form(f).await;
            // Back to the page of the logout.
            f.wait_for(&format!("{READY} === 'settings'"))
                .await
                .unwrap();
            assert_eq!(f.world().end_sessions(), 1);
            let from = f.world().requests().len();
            go_to_cameras(f).await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(questions(f, from), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The form for the own password is all there is (#881, `own_password_881.rs`): at every address, and the user can sign out.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_user_who_must_change_the_password_is_signed_in_and_sees_no_camera() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            assert!(f.world().must_change_password("viewer-1"));
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            log_in_elsewhere(f).await;
            f.open("/cameras").await.unwrap();
            f.wait_for(&format!("{READY} === 'own-password'"))
                .await
                .unwrap();
            assert_eq!(location(f).await, "/cameras");
            let page = f.page();
            let seen = page.evaluate("document.body.textContent.includes('Garage')");
            assert_eq!(seen.await.unwrap(), json!(false));
            // The form is taller than the window.
            page.evaluate("document.getElementById('logout-button').scrollIntoView()")
                .await
                .unwrap();
            click(&f.page(), f.browser().layers(), "#logout-button").await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(f.world().session_count(), 0);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
