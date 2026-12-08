//! Adversary round 3 for #535: `.live` is now `height: 100%` of the main area (the grid row), not a height
//! computed from the viewport. The main row is `1fr` of a grid whose height is only a `min-height`, so its
//! size also depends on its content, and the live tiles are sized from the measured grid area. These tests
//! attack the case the round-3 test does not: the room for the page **shrinks** after the tiles were laid
//! out (a narrower window, the tab bar appearing below 600 px, the top bar growing). Every measurement reads
//! the DOM after `set_view` (which waits for the page to settle), never a clock. Needs Chrome and
//! `scripts/ui-build`, so every test is `#[ignore]`d. Loopback only.

#![expect(
    clippy::unwrap_used,
    reason = "helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::Value;
use wardenlens_e2e::{Fixture, Theme, World, password};

const USER: &str = "viewer-1";

fn ready_is(value: &str) -> String {
    format!(
        "document.documentElement.getAttribute('data-wl-ready') === {}",
        serde_json::to_string(value).unwrap()
    )
}

/// Eight synthetic cameras, so the live grid has tiles to lay out.
async fn start() -> Fixture {
    let mut world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    for i in 0..8 {
        world = world
            .with_camera(&format!("cam-{i}"), &format!("Camera {i}"))
            .unwrap();
    }
    Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn sign_in_and_open_live(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&ready_is("login")).await.unwrap();
    let set = format!(
        "(() => {{ const set = (id, v) => {{ const e = document.getElementById(id); e.value = v; e.dispatchEvent(new Event('input', {{ bubbles: true }})); }}; set('login-username', {}); set('login-password', {}); document.getElementById('login-form').requestSubmit(); return true; }})()",
        serde_json::to_string(USER).unwrap(),
        serde_json::to_string(password()).unwrap()
    );
    f.page().evaluate(&set).await.unwrap();
    f.wait_for(
        "document.getElementById('app-root').getAttribute('data-session-state') === 'active'",
    )
    .await
    .unwrap();
    f.wait_for(&ready_is("live")).await.unwrap();
}

const ADD_BADGE_AND_ERROR: &str = "(() => { const h = document.querySelector('header.topbar'); const b = document.createElement('span'); b.className = 'env-badge'; b.textContent = 'STAGING'; h.querySelector('.brand').after(b); const e = document.createElement('span'); e.className = 'error'; e.setAttribute('role', 'alert'); e.textContent = 'Could not sign out. Try again.'; h.appendChild(e); return true; })()";

const MEASURE: &str = "(() => { const root = document.documentElement; const live = document.querySelector('.live').getBoundingClientRect(); const main = document.getElementById('main').getBoundingClientRect(); const g = document.getElementById('live-grid') || document.querySelector('.live-grid'); const gr = g.getBoundingClientRect(); const tiles = Array.from(document.querySelectorAll('.live-tile')).map(t => t.getBoundingClientRect().bottom); \
  return { w: innerWidth, h: innerHeight, sw: root.scrollWidth, sh: root.scrollHeight, tiles: tiles.length, liveBottom: live.bottom, mainBottom: main.bottom, gridH: gr.height, gridBottom: gr.bottom, tileBottom: Math.max(0, ...tiles), tileH: getComputedStyle(g).getPropertyValue('--live-tile-height') }; })()";

/// What is wrong with the live page at this view: vertical or sideways scroll, the page past the main
/// area, or a tile below the bottom of the viewport.
fn problems(m: &Value, what: &str) -> Option<String> {
    let n = |k: &str| m[k].as_f64().unwrap();
    let bad = n("sw") > n("w")
        || n("sh") > n("h") + 0.5
        || n("liveBottom") > n("mainBottom") + 0.5
        || n("tileBottom") > n("h") + 0.5;
    bad.then(|| format!("{what}: {m}"))
}

async fn measure(f: &Fixture) -> Value {
    f.page().evaluate(MEASURE).await.unwrap()
}

/// A window made narrower (and across the 600 px breakpoint, where the tab bar takes 3.5rem from the
/// height) gives the live page less room; the tiles must shrink with it, never hold the grid row open.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_live_page_fits_after_the_window_gets_narrower() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open_live(f).await;
            let mut bad = Vec::new();
            for width in [2560, 1920, 1280, 1100, 1099, 768, 700, 600, 599, 360, 320] {
                f.set_view(width, Theme::Light).await.unwrap();
                let m = measure(f).await;
                assert!(m["tiles"].as_u64().unwrap() > 0, "{width}: no tiles: {m}");
                bad.extend(problems(&m, &format!("{width}")));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The step that removes room vertically at once: 600 px (rail) to 599 px (tab bar below the page).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_live_page_fits_after_crossing_into_the_phone_layout() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open_live(f).await;
            f.set_view(600, Theme::Light).await.unwrap();
            let before = measure(f).await;
            f.set_view(599, Theme::Light).await.unwrap();
            let after = measure(f).await;
            assert!(
                problems(&after, "600 -> 599").is_none(),
                "before: {before}\nafter: {after}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// The top bar grows (a staging badge and a failed sign-out) after the tiles were laid out: the page must
/// still fit (the round-3 test adds them before the first width and only ever widens the window).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_live_page_fits_when_the_bar_grows_after_layout() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open_live(f).await;
            let mut bad = Vec::new();
            for width in [1280, 768, 599, 360] {
                f.set_view(width, Theme::Light).await.unwrap();
                f.page().evaluate(ADD_BADGE_AND_ERROR).await.unwrap();
                // Settle through the harness: a view change and back (each waits for the page).
                f.set_view(width + 1, Theme::Light).await.unwrap();
                let m = measure(f).await;
                bad.extend(problems(&m, &format!("{} after the bar grew", width + 1)));
                f.page()
                    .evaluate("(() => { document.querySelectorAll('header.topbar .env-badge, header.topbar .error').forEach(e => e.remove()); return true; })()")
                    .await
                    .unwrap();
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// Control: a fresh load at each width (no shrink history) fits.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_live_page_fits_when_the_window_only_gets_wider() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open_live(f).await;
            let mut bad = Vec::new();
            for width in [320, 360, 599, 600, 768, 1280, 2560] {
                f.set_view(width, Theme::Dark).await.unwrap();
                let m = measure(f).await;
                bad.extend(problems(&m, &format!("{width}")));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// Pins the `100dvh` line: the shell's computed `min-height` equals the visible viewport height, so on a phone
/// with a toolbar the live row is not taller than what is visible (headless Chrome has vh == dvh, so the computed
/// value cannot tell them apart: the rule's own last `min-height` declaration is read too).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_shell_min_height_equals_the_visible_viewport_height() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in_and_open_live(f).await;
            for width in [360, 768, 1280] {
                f.set_view(width, Theme::Light).await.unwrap();
                let m = f
                    .page()
                    .evaluate("(() => ({ mh: getComputedStyle(document.querySelector('.shell')).minHeight, h: innerHeight, dvh: Array.from(document.styleSheets).flatMap(s => Array.from(s.cssRules)).filter(r => r.selectorText === '.shell').map(r => r.style.getPropertyValue('min-height')) }))()")
                    .await
                    .unwrap();
                assert_eq!(
                    m["dvh"],
                    serde_json::json!(["100dvh"]),
                    "{width}: the .shell rule ends on 100dvh: {m}"
                );
                assert_eq!(
                    m["mh"].as_str().unwrap(),
                    format!("{}px", m["h"].as_f64().unwrap()),
                    "{width}: .shell min-height is the visible viewport: {m}"
                );
            }
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
