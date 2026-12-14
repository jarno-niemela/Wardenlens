//! Keyboard focus follows the visual order of the live grid (#619), through the real Leptos bundle in a real Chrome. A motion
//! reorder places a tile by CSS `order` and leaves the DOM in the registry's order (a moved `<video>` pauses), so the grid keeps
//! one tile link in the tab order (a roving tabindex) and moves focus itself on Tab, the arrows, Home and End.
//!
//! The world: `cam-sub` "Front door", `cam-main` "Garage" and `cam-yard` "Back yard" (registry order). An open motion event on
//! `cam-main` moves it first: visual order `cam-main`, `cam-sub`, `cam-yard`; the DOM stays `cam-sub`, `cam-main`, `cam-yard`.
//!
//! Two sentinel buttons are put just before and just after the grid, to stand for "the element before" and "the element after"
//! it. Loopback only, no sleeps: every wait is a condition on the page.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('live-page')";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;
/// Who has focus: the camera id of a tile link, else the element's id (`before`, `after`), else the tag.
const ACTIVE: &str = "(() => { const a = document.activeElement; return a?.closest?.('.live-tile')?.dataset.cameraId ?? a?.id ?? a?.tagName; })()";
/// The camera ids whose link is in the tab order, in the DOM's order.
const TAB_ORDER: &str = "[...document.querySelectorAll('.live-tile')].filter((t) => t.querySelector('.tile-open').tabIndex === 0).map((t) => t.dataset.cameraId)";

fn base_world() -> World {
    let run = Run {
        ago_ms: 10 * MIN,
        segments: 30,
    };
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_camera("cam-yard", "Back yard")
        .unwrap()
        .with_recordings("cam-main", &[run])
        .unwrap()
        .with_recordings("cam-yard", &[run])
        .unwrap()
        .with_events()
}

fn open_motion(f: &Fixture, id: u64, camera: &'static str) {
    f.world()
        .open_event(&EventSeed {
            id,
            camera,
            kind: "motion",
            started_at_ms: T0 - MIN,
            ended_at_ms: None,
        })
        .unwrap();
}

async fn sign_in(f: &Fixture) {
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
}

/// Opens the grid at 1280 px, waits for the event socket's snapshot and puts the two sentinels around the grid.
async fn open_live(f: &Fixture) {
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
    f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'"))
        .await
        .unwrap();
    f.page()
        .evaluate(
            "(() => { const g = document.getElementById('live-grid'); for (const [id, where] of [['before', 'beforebegin'], ['after', 'afterend']]) { const b = document.createElement('button'); b.id = id; b.textContent = id; g.insertAdjacentElement(where, b); } return true; })()",
        )
        .await
        .unwrap();
}

fn tile_attr(camera: &str, name: &str) -> String {
    format!("document.querySelector('.live-tile[data-camera-id=\"{camera}\"]')?.dataset.{name}")
}

/// Moves `cam-main` first and waits until the page has placed it.
async fn reorder_main_first(f: &Fixture) {
    open_motion(f, 1, "cam-main");
    f.wait_for(&format!("{} === '0'", tile_attr("cam-main", "position")))
        .await
        .unwrap();
    f.wait_for(&format!("{} === '1'", tile_attr("cam-sub", "position")))
        .await
        .unwrap();
}

async fn press(page: &Session, key: &str, code: &str, vk: u32, shift: bool, text: Option<&str>) {
    let modifiers = if shift { 8 } else { 0 };
    let down = if text.is_some() {
        "keyDown"
    } else {
        "rawKeyDown"
    };
    for kind in [down, "keyUp"] {
        let params = match text {
            Some(t) if kind == down => {
                json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers, "text": t })
            }
            _ => {
                json!({ "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": modifiers })
            }
        };
        page.send("Input.dispatchKeyEvent", params).await.unwrap();
    }
}

