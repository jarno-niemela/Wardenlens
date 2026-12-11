//! Adversary round 1 for #475: the login criteria attacked on paths the PR's tests do not take. Loopback only, an ephemeral
//! port, no sleeps: every wait is a condition on the page or on the fake server's request log.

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
const STORAGE: &str = "[localStorage.length, sessionStorage.length]";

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

async fn type_into(page: &Session, id: &str, value: &str) {
    page.evaluate(&format!(
        "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
    ))
    .await
    .unwrap();
}

async fn submit(f: &Fixture, user: &str, pass: &str) {
    let page = f.page();
    type_into(&page, "login-username", user).await;
    type_into(&page, "login-password", pass).await;
    click(&page, f.browser().layers(), "#login-submit").await;
}

async fn location(page: &Session) -> String {
    page.evaluate("location.pathname + location.search")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

async fn sign_in_at_login(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    submit(f, "viewer-1", password()).await;
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
}

/// The Live page (the landing page, which the PR has no 401 row for): entering it by the rail after the session ended makes
/// its own calls answer `401`, which returns to `/login?next=%2Flive`, and a login lands back on Live.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv475_a_401_from_the_live_page_calls_returns_to_login_and_back_to_live() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            sign_in_at_login(f).await;
            f.open("/archive").await.unwrap();
            f.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
            let cameras_before = f
                .world()
                .requests()
                .iter()
                .filter(|r| r.starts_with("/api/v1/cameras"))
                .count();
            assert_eq!(f.world().end_sessions(), 1);
            // A client-side move (the rail link), so the 401 comes from a call Live makes on mount, not from the bootstrap.
            page.evaluate("document.querySelector('nav.nav a[href=\"/live\"]').click()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(&page).await, "/login?next=%2Flive");
            // Live starts its calls (cameras, preferences, motion) and the event socket together, and any one's `401` (the
            // socket upgrade's, in a measured failure) ends the session, so the login can show before the camera request has
            // reached the server. Wait on the request log for it (event-driven, under
            // the hang guard), then assert it.
            f.world()
                .wait_for_requests("/api/v1/cameras", cameras_before + 1)
                .await;
            assert!(
                f.world()
                    .requests()
                    .iter()
                    .filter(|r| r.starts_with("/api/v1/cameras"))
                    .count()
                    > cameras_before,
                "Live asked for the camera list: {:?}",
                f.world().requests()
            );
            submit(f, "viewer-1", password()).await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            assert_eq!(location(&page).await, "/live");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A deep route (`/live/<camera>`, the full-screen view) is the requested route too: a `401` there remembers the whole path
/// and a login returns to it, not to `/live`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv475_a_401_on_a_deep_route_keeps_the_whole_path_for_after_login() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            sign_in_at_login(f).await;
            f.open("/archive").await.unwrap();
            f.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
            assert_eq!(f.world().end_sessions(), 1);
            // A client-side move to the deep route: the router reads the address on popstate.
            page.evaluate("(() => { history.pushState(null, '', '/live/cam-sub'); dispatchEvent(new PopStateEvent('popstate', { state: null })); return true; })()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(&page).await, "/login?next=%2Flive%2Fcam-sub");
            submit(f, "viewer-1", password()).await;
            f.wait_for("location.pathname === '/live/cam-sub'")
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A reload with the revoked cookie still in the browser: the bootstrap call answers `401`, the page goes to login with the
/// route, and a login returns to it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv475_a_401_from_the_bootstrap_with_a_revoked_cookie_keeps_the_route() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            sign_in_at_login(f).await;
            assert_eq!(f.world().end_sessions(), 1);
            f.open("/recent").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(&page).await, "/login?next=%2Frecent");
            submit(f, "viewer-1", password()).await;
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            assert_eq!(location(&page).await, "/recent");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Both storages stay empty after a refused attempt, after a login, after a 401 return and after a second login; the
/// session cookie is not readable by the page (`HttpOnly`), so no credential is reachable from script.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv475_no_storage_after_a_refused_attempt_a_login_a_401_and_a_relogin() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            let page = f.page();
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            submit(f, "viewer-1", "not the password").await;
            f.wait_for("document.getElementById('login-error') !== null")
                .await
                .unwrap();
            assert_eq!(page.evaluate(STORAGE).await.unwrap(), json!([0, 0]), "after the refusal");
            assert_eq!(page.evaluate("document.cookie").await.unwrap(), json!(""));
            submit(f, "viewer-1", password()).await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            assert_eq!(page.evaluate(STORAGE).await.unwrap(), json!([0, 0]), "after the login");
            assert_eq!(
                page.evaluate("document.cookie").await.unwrap(),
                json!(""),
                "the session cookie is HttpOnly"
            );
            // A 401 from the Recent page's own call (the kind filter) returns to login.
            f.open("/recent").await.unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            assert_eq!(f.world().end_sessions(), 1);
            let events_before = f
                .world()
                .requests()
                .iter()
                .filter(|r| r.starts_with("/api/v1/events"))
                .count();
            page.evaluate("(() => { const s = document.getElementById('recent-kind'); s.value = 'person'; s.dispatchEvent(new Event('change', { bubbles: true })); })()")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(page.evaluate(STORAGE).await.unwrap(), json!([0, 0]), "after the 401");
            // The password the user typed before is not kept in the form after a 401 return.
            assert_eq!(
                page.evaluate("document.getElementById('login-password').value")
                    .await
                    .unwrap(),
                json!("")
            );
            submit(f, "viewer-1", password()).await;
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            assert_eq!(page.evaluate(STORAGE).await.unwrap(), json!([0, 0]), "after the second login");
            // The Recent kind change made a call: the 401 came from the page's own request. The login can show before that
            // request is logged when another call's `401` wins, so wait on the log first.
            f.world()
                .wait_for_requests("/api/v1/events", events_before + 1)
                .await;
            assert!(
                f.world()
                    .requests()
                    .iter()
                    .any(|r| r.starts_with("/api/v1/events") && r.contains("person")),
                "{:?}",
                f.world().requests()
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
