//! Adversary round 4 for #535: the main grid row is now `minmax(0, 1fr)` (desktop and phone) and the live grid
//! has `contain: size`. These tests attack what those two lines could break: a long page that is not the live
//! page must still grow the document (no clipping, no inner scroll, the tab bar still sticky over it), and the
//! live grid must still size its tiles inside itself for 1, 4, 9 and 16 cameras at every width, with the
//! "+N more" line visible above the tab bar. Every measurement reads the DOM after `set_view` (which waits
//! for the page to settle), never a clock. Needs Chrome and `scripts/ui-build`, so every test is `#[ignore]`d.
//! Loopback only.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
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

async fn start(cameras: usize) -> Fixture {
    let mut world = World::new()
        .with_user(USER, wardenlens_core::user::Role::Viewer)
        .unwrap();
    for i in 0..cameras {
        world = world
            .with_camera(&format!("cam-{i}"), &format!("Camera {i}"))
            .unwrap();
    }
    Fixture::start(world, wardenlens_e2e::dist::load_default().unwrap())
        .await
        .unwrap()
}

async fn sign_in_and_open(f: &Fixture, path: &str, ready: &str) {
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
    if path != "/live" {
        f.open(path).await.unwrap();
        f.wait_for(&ready_is(ready)).await.unwrap();
    }
}

/// 120 paragraphs in the main area: a page far taller than the viewport (what /cameras or /settings will be
/// with real content).
const ADD_LONG_CONTENT: &str = "(() => { const m = document.getElementById('main'); for (let i = 0; i < 120; i++) { const p = document.createElement('p'); p.className = 'adv-long'; p.textContent = 'Line ' + i + ' of a long page'; m.appendChild(p); } return true; })()";

const MEASURE_LONG: &str = "(() => { const root = document.scrollingElement; const main = document.getElementById('main'); const shell = document.querySelector('.shell'); const ps = document.querySelectorAll('#main .adv-long'); const last = ps[ps.length - 1]; const nav = document.querySelector('nav.nav'); \
  scrollTo(0, 0); const top = { navTop: nav.getBoundingClientRect().top, navBottom: nav.getBoundingClientRect().bottom }; \
  scrollTo(0, root.scrollHeight); const lr = last.getBoundingClientRect(); const mr = main.getBoundingClientRect(); const nr = nav.getBoundingClientRect(); \
  const out = { w: innerWidth, h: innerHeight, sw: root.scrollWidth, sh: root.scrollHeight, mainSh: main.scrollHeight, mainCh: main.clientHeight, shellSh: shell.scrollHeight, shellCh: shell.clientHeight, lastBottom: lr.bottom, mainBottom: mr.bottom, navTopEnd: nr.top, navBottomEnd: nr.bottom, navTop0: top.navTop, navBottom0: top.navBottom }; scrollTo(0, 0); return out; })()";

