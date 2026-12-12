//! The live-tile mask on the real Live page (task #637, ADR 0011 section 5 item 7 and risk 12), through the real Leptos
//! bundle in a real Chrome, the real `wardenlens-api` live routes and a fake hub that serves the synthetic H.264 fixture
//! (`fixtures/testpattern-320x180.mp4`). Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a
//! condition on the page.
//!
//! What it measures: the UI marks the box that holds each moving picture with `data-wl-live` (the tile's `.tile-media`, the
//! full-screen view's `.live-full-media`); the inspector sheet hides what is inside it and paints the box black, without
//! moving it; and a page with **real tiles playing** (the video's frame count grows between the shots) shoots
//! byte-identically.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Two tiles (at most 4, ADR 0011 section 4: the HTTP/1.1 page of the harness holds one WebSocket per tile).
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
    let hub = LiveHub::endless().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    Fixture::start_live(world(), ui, live).await.unwrap()
}

/// Signs in through the real login route and opens `path` at 1280 px, light.
async fn open(f: &Fixture, path: &str, ready: &str) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
    f.open(path).await.unwrap();
    f.wait_for(&format!("{READY} === '{ready}'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
}

/// True once the `<video>` at `selector` has been at `readyState >= 2` and its `currentTime` has advanced by playing (a
/// seek restarts the measure, as in `live_305.rs`). The state sits on `window`.
fn plays(selector: &str) -> String {
    format!(
        r"(() => {{
  const v = document.querySelector({selector:?});
  if (!v) return false;
  const all = (window.__plays ??= {{}});
  const st = (all[{selector:?}] ??= {{ last: null, advanced: false, maxReady: 0, hooked: false }});
  if (!st.hooked) {{
    st.hooked = true;
    v.addEventListener('seeking', () => {{ st.last = null; }});
    v.addEventListener('seeked', () => {{ st.last = null; }});
  }}
  st.maxReady = Math.max(st.maxReady, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) {{
    if (st.last === null) st.last = v.currentTime;
    else if (v.currentTime > st.last + 0.02) st.advanced = true;
  }}
  return st.maxReady >= 2 && st.advanced;
}})()"
    )
}

/// Every tile's picture: not paused, and the frames it has played. The frame count, not `currentTime`: the player's
/// live-edge policy seeks the playhead back now and then (and a seek is not a stall), a count only grows.
const PLAYING: &str = "(() => { const v = [...document.querySelectorAll('.tile-video')]; return { moving: v.length === 2 && v.every((e) => !e.paused), frames: v.map((e) => e.getVideoPlaybackQuality().totalVideoFrames) }; })()";

/// Waits until every tile's picture has played more frames, so that the shot that follows is taken while it plays.
/// Returns the frame counts the pictures had when the wait ended.
async fn advance(page: &wardenlens_e2e::Session) -> serde_json::Value {
    page.evaluate("window.__from = [...document.querySelectorAll('.tile-video')].map((e) => e.getVideoPlaybackQuality().totalVideoFrames)").await.unwrap();
    page.wait_for("(() => { const v = [...document.querySelectorAll('.tile-video')]; return v.length === 2 && v.every((e, i) => !e.seeking && !e.paused && e.getVideoPlaybackQuality().totalVideoFrames > window.__from[i] + 2); })()")
        .await
        .unwrap();
    page.evaluate("[...document.querySelectorAll('.tile-video')].map((e) => e.getVideoPlaybackQuality().totalVideoFrames)").await.unwrap()
}

const TILES: [&str; 2] = [
    ".live-tile[data-camera-id=\"cam-sub\"] .tile-video",
    ".live-tile[data-camera-id=\"cam-main\"] .tile-video",
];

/// The `[data-wl-live]` containers of the page and the `<video>`s inside them, as boxes (x, y, width, height).
const BOXES: &str = "(() => { const r = (e) => { const b = e.getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; }; return { containers: [...document.querySelectorAll('[data-wl-live]')].map(r), videos: [...document.querySelectorAll('[data-wl-live] video')].map(r) }; })()";

