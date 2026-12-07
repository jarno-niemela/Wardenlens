//! Adversary round 1 for #534 (ADR 0010 section 5): the edges of the address-bar fix. A click on the current
//! section, two clicks in one task (including away and back, which leaves the router with a pending navigation
//! that no route match completes), the skip link's hash navigation, a deep link through login, sign-out then
//! back, navigation from `/` and from a detail path, and a reload after back. The assertions read `location`.
//!
//! Needs a Chrome and a built bundle (`scripts/ui-build`), so every test is `#[ignore]`d. Loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_e2e::{Fixture, Session, World, password};

const USER: &str = "viewer-1";

fn ready_is(value: &str) -> String {
    format!(
        "document.documentElement.getAttribute('data-wl-ready') === {}",
        serde_json::to_string(value).unwrap()
    )
}

/// Signs in through the real login form and waits for the default route (Live) to be ready.
async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&ready_is("login")).await.unwrap();
    let set = format!(
        "(() => {{ const set = (id, v) => {{ const e = document.getElementById(id); e.value = v; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {}); set('login-password', {}); document.getElementById('login-form').requestSubmit(); return true; }})()",
        serde_json::to_string(USER).unwrap(),
        serde_json::to_string(password()).unwrap()
    );
    f.page().evaluate(&set).await.unwrap();
    f.wait_for(&ready_is("live")).await.unwrap();
    assert_path(f, "/live").await;
}

async fn assert_path(f: &Fixture, want: &str) {
    f.wait_for(&format!("location.pathname === {}", json!(want)))
        .await
        .unwrap_or_else(|e| panic!("location.pathname never became {want}: {e}"));
}

/// The `href` of the rail's link to `root`.
fn link(root: &str) -> String {
    format!("document.querySelector('nav.nav a[href=\"/{root}\"]')")
}

async fn key(page: &Session, kind: &str, key: &str, code: &str, vk: u32, text: Option<&str>) {
    let mut params = json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk });
    if let Some(t) = text {
        params["text"] = json!(t);
    }
    page.send("Input.dispatchKeyEvent", params).await.unwrap();
}

/// Enter on the focused element (a key that types is a `keyDown`).
async fn enter(page: &Session) {
    key(page, "keyDown", "Enter", "Enter", 13, Some("\r")).await;
    key(page, "keyUp", "Enter", "Enter", 13, None).await;
}

async fn history_length(f: &Fixture) -> u64 {
    f.page()
        .evaluate("history.length")
        .await
        .unwrap()
        .as_u64()
        .unwrap()
}

async fn start() -> Fixture {
    let world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn click(f: &Fixture, root: &str) {
    let js = format!("{}.click()", link(root));
    f.page().evaluate(&js).await.unwrap();
}

async fn shown(f: &Fixture, root: &str) {
    assert_path(f, &format!("/{root}")).await;
    f.wait_for(&ready_is(root)).await.unwrap();
    f.wait_for(&format!(
        "{}.getAttribute('aria-current') === 'page'",
        link(root)
    ))
    .await
    .unwrap();
}

/// A click on the link of the section already shown is a same-path navigation: no new entry.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_click_on_the_current_section_pushes_no_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                let before = history_length(f).await;
                click(f, "live").await;
                shown(f, "live").await;
                // Then a real navigation, to make sure the address bar machinery still works.
                click(f, "archive").await;
                shown(f, "archive").await;
                assert_eq!(history_length(f).await, before + 1);
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "live").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Two clicks in one task (the second before the router reacts to the first): the address bar ends on the second
/// section, and back returns to a section that is consistent with the address bar.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn two_clicks_in_one_task_end_on_the_second_section() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                let js = format!("{}.click(); {}.click()", link("archive"), link("cameras"));
                f.page().evaluate(&js).await.unwrap();
                shown(f, "cameras").await;
                f.page().evaluate("history.back()").await.unwrap();
                f.wait_for("location.pathname !== '/cameras'")
                    .await
                    .unwrap();
                let path = f.page().evaluate("location.pathname").await.unwrap();
                let root = path.as_str().unwrap().trim_start_matches('/').to_owned();
                shown(f, &root).await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Away and back in one task (archive then live): the router is left with a pending navigation that no route
/// match completes. The next click must still update the address bar, and back must still work.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn away_and_back_in_one_task_leaves_navigation_working() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                let js = format!("{}.click(); {}.click()", link("archive"), link("live"));
                f.page().evaluate(&js).await.unwrap();
                shown(f, "live").await;
                click(f, "settings").await;
                shown(f, "settings").await;
                click(f, "recent").await;
                shown(f, "recent").await;
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "settings").await;
                f.page().evaluate("history.back()").await.unwrap();
                f.wait_for("location.pathname !== '/settings'")
                    .await
                    .unwrap();
                let path = f.page().evaluate("location.pathname").await.unwrap();
                let root = path.as_str().unwrap().trim_start_matches('/').to_owned();
                shown(f, &root).await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// The skip link is a same-path hash navigation; after it, a section click and back still agree with the page.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn the_skip_link_then_a_section_then_back_stay_consistent() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                f.page()
                    .evaluate("document.querySelector('a.skip-link').click()")
                    .await
                    .unwrap();
                f.wait_for("location.hash === '#main'").await.unwrap();
                assert_path(f, "/live").await;
                click(f, "archive").await;
                shown(f, "archive").await;
                f.wait_for("location.hash === ''").await.unwrap();
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "live").await;
                f.page().evaluate("history.forward()").await.unwrap();
                shown(f, "archive").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Opening a protected section anonymously: the guard replaces it with login, the login replaces it with the
