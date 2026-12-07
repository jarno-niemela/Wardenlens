//! Adversary round 2 for #534 (the `ready_to_complete` Effect in Root): a click after back and forward,
//! a double click in one task, the guard's replace of a signed-in login, and bursts of
//! clicks with back and forward over many steps. The assertions read `location`.
//!
//! Needs a Chrome and a built bundle (`scripts/ui-build`), so every test is `#[ignore]`d. Loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::panic,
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

async fn path(f: &Fixture) -> String {
    f.page()
        .evaluate("location.pathname")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

async fn back(f: &Fixture) {
    f.page().evaluate("history.back()").await.unwrap();
}

async fn forward(f: &Fixture) {
    f.page().evaluate("history.forward()").await.unwrap();
}

/// After back and then forward, a click on the section that back had shown must still update the address bar.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn after_back_and_forward_a_click_on_the_previous_section_updates_the_address_bar() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                back(f).await;
                shown(f, "live").await;
                forward(f).await;
                shown(f, "archive").await;
                let before = history_length(f).await;
                click(f, "live").await;
                f.wait_for(&ready_is("live")).await.unwrap();
                assert_path(f, "/live").await;
                assert_eq!(history_length(f).await, before + 1);
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Two forward, back two, forward one, then clicks: every click updates the address bar.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn after_two_backs_and_one_forward_every_click_updates_the_address_bar() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                click(f, "archive").await;
                shown(f, "archive").await;
                click(f, "cameras").await;
                shown(f, "cameras").await;
                back(f).await;
                shown(f, "archive").await;
                back(f).await;
                shown(f, "live").await;
                forward(f).await;
                shown(f, "archive").await;
                for root in ["live", "archive", "settings", "live"] {
                    click(f, root).await;
                    f.wait_for(&ready_is(root)).await.unwrap();
                    assert_path(f, &format!("/{root}")).await;
                }
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Two clicks on the same link in one task: one entry, and back returns to the start.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn a_double_click_in_one_task_pushes_one_entry() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                let before = history_length(f).await;
                let js = format!("{0}.click(); {0}.click()", link("archive"));
                f.page().evaluate(&js).await.unwrap();
                shown(f, "archive").await;
                assert_eq!(history_length(f).await, before + 1);
                back(f).await;
                shown(f, "live").await;
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Signed in, opening login with a return route: the guard replaces login with the section (no login entry left).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn signed_in_login_with_next_is_replaced_by_the_section() {
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                f.open("/login?next=%2Fcameras").await.unwrap();
                shown(f, "cameras").await;
                f.wait_for("location.search === ''").await.unwrap();
                back(f).await;
                f.wait_for("location.pathname !== '/cameras'")
                    .await
                    .unwrap();
                assert_ne!(path(f).await, "/login");
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}

/// Over many steps: bursts of clicks in one task, each followed by back and forward. After every step the address
/// bar, the shown section and `aria-current` agree, and a burst ends on its last click.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #553 wires gate-ui"]
async fn bursts_back_and_forward_keep_the_address_bar_and_the_page_in_agreement() {
    const BURSTS: [&[&str]; 8] = [
        &["archive", "cameras"],
        &["live", "recent"],
        &["recent", "settings", "archive"],
        &["cameras"],
        &["settings", "archive"],
        &["cameras", "live", "recent"],
        &["live"],
        &["recent", "archive", "settings", "cameras"],
    ];
    tokio::time::timeout(GUARD, async {
        start()
            .await
            .run(async |f| {
                sign_in(f).await;
                for burst in BURSTS {
                    let js = burst
                        .iter()
                        .map(|r| format!("{}.click()", link(r)))
                        .collect::<Vec<_>>()
                        .join("; ");
                    f.page().evaluate(&js).await.unwrap();
                    let last = burst.last().unwrap();
                    shown(f, last).await;
                    let here = path(f).await;
                    back(f).await;
                    f.wait_for(&format!("location.pathname !== {}", json!(here)))
                        .await
                        .unwrap();
                    let prev = path(f).await;
                    shown(f, prev.trim_start_matches('/')).await;
                    forward(f).await;
                    shown(f, last).await;
                }
            })
            .await
            .unwrap();
    })
    .await
    .unwrap();
}