async fn tab(f: &Fixture, shift: bool, expect: &str) {
    press(&f.page(), "Tab", "Tab", 9, shift, None).await;
    wait_active(f, expect).await;
}

async fn arrow(f: &Fixture, key: &str, vk: u32, expect: &str) {
    press(&f.page(), key, key, vk, false, None).await;
    wait_active(f, expect).await;
}

async fn wait_active(f: &Fixture, expect: &str) {
    f.wait_for(&format!("{ACTIVE} === {}", json!(expect)))
        .await
        .unwrap();
}

async fn focus(f: &Fixture, selector: &str) {
    f.page()
        .evaluate(&format!(
            "document.querySelector({}).focus()",
            json!(selector)
        ))
        .await
        .unwrap();
}

/// After a motion reorder the DOM is `sub, main, yard` and the visual order is `main, sub, yard`. Tab from the element before the
/// grid enters at the first visual tile, walks the rest in visual order and then leaves to the element after the grid;
/// Shift+Tab walks back the same way and leaves to the element before.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn tab_and_shift_tab_walk_the_tiles_in_visual_order_and_leave_the_grid() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            assert_eq!(
                page.evaluate(TAB_ORDER).await.unwrap(),
                json!(["cam-sub"]),
                "before any motion the first tile (registry order) is the one tab stop"
            );
            reorder_main_first(f).await;
            assert_eq!(
                page.evaluate(
                    "[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)"
                )
                .await
                .unwrap(),
                json!(["cam-sub", "cam-main", "cam-yard"]),
                "the DOM keeps the registry's order"
            );
            f.wait_for(&format!("JSON.stringify({TAB_ORDER}) === '[\"cam-main\"]'"))
                .await
                .unwrap();
            // Forward: into the grid at the first visual tile, through the rest, out to the element after.
            focus(f, "#before").await;
            tab(f, false, "cam-main").await;
            tab(f, false, "cam-sub").await;
            tab(f, false, "cam-yard").await;
            tab(f, false, "after").await;
            // The grid is left: the next entry is at the first visual tile again.
            f.wait_for(&format!("JSON.stringify({TAB_ORDER}) === '[\"cam-main\"]'"))
                .await
                .unwrap();
            // Backward from the last tile: the visual order reversed, then out to the element before.
            focus(f, ".live-tile[data-camera-id=\"cam-yard\"] .tile-open").await;
            wait_active(f, "cam-yard").await;
            tab(f, true, "cam-sub").await;
            tab(f, true, "cam-main").await;
            tab(f, true, "before").await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A reorder while a tile has focus keeps focus on that tile (no jump, no scroll jump), the tab stop follows it, and Tab goes on in
/// the new visual order from there.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_reorder_under_focus_keeps_focus_on_the_tile_and_the_tab_stop_follows() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            focus(f, "#before").await;
            tab(f, false, "cam-sub").await;
            let scroll = page.evaluate("[scrollX, scrollY]").await.unwrap();
            // `cam-yard` moves first: the focused `cam-sub` goes from the first place to the second.
            open_motion(f, 2, "cam-yard");
            f.wait_for(&format!("{} === '0'", tile_attr("cam-yard", "position")))
                .await
                .unwrap();
            f.wait_for(&format!("{} === '1'", tile_attr("cam-sub", "position")))
                .await
                .unwrap();
            assert_eq!(page.evaluate(ACTIVE).await.unwrap(), "cam-sub", "no jump");
            assert_eq!(
                page.evaluate("[scrollX, scrollY]").await.unwrap(),
                scroll,
                "no scroll jump"
            );
            assert_eq!(
                page.evaluate(TAB_ORDER).await.unwrap(),
                json!(["cam-sub"]),
                "the tab stop is the focused tile"
            );
            // On from there in the new order: the third place is `cam-main`.
            tab(f, false, "cam-main").await;
            tab(f, true, "cam-sub").await;
            tab(f, true, "cam-yard").await;
            tab(f, true, "before").await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The arrows, Home and End move in visual order and stop at the ends; Enter on the focused tile opens it full screen, as a click
