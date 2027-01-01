//! Attacks on round 2 of the ignored areas over the live picture (task #832) in a real Chrome: the reads that the page makes by
//! itself against a press, against a page that was left, and against the place where the user reads.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, focus, press_enter};
use serde_json::{Value, json};
use wardenlens_core::live::{ClientClass, Stream};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "/cameras/cam-a/filter";
const CHANGE: &str = "document.getElementById('filter-change')?.dataset.change";
const CHECKED: &str = "document.getElementById('filter-switch')?.getAttribute('aria-checked')";
/// The page is seen again.
const SEEN: &str =
    "(() => { document.dispatchEvent(new Event('visibilitychange')); return true; })()";

/// While `__mode` is `hold`, answers to a `GET` whose address ends with `__end` wait for `__free()`; with `fail` they are lost.
const SHIM: &str = "(() => {
  const real = window.fetch;
  window.__mode = ''; window.__end = '/motion-mask'; window.__held = []; window.__read = 0;
  window.__free = () => { window.__held.splice(0).forEach((go) => go()); return true; };
  window.fetch = async (...a) => {
    const url = typeof a[0] === 'string' ? a[0] : a[0].url;
    const method = a[1]?.method ?? a[0].method ?? 'GET';
    if (method !== 'GET' || !url.endsWith(window.__end)) return real(...a);
    if (window.__mode === 'fail') throw new TypeError('gone');
    const answer = await real(...a);
    if (window.__mode === 'hold') await new Promise((go) => window.__held.push(go));
    window.__read += 1;
    return answer;
  };
  return true;
})()";

fn world() -> World {
    World::new()
        .with_user("admin-1", Role::Admin)
        .and_then(|w| w.with_camera_and_sub("cam-a", "Garden path"))
        .and_then(|w| w.with_camera("cam-b", "Garage"))
        .and_then(|w| w.with_mask("cam-a"))
        .and_then(|w| w.with_mask("cam-b"))
        .unwrap()
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    f.wait_for(condition).await.unwrap();
}

async fn open(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    wait(f, &format!("{READY} === 'cameras'")).await;
}

async fn set(f: &Fixture, mode: &str) {
    eval(
        f,
        &format!("(() => {{ window.__mode = '{mode}'; return true; }})()"),
    )
    .await;
}

/// Runs `body` signed in as an admin, under the hang guard, with live video or without.
async fn run(hub: Option<&LiveHub>, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let ui = dist::load_default().unwrap();
        let f = match hub {
            Some(hub) => Fixture::start_live(world(), ui, hub.settings(ClientClass::Local).unwrap()).await,
            None => Fixture::start(world(), ui).await,
        }
        .unwrap();
        f.run(async |f| {
            f.page()
                .send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))
                .await
                .unwrap();
            f.open("/login").await.unwrap();
            wait(f, &format!("{READY} === 'login'")).await;
            let login = json!({ "username": "admin-1", "password": password() }).to_string();
            let status = f
                .page()
                .evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
                ))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login");
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A read of the page itself is slow, and the user switches the filter meanwhile: the old answer neither takes the change back
/// nor its message, and the next look has the new state.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_look_of_the_page_itself_does_not_take_back_a_press() {
    run(None, async |f| {
        open(f, PAGE).await;
        eval(f, SHIM).await;
        set(f, "hold").await;
        eval(f, SEEN).await;
        eval(f, SEEN).await;
        wait(f, "window.__held.length >= 1").await;
        focus(f, "#filter-switch").await;
        press_enter(&f.page()).await;
        wait(f, &format!("{CHANGE} === 'saved' && {CHECKED} === 'false'")).await;
        set(f, "").await;
        eval(f, "window.__free()").await;
        wait(f, "window.__read >= 1").await;
        let before = eval(f, "window.__read").await;
        eval(f, SEEN).await;
        wait(f, &format!("window.__read > {before}")).await;
        assert_eq!(
            eval(
                f,
                &format!("[{CHANGE}, {CHECKED}, document.activeElement.id]")
            )
            .await,
            json!(["saved", "false", "filter-switch"])
        );
        press_enter(&f.page()).await;
        wait(f, &format!("{CHANGE} === 'saved' && {CHECKED} === 'true'")).await;
    })
    .await;
}

/// The name and the stream of a camera come after the user has gone to another one.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_late_answer_about_a_camera_does_not_reach_the_page_of_another() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        let filter_of =
            |id: &str| format!("li[data-camera-id=\"{id}\"] [data-hook=\"camera-filter\"]");
        let (page, layers) = (f.page(), f.browser().layers());
        open(f, "/cameras").await;
        f.set_view(1280, Theme::Light).await.unwrap();
        eval(f, SHIM).await;
        eval(
            f,
            "(() => { window.__end = '/cameras/cam-a'; window.__mode = 'hold'; return true; })()",
        )
        .await;
        click(&page, layers, &filter_of("cam-a")).await;
        wait(
            f,
            "window.__held.length === 1 && document.getElementById('filter-mask-box') !== null",
        )
        .await;
        click(&page, layers, ".filter-back a").await;
        wait(f, "document.querySelectorAll('.camera-card').length === 2").await;
        click(&page, layers, &filter_of("cam-b")).await;
        wait(
            f,
            "document.getElementById('filter-mask-box')?.dataset.picture === 'shown'",
        )
        .await;
        eval(f, "window.__free()").await;
        wait(f, "window.__read === 1").await;
        eval(f, SEEN).await;
        assert_eq!(
            eval(f, "document.querySelector('#filter-page h1').textContent").await,
            "False-alarm filter: Garage"
        );
        let snapshot = hub.snapshot();
        assert_eq!(
            [
                snapshot.asked("cam-a", Stream::Sub),
                snapshot.asked("cam-a", Stream::Main),
                snapshot.asked("cam-b", Stream::Main)
            ],
            [0, 0, 1]
        );
    })
    .await;
}

/// The user was at the retry button, has left it and reads further down. A look of the page itself succeeds and takes the button
/// away: the focus was not there any more, so the page must not jump to its heading.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_look_that_succeeds_does_not_move_a_user_who_has_left_the_retry_button() {
    run(None, async |f| {
        open(f, PAGE).await;
        f.set_view(360, Theme::Light).await.unwrap();
        eval(f, SHIM).await;
        set(f, "fail").await;
        eval(f, SEEN).await;
        wait(f, "document.getElementById('filter-retry') !== null").await;
        focus(f, "#filter-retry").await;
        // A click on plain text does the same.
        eval(f, "(() => { document.activeElement.blur(); document.getElementById('filter-counts').scrollIntoView(); return true; })()").await;
        assert_eq!(eval(f, "[document.activeElement === document.body, document.getElementById('filter-counts').getBoundingClientRect().top < innerHeight]").await, json!([true, true]));
        set(f, "").await;
        eval(f, SEEN).await;
        wait(f, "document.getElementById('filter-retry') === null").await;
        // Two frames: whatever follows from the answer has run.
        f.page().evaluate_awaited("new Promise((go) => requestAnimationFrame(() => requestAnimationFrame(() => go(true))))").await.unwrap();
        assert_eq!(eval(f, "[document.activeElement.tagName, document.getElementById('filter-counts').getBoundingClientRect().top < innerHeight]").await, json!(["BODY", true]));
    })
    .await;
}