/// The boxes with the mask on (the attribute present), then with it removed from every container, then restored: the
/// mask must not move or resize anything. The sheet's rules match only the attribute, so removing it turns the mask off.
async fn boxes_on_and_off(
    page: &wardenlens_e2e::Session,
) -> (serde_json::Value, serde_json::Value) {
    let on = page.evaluate(BOXES).await.unwrap();
    page.evaluate("(() => { for (const e of document.querySelectorAll('[data-wl-live]')) { e.setAttribute('data-wl-was-live', ''); e.removeAttribute('data-wl-live'); } return true; })()")
        .await
        .unwrap();
    let off = page
        .evaluate(&BOXES.replace("[data-wl-live]", "[data-wl-was-live]"))
        .await
        .unwrap();
    page.evaluate("(() => { for (const e of document.querySelectorAll('[data-wl-was-live]')) { e.setAttribute('data-wl-live', ''); e.removeAttribute('data-wl-was-live'); } return true; })()")
        .await
        .unwrap();
    (on, off)
}

/// Criterion 1 and 3: each live tile's container carries `data-wl-live` and keeps its box under the mask, and the page with
/// two real tiles **playing** shoots identically three times (the pictures keep advancing between the shots), then at
/// every width and theme against the committed baselines (`live-playing.<width>.<theme>`, ADR 0011 sections 6 and 7).
/// `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn two_playing_live_tiles_under_the_mask_shoot_identically_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open(f, "/live", "live").await;
            let page = f.page();
            for tile in TILES {
                page.wait_for(&plays(tile)).await.unwrap();
            }
            // The mark: one container per tile, and it is the box that holds the tile's pictures.
            let marked = page
                .evaluate("[...document.querySelectorAll('[data-wl-live]')].map((e) => [e.className, e.parentElement.className.split(' ').includes('live-tile'), e.querySelectorAll('video').length])")
                .await
                .unwrap();
            assert_eq!(
                marked,
                json!([["tile-media", true, 2], ["tile-media", true, 2]]),
                "each tile's picture box (the live video and the recap video) carries data-wl-live"
            );
            // The mask does not move anything.
            let (on, off) = boxes_on_and_off(&page).await;
            assert_eq!(on, off, "masking changed an element's box");
            assert!(on["containers"][0][2].as_f64().unwrap() > 0.0 && on["containers"][0][3].as_f64().unwrap() > 0.0);
            // Three shots while the pictures play (the endless hub keeps the stream coming): before each shot the pictures are
            // waited on until they have advanced, and after it they must have advanced again, so a shot is a shot of a
            // *moving* picture; the three are identical.
            let mut shots = Vec::new();
            for round in 0..3 {
                let at = advance(&page).await;
                let shot = f.shoot().await.unwrap();
                let state = page.evaluate(PLAYING).await.unwrap();
                assert_eq!(state["moving"], true, "shot {round}: a picture was not moving after the shot: {state}");
                assert!(
                    state["frames"].as_array().unwrap().iter().zip(at.as_array().unwrap()).all(|(now, was)| now.as_f64() > was.as_f64()),
                    "shot {round}: the pictures played no frame during the shot ({at} then {state})"
                );
                shots.push(shot);
            }
            assert!(shots[0] == shots[1] && shots[1] == shots[2], "three shots of the playing tiles differ");
            let baselines = f.baselines().unwrap();
            f.matrix("live-playing", &baselines, async |f, width, _theme| {
                // The page's own checks: the tiles that fit this width (the grid shows fewer at 360 px) each hold a masked
                // box and play, so the baseline is a shot of playing tiles and not of a page whose stream stopped. A tile
                // the resize mounted is waited on until it plays.
                f.page()
                    .wait_for("(() => { const v = [...document.querySelectorAll('.tile-video')]; return v.length > 0 && v.every((e) => !e.paused && !e.seeking && e.readyState >= 2 && e.getVideoPlaybackQuality().totalVideoFrames > 2); })()")
                    .await?;
                let state = f
                    .page()
                    .evaluate(&format!(
                        "(() => {{ const c = [...document.querySelectorAll('[data-wl-live]')]; return {{ width: innerWidth === {width}, tiles: c.length === document.querySelectorAll('.tile-video').length && c.length >= 1 && c.length <= 2, black: c.every((e) => getComputedStyle(e).backgroundColor === 'rgb(0, 0, 0)' && getComputedStyle(e).visibility === 'visible'), hidden: [...document.querySelectorAll('[data-wl-live] video')].every((v) => getComputedStyle(v).visibility === 'hidden') }}; }})()"
                    ))
                    .await?;
                assert_eq!(
                    state,
                    json!({ "width": true, "tiles": true, "black": true, "hidden": true }),
                    "the playing, masked tiles at {width} px"
                );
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

/// Criterion 2: the mask covers descendants. A child (and a grandchild) of a masked container that sets `visibility: visible`
/// itself does not show through: the sheet's `!important` descendant rule wins over the child's own non-important value.
/// The container itself keeps painting its box on a solid black background, and nothing moves.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_descendant_that_sets_visibility_visible_does_not_show_through_the_live_mask() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open(f, "/live", "live").await;
            let page = f.page();
            let selector = ".live-tile[data-camera-id=\"cam-sub\"] [data-wl-live]";
            let before = page
                .evaluate(&format!("(() => {{ const b = document.querySelector({selector:?}).getBoundingClientRect(); return [b.x, b.y, b.width, b.height]; }})()"))
                .await
                .unwrap();
            // The CSSOM sets the value (the production CSP refuses a style attribute, not a CSSOM write).
            let state = page
                .evaluate(&format!(
                    "(() => {{ const c = document.querySelector({selector:?}); const child = document.createElement('div'); child.style.setProperty('visibility', 'visible'); child.style.setProperty('position', 'absolute'); child.style.setProperty('inset', '0'); const grand = document.createElement('span'); grand.style.setProperty('visibility', 'visible'); child.appendChild(grand); c.appendChild(child); const cs = getComputedStyle(c); const b = c.getBoundingClientRect(); return {{ child: getComputedStyle(child).visibility, grand: getComputedStyle(grand).visibility, container: cs.visibility, background: cs.backgroundColor, box: [b.x, b.y, b.width, b.height] }}; }})()"
                ))
                .await
                .unwrap();
            assert_eq!(state["child"], "hidden", "a child with visibility: visible shows through the mask");
            assert_eq!(state["grand"], "hidden", "a grandchild with visibility: visible shows through the mask");
            assert_eq!(state["container"], "visible", "the container's own box must paint");
            assert_eq!(state["background"], "rgb(0, 0, 0)");
            assert_eq!(state["box"], before, "the planted children moved the container's box");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 1, the full-screen view: the box that holds the picture carries `data-wl-live`, the controls and the name do not
/// (they stay visible and shot), the box is unchanged by the mask, and three shots of the playing view are identical while
/// the picture advances.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_playing_full_screen_view_shoots_identically_under_the_mask() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            open(f, "/live/cam-sub", "live").await;
            f.wait_for("!!document.querySelector('#live-full')").await.unwrap();
            let page = f.page();
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            let marked = page
                .evaluate("[...document.querySelectorAll('#live-full [data-wl-live]')].map((e) => [e.className, e.parentElement.id, e.contains(document.querySelector('#live-full-video')), e.contains(document.querySelector('.live-full-name')), e.contains(document.querySelector('#live-full-close'))])")
                .await
                .unwrap();
            assert_eq!(
                marked,
                json!([["live-full-media", "live-full", true, false, false]]),
                "the full-screen picture's box, and only it, carries data-wl-live"
            );
            let (on, off) = boxes_on_and_off(&page).await;
            assert_eq!(on, off, "masking changed an element's box");
            let frames = "document.querySelector('#live-full-video').getVideoPlaybackQuality().totalVideoFrames";
            let before = page.evaluate(frames).await.unwrap().as_f64().unwrap();
            let first = f.shoot().await.unwrap();
            let second = f.shoot().await.unwrap();
            let third = f.shoot().await.unwrap();
            assert!(first == second && second == third, "three shots of the playing full-screen view differ");
            page.wait_for(&format!("{frames} > {before} + 2 && !document.querySelector('#live-full-video').paused"))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