/// section. No extra entry, and the address bar shows the section.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_deep_link_through_login_lands_on_the_section_without_extra_entries() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                f.open("/archive").await.unwrap();
                f.wait_for(&ready_is("login")).await.unwrap();
                f.wait_for("location.pathname === '/login' && location.search === '?next=%2Farchive'")
                    .await
                    .unwrap();
                let before = history_length(f).await;
                let set = format!(
                    "(() => {{ const set = (id, v) => {{ const e = document.getElementById(id); e.value = v; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {}); set('login-password', {}); document.getElementById('login-form').requestSubmit(); return true; }})()",
                    serde_json::to_string(USER).unwrap(),
                    serde_json::to_string(password()).unwrap()
                );
                f.page().evaluate(&set).await.unwrap();
                shown(f, "archive").await;
                f.wait_for("location.search === ''").await.unwrap();
                assert_eq!(history_length(f).await, before);
                click(f, "cameras").await;
                shown(f, "cameras").await;
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "archive").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// After sign-out on a section, the address bar shows login with the section as `next`; back to an earlier
/// section while signed out lands on login again (never shows a section).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn sign_out_then_back_returns_to_login() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                // The page's animation frames are held in a queue the test flushes, so that the frame callback of
                // the sign-out's path change (the workaround of `Root` runs one frame after a path change) is still
                // pending when back is pressed: that is the superseded path the newest-path check must refuse.
                f.page()
                    .evaluate("window.__q = []; window.requestAnimationFrame = (cb) => { window.__q.push(cb); return window.__q.length; }; window.__flush = () => { const q = window.__q.splice(0); q.forEach((cb) => cb(0)); return q.length; }; true")
                    .await
                    .unwrap();
                f.page()
                    .evaluate("document.getElementById('logout-button').click()")
                    .await
                    .unwrap();
                f.wait_for(
                    "location.pathname === '/login' && location.search === '?next=%2Farchive'",
                )
                .await
                .unwrap();
                // Logs every history write (method, target, and the address when it ran) from here on.
                f.page().evaluate("window.__push = []; for (const m of ['pushState','replaceState']) { const o = history[m].bind(history); history[m] = (s, t, u) => { window.__push.push(m + ' ' + u + ' @' + location.pathname + location.search); return o(s, t, u); }; } true").await.unwrap();
                let before = history_length(f).await;
                f.page().evaluate("history.back()").await.unwrap();
                f.wait_for("location.pathname === '/login' && location.search === '?next=%2Flive'")
                    .await
                    .unwrap();
                // Three flushes (a callback queued by a flush runs in the next): every frame callback has run.
                for _ in 0..3 {
                    f.page().evaluate("window.__flush()").await.unwrap();
                }
                f.wait_for("location.pathname + location.search === '/login?next=%2Flive'")
                    .await
                    .unwrap();
                // Every history write since the back: the router's one replace (the guard's redirect) and no push.
                // Mutant "newest-path check removed" pushes the superseded `/login?next=%2Farchive`.
                let log = f
                    .page()
                    .evaluate("JSON.stringify(window.__push)")
                    .await
                    .unwrap();
                assert_eq!(
                    log.as_str().unwrap(),
                    r#"["replaceState /login?next=%2Flive @/live"]"#
                );
                // The settle frames of the readiness marker are queued too; running them reports login ready.
                for _ in 0..4 {
                    f.page().evaluate("window.__flush()").await.unwrap();
                }
                f.wait_for(&ready_is("login")).await.unwrap();
                assert_eq!(history_length(f).await, before);
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// From the root path `/` and from a detail path of a section (both Live), a click still updates the address bar, and back
/// returns to the path the page was opened at.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn from_the_root_and_from_a_detail_path_a_click_pushes() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                for start_path in ["/", "/live/a/b"] {
                    f.open(start_path).await.unwrap();
                    f.wait_for(&format!(
                        "location.pathname === {} && document.querySelector('nav.nav') !== null",
                        json!(start_path)
                    ))
                    .await
                    .unwrap();
                    click(f, "recent").await;
                    shown(f, "recent").await;
                    f.page().evaluate("history.back()").await.unwrap();
                    assert_path(f, start_path).await;
                }
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// A reload after keyboard navigation and after back lands on the section shown.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_reload_after_back_lands_on_the_section_shown() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                let focus = format!("{}.focus()", link("settings"));
                f.page().evaluate(&focus).await.unwrap();
                enter(&f.page()).await;
                shown(f, "settings").await;
                f.page().evaluate("history.back()").await.unwrap();
                shown(f, "archive").await;
                f.page().evaluate("window.__r = 1").await.unwrap();
                f.page().send("Page.reload", json!({})).await.unwrap();
                f.wait_for(&format!(
                    "window.__r === undefined && {}",
                    ready_is("archive")
                ))
                .await
                .unwrap();
                shown(f, "archive").await;
                // Forward still reaches settings after the reload.
                f.page().evaluate("history.forward()").await.unwrap();
                shown(f, "settings").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}