/// A page much taller than the viewport scrolls the document (no inner scroll and no clipping in the main
/// area or the shell); the main area holds all of it; on a phone the tab bar stays at the bottom edge both at
/// the top and at the end of the page, and the end of the page is not hidden behind it.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn a_long_non_live_page_scrolls_the_document_not_the_main_area() {
    tokio::time::timeout(GUARD, async {
        let f = start(0).await;
        f.run(async |f| {
            let mut bad = Vec::new();
            for (path, ready) in [("/cameras", "cameras"), ("/settings", "settings")] {
                if path == "/cameras" {
                    sign_in_and_open(f, path, ready).await;
                } else {
                    f.open(path).await.unwrap();
                    f.wait_for(&ready_is(ready)).await.unwrap();
                }
                f.page().evaluate(ADD_LONG_CONTENT).await.unwrap();
                for width in [320, 360, 599, 600, 768, 1280] {
                    f.set_view(width, Theme::Light).await.unwrap();
                    let m: Value = f.page().evaluate(MEASURE_LONG).await.unwrap();
                    let n = |k: &str| m[k].as_f64().unwrap();
                    let mut why = Vec::new();
                    if n("sh") <= n("h") {
                        why.push("the document does not scroll");
                    }
                    if n("sw") > n("w") {
                        why.push("sideways scroll");
                    }
                    if n("mainSh") > n("mainCh") + 1.0 {
                        why.push("the main area overflows its row");
                    }
                    if n("shellSh") > n("shellCh") + 1.0 {
                        why.push("the shell overflows");
                    }
                    if n("lastBottom") > n("mainBottom") + 0.5 {
                        why.push("the last line is below the main area");
                    }
                    if width < 600 {
                        if (n("navBottom0") - n("h")).abs() > 1.0
                            || (n("navBottomEnd") - n("h")).abs() > 1.0
                        {
                            why.push("the tab bar is not at the bottom edge");
                        }
                        if n("lastBottom") > n("navTopEnd") + 0.5 {
                            why.push("the end of the page is behind the tab bar");
                        }
                    } else if n("lastBottom") > n("h") + 0.5 {
                        why.push("the end of the page cannot be scrolled into view");
                    }
                    if !why.is_empty() {
                        bad.push(format!("{path} {width}: {why:?}: {m}"));
                    }
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

const MEASURE_LIVE: &str = "(() => { const root = document.documentElement; const live = document.querySelector('.live').getBoundingClientRect(); const main = document.getElementById('main').getBoundingClientRect(); const g = document.getElementById('live-grid') || document.querySelector('.live-grid'); const gr = g.getBoundingClientRect(); const more = document.querySelector('.live-more').getBoundingClientRect(); const nav = document.querySelector('nav.nav').getBoundingClientRect(); \
  const tiles = Array.from(document.querySelectorAll('.live-tile')).map(t => { const r = t.getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom, r.width, r.height]; }); \
  return { w: innerWidth, h: innerHeight, sw: root.scrollWidth, sh: root.scrollHeight, liveW: live.width, liveBottom: live.bottom, mainBottom: main.bottom, grid: [gr.left, gr.top, gr.right, gr.bottom, gr.width, gr.height], moreTop: more.top, moreBottom: more.bottom, moreText: document.querySelector('.live-more').textContent, navTop: nav.top, visible: Number(g.dataset.visible), total: Number(g.dataset.total), tiles }; })()";

/// What is wrong with the live page now: scroll, a tile outside the grid or empty, a tile count other than
/// the layout's, the grid narrower than the page, or the "+N more" line off screen or behind the tab bar.
fn live_problems(m: &Value, cameras: usize, width: u32) -> Option<String> {
    let n = |k: &str| m[k].as_f64().unwrap();
    let g = |i: usize| m["grid"][i].as_f64().unwrap();
    let tiles = m["tiles"].as_array().unwrap();
    let mut why: Vec<&str> = Vec::new();
    if n("sw") > n("w") || n("sh") > n("h") + 0.5 {
        why.push("the document scrolls");
    }
    if n("liveBottom") > n("mainBottom") + 0.5 {
        why.push("the live page is past the main area");
    }
    if (g(4) - n("liveW")).abs() > 1.0 {
        why.push("the grid is not as wide as the page");
    }
    if usize::try_from(m["total"].as_u64().unwrap()).unwrap() != cameras {
        why.push("data-total is not the camera count");
    }
    if tiles.len() != usize::try_from(m["visible"].as_u64().unwrap()).unwrap() || tiles.is_empty() {
        why.push("the tile count is not the layout's (or zero)");
    }
    if tiles.len() > cameras {
        why.push("more tiles than cameras");
    }
    for t in tiles {
        let e = |i: usize| t[i].as_f64().unwrap();
        if e(4) < 1.0 || e(5) < 1.0 {
            why.push("an empty tile");
        }
        if e(0) < g(0) - 0.5 || e(1) < g(1) - 0.5 || e(2) > g(2) + 0.5 || e(3) > g(3) + 0.5 {
            why.push("a tile outside the grid");
        }
    }
    let hidden = tiles.len() < cameras;
    if hidden && m["moreText"].as_str().unwrap().is_empty() {
        why.push("cameras are hidden and there is no +N more");
    }
    if n("moreBottom") > n("h") + 0.5 || (width < 600 && n("moreBottom") > n("navTop") + 0.5) {
        why.push("the +N more line is off screen or behind the tab bar");
    }
    (!why.is_empty()).then(|| format!("{cameras} cameras at {width}: {why:?}: {m}"))
}

async fn live_fits_with(cameras: usize) {
    tokio::time::timeout(GUARD, async {
        let f = start(cameras).await;
        f.run(async |f| {
            sign_in_and_open(f, "/live", "live").await;
            let mut bad = Vec::new();
            // Wider, then narrower: both directions of the resize history.
            for width in [
                320, 360, 599, 600, 768, 1280, 1920, 1280, 768, 600, 599, 360, 320,
            ] {
                f.set_view(width, Theme::Dark).await.unwrap();
                let m: Value = f.page().evaluate(MEASURE_LIVE).await.unwrap();
                bad.extend(live_problems(&m, cameras, width));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn one_camera_fills_the_live_grid_at_every_width() {
    live_fits_with(1).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn four_cameras_fit_the_live_grid_at_every_width() {
    live_fits_with(4).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn nine_cameras_fit_the_live_grid_with_a_more_line_at_every_width() {
    live_fits_with(9).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn sixteen_cameras_fit_the_live_grid_with_a_more_line_at_every_width() {
    live_fits_with(16).await;
}

/// One camera: the single tile is as large as the grid allows (it touches the grid on at least one axis), so
/// `contain: size` has not left the grid measuring a smaller room than it has.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn one_camera_tile_spans_the_grid_on_one_axis() {
    tokio::time::timeout(GUARD, async {
        let f = start(1).await;
        f.run(async |f| {
            sign_in_and_open(f, "/live", "live").await;
            let mut bad = Vec::new();
            for width in [360, 599, 768, 1280, 1920] {
                f.set_view(width, Theme::Light).await.unwrap();
                let m: Value = f.page().evaluate(MEASURE_LIVE).await.unwrap();
                let g = |i: usize| m["grid"][i].as_f64().unwrap();
                let t = &m["tiles"][0];
                let (tw, th) = (t[4].as_f64().unwrap(), t[5].as_f64().unwrap());
                if (g(4) - tw).abs() > 2.0 && (g(5) - th).abs() > 2.0 {
                    bad.push(format!(
                        "{width}: tile {tw}x{th} in grid {}x{}: {m}",
                        g(4),
                        g(5)
                    ));
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A stale notice (the list refresh failed) appears above the grid after the tiles were laid out: the grid
/// loses height, so the tiles must shrink inside it rather than overflow it onto the "+N more" line or under
/// the tab bar (`contain: size` stops the tiles from growing the grid, so nothing else would hide the overlap).
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_tiles_stay_inside_the_grid_when_a_stale_notice_appears() {
    tokio::time::timeout(GUARD, async {
        let f = start(9).await;
        f.run(async |f| {
            sign_in_and_open(f, "/live", "live").await;
            let mut bad = Vec::new();
            for width in [360, 768, 1280] {
                f.set_view(width, Theme::Light).await.unwrap();
                f.page()
                    .evaluate("(() => { const l = document.querySelector('.live'); const p = document.createElement('p'); p.className = 'stale adv-stale'; p.textContent = 'Not updated for a while: the camera list could not be refreshed, these tiles may be old and the list may have changed since.'; l.insertBefore(p, document.querySelector('.live-grid')); return true; })()")
                    .await
                    .unwrap();
                f.set_view(width + 1, Theme::Light).await.unwrap();
                let m: Value = f.page().evaluate(MEASURE_LIVE).await.unwrap();
                bad.extend(live_problems(&m, 9, width + 1));
                f.page()
                    .evaluate("(() => { document.querySelectorAll('.adv-stale').forEach(e => e.remove()); return true; })()")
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

/// Short windows (a phone in landscape, a laptop with a docked panel): the page is put at `width` x `height`
/// through the same Emulation call the harness uses, and the app's own readiness attribute is awaited (removed
/// first, as `set_view` does), so the grid has been measured again. The live page still fits with no scroll.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn the_live_page_fits_a_short_window() {
    tokio::time::timeout(GUARD, async {
        let f = start(9).await;
        f.run(async |f| {
            sign_in_and_open(f, "/live", "live").await;
            // The page counts the `resize` events it gets. After the removal of the attribute the app can still
            // write it again from an unrelated re-render (a late answer re-notifies a signal) until the `resize`
            // event reaches it; only that event starts the app's settling, so waiting for the attribute alone
            // can pass on the old layout (#632). The wait for the event closes that window.
            f.page()
                .evaluate("(() => { window.__wl_resizes = 0; addEventListener('resize', () => { window.__wl_resizes += 1; }); return true; })()")
                .await
                .unwrap();
            let mut bad = Vec::new();
            for (width, height) in [
                (360, 640),
                (360, 480),
                (599, 360),
                (640, 360),
                (768, 420),
                (1280, 400),
                (1920, 360),
                (360, 260),
            ] {
                f.page()
                    .evaluate("(() => { window.__wl_resizes = 0; document.documentElement.removeAttribute('data-wl-ready'); return true; })()")
                    .await
                    .unwrap();
                f.page()
                    .send(
                        "Emulation.setDeviceMetricsOverride",
                        serde_json::json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false }),
                    )
                    .await
                    .unwrap();
                f.wait_for(&format!("innerWidth === {width} && innerHeight === {height}"))
                    .await
                    .unwrap();
                // Every step changes the size, so a `resize` event is due (a condition, not a time).
                f.wait_for("window.__wl_resizes > 0").await.unwrap();
                f.wait_for(&ready_is("live")).await.unwrap();
                let m: Value = f.page().evaluate(MEASURE_LIVE).await.unwrap();
                bad.extend(live_problems(&m, 9, width).map(|p| format!("h={height}: {p}")));
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// A larger default font (the browser's "large" text setting gives the root 20 px; every size of the shell is
/// in rem): at the phone widths the document still has no sideways scroll, every tab and its label lie inside
/// the viewport, and the brand and the health slot are whole.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by hand until #473 wires the gate-ui step"]
async fn a_larger_default_font_keeps_the_phone_shell_inside_the_viewport() {
    larger_font_case(20).await;
}

/// Chrome's "very large" text setting (24 px root): the same facts as at 20 px.
#[tokio::test]
#[ignore = "fails until #586: very large default font overflows the phone tab bar (main overflows too)"]
async fn a_very_large_default_font_keeps_the_phone_shell_inside_the_viewport() {
    larger_font_case(24).await;
}

async fn larger_font_case(px: u32) {
    tokio::time::timeout(GUARD, async {
        let f = start(0).await;
        f.run(async |f| {
            sign_in_and_open(f, "/settings", "settings").await;
            f.page()
                .evaluate(&format!("(() => {{ document.documentElement.style.fontSize = '{px}px'; return true; }})()"))
                .await
                .unwrap();
            let mut bad = Vec::new();
            for width in [320, 360, 599] {
                f.set_view(width, Theme::Light).await.unwrap();
                let m: Value = f
                    .page()
                    .evaluate("(() => { const cut = e => e.scrollWidth > e.clientWidth; return { fs: getComputedStyle(document.documentElement).fontSize, w: innerWidth, sw: document.documentElement.scrollWidth, brandCut: cut(document.querySelector('.topbar .brand')), healthCut: cut(document.getElementById('slot-health')), labels: Array.from(document.querySelectorAll('nav.nav .label')).map(l => { const r = l.getBoundingClientRect(); const a = l.closest('a').getBoundingClientRect(); return [l.textContent, r.left, r.right, a.left, a.right]; }) }; })()")
                    .await
                    .unwrap();
                let n = |k: &str| m[k].as_f64().unwrap();
                let mut why = Vec::new();
                if m["fs"] != format!("{px}px").as_str() {
                    why.push("the root font size did not apply".to_owned());
                }
                if n("sw") > n("w") {
                    why.push("sideways scroll".to_owned());
                }
                if m["brandCut"].as_bool().unwrap() || m["healthCut"].as_bool().unwrap() {
                    why.push("the brand or the health slot is cut".to_owned());
                }
                for l in m["labels"].as_array().unwrap() {
                    let e = |i: usize| l[i].as_f64().unwrap();
                    if e(1) < e(3) - 0.5 || e(2) > e(4) + 0.5 || e(1) < -0.5 || e(2) > n("w") + 0.5 {
                        why.push(format!("the label {} spills out of its tab", l[0]));
                    }
                }
                if !why.is_empty() {
                    bad.push(format!("{width}: {why:?}: {m}"));
                }
            }
            assert!(bad.is_empty(), "{bad:#?}");
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}