/// does.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn arrows_home_and_end_follow_the_visual_order_and_enter_still_opens_the_tile() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            reorder_main_first(f).await;
            focus(f, "#before").await;
            tab(f, false, "cam-main").await;
            arrow(f, "ArrowRight", 39, "cam-sub").await;
            arrow(f, "ArrowRight", 39, "cam-yard").await;
            // The end: nothing moves (the arrow is not taken).
            press(&page, "ArrowRight", "ArrowRight", 39, false, None).await;
            assert_eq!(page.evaluate(ACTIVE).await.unwrap(), "cam-yard");
            arrow(f, "ArrowLeft", 37, "cam-sub").await;
            arrow(f, "Home", 36, "cam-main").await;
            press(&page, "ArrowLeft", "ArrowLeft", 37, false, None).await;
            assert_eq!(page.evaluate(ACTIVE).await.unwrap(), "cam-main");
            arrow(f, "End", 35, "cam-yard").await;
            // Down and Up move by a row: with the grid's columns read from the page.
            let columns = page
                .evaluate("Number(document.getElementById('live-grid').dataset.columns)")
                .await
                .unwrap()
                .as_u64()
                .unwrap();
            if columns == 1 {
                arrow(f, "ArrowUp", 38, "cam-sub").await;
                arrow(f, "ArrowDown", 40, "cam-yard").await;
            } else {
                // One row: Down has nowhere to go.
                press(&page, "ArrowDown", "ArrowDown", 40, false, None).await;
                assert_eq!(page.evaluate(ACTIVE).await.unwrap(), "cam-yard");
            }
            // Enter on the focused tile opens its full-screen view.
            press(&page, "Enter", "Enter", 13, false, Some("\r")).await;
            f.wait_for("location.pathname === '/live/cam-yard'")
                .await
                .unwrap();
            f.wait_for("document.getElementById('live-full')?.dataset.view === 'live'")
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Overflow: at 360 px fewer tiles are shown than there are cameras. A camera in "+N more" that gets motion would take the focused
/// tile's place; the focused tile is pinned instead, so focus stays on its link (not the page) and the camera with motion waits in
/// the overflow until focus leaves the grid, then takes its place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_camera_in_the_overflow_with_motion_does_not_push_the_focused_tile_out() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            f.set_view(360, Theme::Light).await.unwrap();
            f.wait_for("Number(document.getElementById('live-grid').dataset.visible) < 3 && document.querySelectorAll('.live-tile').length === Number(document.getElementById('live-grid').dataset.visible)")
                .await
                .unwrap();
            let shown = page
                .evaluate("document.querySelector('.live-tile').dataset.cameraId")
                .await
                .unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            focus(f, "#before").await;
            tab(f, false, &shown).await;
            // A camera that is not shown gets motion.
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 3, mover);
            // An older event on the focused camera, sent after the mover's, is the barrier: the socket delivers in order, so once
            // the focused tile is `active` the mover's event has been applied (and, newest first, outranks the focused tile).
            f.world()
                .open_event(&EventSeed {
                    id: 4,
                    camera: &shown,
                    kind: "motion",
                    started_at_ms: T0 - 5 * MIN,
                    ended_at_ms: None,
                })
                .unwrap();
            f.wait_for(&format!("{} === 'active'", tile_attr(&shown, "motion")))
                .await
                .unwrap();
            assert_eq!(page.evaluate(ACTIVE).await.unwrap(), json!(shown), "focus is kept");
            assert_eq!(
                page.evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)").await.unwrap(),
                json!([shown.clone()]),
                "the focused tile holds its place"
            );
            // Tab leaves the grid; the pin ends and the camera with motion takes the place.
            tab(f, false, "after").await;
            f.wait_for(&format!("document.querySelector('.live-tile')?.dataset.cameraId === {}", json!(mover)))
                .await
                .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
