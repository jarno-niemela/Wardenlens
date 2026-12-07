//! #534 (ADR 0010 section 5): in-app navigation updates the address bar. A click on a section link and
//! Tab/Enter on it each push a history entry, so `location.pathname` follows, back and forward move between the
//! visited sections and a reload lands on the section that is shown.
//!
//! Every root of `crates/wardenlens-api/ui-routes.txt` except the login page is driven (a root added to the file
//! is exercised without a change here). The assertions read `location`, never the router's state: the router
//! signal moved before the fix while the address bar did not, which is the defect.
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

const UI_ROUTES: &str = include_str!("../../wardenlens-api/ui-routes.txt");
const USER: &str = "viewer-1";

/// The roots a signed-in user can navigate to, in the order of the file.
fn sections() -> Vec<&'static str> {
    UI_ROUTES
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && *l != "login")
        .collect()
}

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

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_click_on_every_section_updates_the_address_bar_and_pushes_one_entry() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user(USER, wardenlens_core::user::Role::Viewer)
            .unwrap();
        let f = Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            // Live is the start. Clicking the section already shown is no navigation, so it adds no entry; every
            // other click adds exactly one, whatever the order of the roots.
            let mut shown = "live";
            for root in sections() {
                let before = history_length(f).await;
                let click = format!("{}.click()", link(root));
                f.page().evaluate(&click).await.unwrap();
                assert_path(f, &format!("/{root}")).await;
                f.wait_for(&ready_is(root)).await.unwrap();
                // One entry per visit: a push, not a replace and not two.
                let added = u64::from(shown != root);
                assert_eq!(history_length(f).await, before + added, "{root}");
                shown = root;
                f.wait_for(&format!(
                    "{}.getAttribute('aria-current') === 'page'",
                    link(root)
                ))
                .await
                .unwrap();
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn focus_and_enter_on_every_section_updates_the_address_bar() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user(USER, wardenlens_core::user::Role::Viewer)
            .unwrap();
        let f = Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            for root in sections() {
                // Focus is put on the link; the activation is a real Enter key event, not `click()`.
                let focus = format!("{}.focus()", link(root));
                f.page().evaluate(&focus).await.unwrap();
                f.wait_for(&format!("document.activeElement === {}", link(root)))
                    .await
                    .unwrap();
                enter(&f.page()).await;
                assert_path(f, &format!("/{root}")).await;
                f.wait_for(&ready_is(root)).await.unwrap();
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn back_and_forward_walk_the_visited_sections_and_a_reload_stays_on_the_current_one() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user(USER, wardenlens_core::user::Role::Viewer)
            .unwrap();
        let f = Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let visited = sections();
            let mut trail = vec!["live"];
            for root in &visited {
                let click = format!("{}.click()", link(root));
                f.page().evaluate(&click).await.unwrap();
                assert_path(f, &format!("/{root}")).await;
                f.wait_for(&ready_is(root)).await.unwrap();
                trail.push(root);
            }
            // Back, one entry at a time, to the start of the trail: path, shown section and the current link
            // follow each step.
            for root in trail.iter().rev().skip(1) {
                f.page().evaluate("history.back()").await.unwrap();
                assert_path(f, &format!("/{root}")).await;
                f.wait_for(&ready_is(root)).await.unwrap();
                f.wait_for(&format!(
                    "{}.getAttribute('aria-current') === 'page'",
                    link(root)
                ))
                .await
                .unwrap();
            }
            // Forward again to the last section.
            for root in trail.iter().skip(1) {
                f.page().evaluate("history.forward()").await.unwrap();
                assert_path(f, &format!("/{root}")).await;
                f.wait_for(&ready_is(root)).await.unwrap();
            }
            // A reload lands on the section that is shown, not on the one the page was first opened at.
            let last = *trail.last().unwrap();
            f.page()
                .evaluate("window.__before_reload = 1")
                .await
                .unwrap();
            f.page().send("Page.reload", json!({})).await.unwrap();
            f.wait_for(&format!(
                "window.__before_reload === undefined && {}",
                ready_is(last)
            ))
            .await
            .unwrap();
            assert_path(f, &format!("/{last}")).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A click on the link of the section already shown is made a no-op by preventing its default before the router's
/// window listener (location/mod.rs:311) sees it; a ctrl click, a shift click and a middle click on it keep their
/// normal behaviour (default not prevented). A window listener registered at the end of the bubbling records the
/// flag and then prevents the default itself, so that no new tab opens.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn only_a_plain_primary_click_on_the_shown_section_is_made_a_no_op() {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user(USER, wardenlens_core::user::Role::Viewer)
            .unwrap();
        let f = Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            // Live is the shown section after sign-in.
            let js = format!(
                "(() => {{ const a = {}; const out = {{}}; \
                 const rec = (name, init) => {{ let seen = null; \
                   const h = (e) => {{ seen = e.defaultPrevented; e.preventDefault(); }}; \
                   window.addEventListener('click', h); \
                   a.dispatchEvent(new MouseEvent('click', Object.assign({{ bubbles: true, cancelable: true }}, init))); \
                   window.removeEventListener('click', h); out[name] = seen; }}; \
                 rec('plain', {{}}); rec('ctrl', {{ ctrlKey: true }}); rec('shift', {{ shiftKey: true }}); \
                 rec('middle', {{ button: 1 }}); return JSON.stringify(out); }})()",
                link("live")
            );
            let out = f.page().evaluate(&js).await.unwrap();
            let out: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
            assert_eq!(
                out,
                json!({"plain": true, "ctrl": false, "shift": false, "middle": false})
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
