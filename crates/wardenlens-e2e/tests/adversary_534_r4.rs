//! Adversary round 4 for #534: the "Skip to content" link (`href="#main"`, outside the nav, so the nav's
//! same-address click guard does not cover it) after back and forward, and the keyboard form of the nav guard.
//! Each assertion reads `location` and `history.length` three animation frames after the step, so that a late
//! (workaround) push is counted.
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
use wardenlens_e2e::{Fixture, World, password};

const USER: &str = "viewer-1";

fn ready_is(value: &str) -> String {
    format!(
        "document.documentElement.getAttribute('data-wl-ready') === {}",
        serde_json::to_string(value).unwrap()
    )
}

async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&ready_is("login")).await.unwrap();
    let set = format!(
        "(() => {{ const set = (id, v) => {{ const e = document.getElementById(id); e.value = v; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {}); set('login-password', {}); document.getElementById('login-form').requestSubmit(); return true; }})()",
        serde_json::to_string(USER).unwrap(),
        serde_json::to_string(password()).unwrap()
    );
    f.page().evaluate(&set).await.unwrap();
    at(f, "/live", "").await;
}

fn link(root: &str) -> String {
    format!("document.querySelector('nav.nav a[href=\"/{root}\"]')")
}

const SKIP: &str = "document.querySelector('a.skip-link')";

async fn start() -> Fixture {
    let world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn eval(f: &Fixture, js: &str) {
    f.page().evaluate(js).await.unwrap();
}

/// Waits until the address bar shows `path` and `hash`, and the page of `path` is ready.
async fn at(f: &Fixture, path: &str, hash: &str) {
    let root = path.trim_start_matches('/');
    f.wait_for(&format!(
        "location.pathname === {} && location.hash === {} && {}",
        json!(path),
        json!(hash),
        ready_is(root)
    ))
    .await
    .unwrap_or_else(|e| panic!("{path}{hash} never shown: {e}"));
}

async fn settled(f: &Fixture) -> (u64, String) {
    let v = f
        .page()
        .evaluate_awaited(
            "new Promise(r => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(() => r([history.length, location.pathname + location.search + location.hash])))))",
        )
        .await
        .unwrap();
    (v[0].as_u64().unwrap(), v[1].as_str().unwrap().to_owned())
}

/// Control: the skip link adds one entry (`/recent#main`), a second click on it adds none (a same-URL fragment
/// navigation replaces), and back returns to `/recent`.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn the_skip_link_adds_one_entry_and_a_second_click_adds_none() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                eval(f, &format!("{}.click()", link("recent"))).await;
                at(f, "/recent", "").await;
                let (base, _) = settled(f).await;
                eval(f, &format!("{SKIP}.click()")).await;
                at(f, "/recent", "#main").await;
                assert_eq!(settled(f).await, (base + 1, "/recent#main".to_owned()));
                eval(f, &format!("{SKIP}.click()")).await;
                assert_eq!(settled(f).await, (base + 1, "/recent#main".to_owned()));
                eval(f, "history.back()").await;
                at(f, "/recent", "").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// After back then forward onto `/recent#main`, clicking the skip link (the address already shown) must add no
/// history entry, as a browser's same-URL fragment navigation does not, and back must then leave `#main`. The
/// router's stale `path_stack` top (`/recent`) makes `complete_navigation` push a duplicate `/recent#main`; the
/// nav's guard does not cover the skip link.
#[tokio::test]
#[ignore = "fails until #571"]
async fn after_back_and_forward_the_skip_link_adds_no_duplicate_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                eval(f, &format!("{}.click()", link("recent"))).await;
                at(f, "/recent", "").await;
                eval(f, &format!("{SKIP}.click()")).await;
                at(f, "/recent", "#main").await;
                eval(f, "history.back()").await;
                at(f, "/recent", "").await;
                eval(f, "history.forward()").await;
                at(f, "/recent", "#main").await;
                let (before, _) = settled(f).await;
                eval(f, &format!("{SKIP}.click()")).await;
                let (after, shown) = settled(f).await;
                assert_eq!(shown, "/recent#main");
                assert_eq!(
                    after,
                    before,
                    "a skip-link click on the shown address after back+forward added {} entries",
                    after.saturating_sub(before)
                );
                eval(f, "history.back()").await;
                at(f, "/recent", "").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// From `/recent#main` reached by back and forward, the nav's Recent link (`/recent`, not the shown address) must
/// push exactly one entry `/recent` and back must return to `/recent#main`.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn after_back_and_forward_onto_a_fragment_the_section_link_pushes_once() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                eval(f, &format!("{}.click()", link("recent"))).await;
                at(f, "/recent", "").await;
                eval(f, &format!("{SKIP}.click()")).await;
                at(f, "/recent", "#main").await;
                eval(f, "history.back()").await;
                at(f, "/recent", "").await;
                eval(f, "history.forward()").await;
                at(f, "/recent", "#main").await;
                let (before, _) = settled(f).await;
                eval(f, &format!("{}.click()", link("recent"))).await;
                at(f, "/recent", "").await;
                assert_eq!(settled(f).await, (before + 1, "/recent".to_owned()));
                eval(f, "history.back()").await;
                at(f, "/recent", "#main").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// The keyboard form of the r3 duplicate: after back then forward, focus the shown section's link and press
/// Enter (a trusted key event, not `.click()`): no entry is added, and back leaves the section.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn after_back_and_forward_enter_on_the_shown_section_adds_no_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                eval(f, &format!("{}.click()", link("archive"))).await;
                at(f, "/archive", "").await;
                eval(f, "history.back()").await;
                at(f, "/live", "").await;
                eval(f, "history.forward()").await;
                at(f, "/archive", "").await;
                let (before, _) = settled(f).await;
                eval(f, &format!("{}.focus()", link("archive"))).await;
                for (kind, text) in [("keyDown", Some("\r")), ("keyUp", None)] {
                    let mut p = json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
                    if let Some(t) = text {
                        p["text"] = json!(t);
                    }
                    f.page().send("Input.dispatchKeyEvent", p).await.unwrap();
                }
                assert_eq!(settled(f).await, (before, "/archive".to_owned()));
                eval(f, "history.back()").await;
                at(f, "/live", "").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}
