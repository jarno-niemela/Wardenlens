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

/// A left mouse button press (and, with `release`, the release) at the centre of the element `selector`.
async fn mouse(page: &Session, selector: &str, release: bool) {
    let at = page
        .evaluate(&format!(
            "(() => {{ const b = document.querySelector({}).getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; }})()",
            json!(selector)
        ))
        .await
        .unwrap();
    let x = at.get(0).and_then(serde_json::Value::as_f64).unwrap();
    let y = at.get(1).and_then(serde_json::Value::as_f64).unwrap();
    let kinds: &[&str] = if release {
        &["mousePressed", "mouseReleased"]
    } else {
        &["mousePressed"]
    };
    for kind in kinds {
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 }),
        )
        .await
        .unwrap();
    }
}

/// A plain mouse press on the tab stop tile while the element after the grid has focus is a click, not a Shift+Tab entry: focus
/// goes to the tile that was pressed, not to the last visual tile.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_mouse_press_on_the_stop_tile_with_focus_after_the_grid_is_not_redirected() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            mouse(&page, "#after", true).await;
            wait_active(f, "after").await;
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!(["cam-sub"]));
            mouse(
                &page,
                ".live-tile[data-camera-id=\"cam-sub\"] .tile-open",
                false,
            )
            .await;
            wait_active(f, "cam-sub").await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// At 360 px one tile is shown. A mouse user opens it full screen and closes it with Escape (the close puts focus back on the
/// tile). Motion on a camera in the overflow then takes the shown place: the pin is for keyboard focus only.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_mouse_full_screen_round_trip_motion_on_an_overflow_camera_is_shown() {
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
            f.wait_for("Number(document.getElementById('live-grid').dataset.visible) === 1 && document.querySelectorAll('.live-tile').length === 1")
                .await
                .unwrap();
            let shown = page
                .evaluate("document.querySelector('.live-tile').dataset.cameraId")
                .await
                .unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            mouse(&page, ".live-tile .tile-open", true).await;
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            press(&page, "Escape", "Escape", 27, false, None).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
                .await
                .unwrap();
            wait_active(f, &shown).await;
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 5, mover);
            f.wait_for(&format!("document.querySelector('.live-tile')?.dataset.cameraId === {}", json!(mover)))
                .await
                .unwrap();
            // Focus was not left on the page: it moved to the tile that is now at the old place.
            wait_active(f, mover).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A tile with keyboard focus is pinned, but not while the window is blurred (a wall display nobody is at): after a window blur,
/// motion on an overflow camera takes the one shown place, and focus goes to the tile now there.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_blurred_window_does_not_pin_the_focused_tile() {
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
            f.wait_for("Number(document.getElementById('live-grid').dataset.visible) === 1 && document.querySelectorAll('.live-tile').length === 1")
                .await
                .unwrap();
            let shown = page
                .evaluate("document.querySelector('.live-tile').dataset.cameraId")
                .await
                .unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            focus(f, "#before").await;
            tab(f, false, &shown).await;
            page.evaluate("window.dispatchEvent(new FocusEvent('blur')); true")
                .await
                .unwrap();
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 6, mover);
            f.wait_for(&format!("document.querySelector('.live-tile')?.dataset.cameraId === {}", json!(mover)))
                .await
                .unwrap();
            wait_active(f, mover).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The held Shift+Tab flag is cleared by a window blur, a hidden page and a press, and is never set by Ctrl+Shift+Tab. With the
/// key-up lost, a later script or pointer focus of the tab stop tile coming from after the grid is not a backwards entry.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_lost_shift_tab_key_up_never_redirects_a_later_focus() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            // Headless Chrome gives the page no system focus, and then `focus()` fires no focus events.
            f.page()
                .send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))
                .await
                .unwrap();
            sign_in(f).await;
            open_live(f).await;
            let page = f.page();
            let stop = ".live-tile[data-camera-id=\"cam-sub\"] .tile-open";
            // (what the page is told after the lost key-up, the Shift+Tab modifiers)
            let cases = [
                ("window.dispatchEvent(new FocusEvent('blur')); true", 8_u32),
                ("document.dispatchEvent(new Event('visibilitychange', { bubbles: true })); true", 8),
                ("window.dispatchEvent(new PointerEvent('pointerdown')); true", 8),
                ("true", 10),
            ];
            for (clear, modifiers) in cases {
                focus(f, "#before").await;
                page.send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "rawKeyDown", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9, "modifiers": modifiers }),
                )
                .await
                .unwrap();
                page.evaluate(clear).await.unwrap();
                focus(f, "#after").await;
                wait_active(f, "after").await;
                focus(f, stop).await;
                wait_active(f, "cam-sub").await;
                // The key-up comes at last, as it would have.
                page.send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9 }),
                )
                .await
                .unwrap();
                assert_eq!(page.evaluate(ACTIVE).await.unwrap(), "cam-sub", "after {clear} with modifiers {modifiers}");
            }
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A deep link to a camera's full screen, closed with Escape (not a navigation key): the focus the close puts on the tile in the
/// grid is a script's and pins nothing, so motion on an overflow camera takes the one shown place at 360 px.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_deep_linked_full_screen_closed_with_escape_does_not_pin_the_tile() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            f.set_view(360, Theme::Light).await.unwrap();
            f.open("/live/cam-main").await.unwrap();
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'")).await.unwrap();
            let page = f.page();
            press(&page, "Escape", "Escape", 27, false, None).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full') && document.querySelectorAll('.live-tile').length === 1")
                .await
                .unwrap();
            let shown = page
                .evaluate("document.querySelector('.live-tile').dataset.cameraId")
                .await
                .unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            wait_active(f, &shown).await;
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 8, mover);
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

/// Opens `/live` at 360 px (one tile shown of three) with the sentinels, and returns the camera shown.
async fn open_narrow(f: &Fixture) -> String {
    f.set_view(360, Theme::Light).await.unwrap();
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'"))
        .await
        .unwrap();
    f.wait_for("document.querySelectorAll('.live-tile').length === 1 && innerWidth === 360")
        .await
        .unwrap();
    f.page()
        .evaluate(
            "(() => { const g = document.getElementById('live-grid'); for (const [id, where] of [['before', 'beforebegin'], ['after', 'afterend']]) { const b = document.createElement('button'); b.id = id; b.textContent = id; g.insertAdjacentElement(where, b); } return true; })()",
        )
        .await
        .unwrap();
    let shown = f
        .page()
        .evaluate("document.querySelector('.live-tile').dataset.cameraId")
        .await
        .unwrap();
    shown.as_str().unwrap().to_owned()
}

/// A camera that is not `shown`, to send motion to.
fn other_than(shown: &str) -> &'static str {
    if shown == "cam-yard" {
        "cam-main"
    } else {
        "cam-yard"
    }
}

/// Space on the pinned tile at 360 px with three cameras. A link is not activated by Space (only by Enter): the key makes no
/// `click`, so this does not reach the `detail` rule of the click listener (the keyboard-made clicks on the full-screen close
/// button, Enter and Space on a `<button>`, are covered by `adv_619_r5.rs`). What it proves is that the key itself leaves the pin
/// alone: the tile stays shown, keeps focus and stays pinned when motion arrives on an overflow camera.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn space_on_a_pinned_link_tile_makes_no_click_and_the_pin_holds() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let shown = open_narrow(f).await;
            let page = f.page();
            focus(f, "#before").await;
            press(&page, "Tab", "Tab", 9, false, None).await;
            wait_active(f, &shown).await;
            press(&page, " ", "Space", 32, false, Some(" ")).await;
            let mover = other_than(&shown);
            let shown_static: &'static str = match shown.as_str() {
                "cam-main" => "cam-main",
                "cam-yard" => "cam-yard",
                _ => "cam-sub",
            };
            open_motion(f, 9, mover);
            // The barrier: an older event on the shown camera, sent after the mover's (the socket keeps order).
            f.world()
                .open_event(&EventSeed {
                    id: 10,
                    camera: shown_static,
                    kind: "motion",
                    started_at_ms: T0 - 5 * MIN,
                    ended_at_ms: None,
                })
                .unwrap();
            f.wait_for(&format!("{} === 'active'", tile_attr(&shown, "motion")))
                .await
                .unwrap();
            assert_eq!(
                page.evaluate(&format!(
                    "[location.pathname, [...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId), {ACTIVE}]"
                ))
                .await
                .unwrap(),
                json!(["/live", [shown.clone()], shown.clone()]),
                "Space opened nothing, and the pinned tile {shown} is still shown and focused while {mover} waits"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A right-button press ends keyboard mode: it opens nothing and makes no `click`, so only the press can say the user has
/// turned to the pointer. Then motion on an overflow camera takes the one shown place at 360 px.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_right_button_press_ends_keyboard_mode() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let shown = open_narrow(f).await;
            let page = f.page();
            focus(f, "#before").await;
            press(&page, "Tab", "Tab", 9, false, None).await;
            wait_active(f, &shown).await;
            let at = page
                .evaluate("(() => { const b = document.querySelector('.tile-open').getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; })()")
                .await
                .unwrap();
            let (x, y) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
            for kind in ["mousePressed", "mouseReleased"] {
                page.send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": x, "y": y, "button": "right", "buttons": 2, "clickCount": 1 }),
                )
                .await
                .unwrap();
            }
            let mover = other_than(&shown);
            open_motion(f, 11, mover);
            f.wait_for(&format!(
                "document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// An arrow key pressed outside the grid is not grid navigation: it does not turn keyboard mode on. Focus a script then puts on
/// the tile pins nothing, so motion on an overflow camera takes the one shown place at 360 px.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_arrow_key_outside_the_grid_does_not_turn_keyboard_mode_on() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let shown = open_narrow(f).await;
            let page = f.page();
            focus(f, "#before").await;
            wait_active(f, "before").await;
            press(&page, "ArrowDown", "ArrowDown", 40, false, None).await;
            press(&page, "End", "End", 35, false, None).await;
            focus(f, ".tile-open").await;
            wait_active(f, &shown).await;
            let mover = other_than(&shown);
            open_motion(f, 12, mover);
            f.wait_for(&format!(
                "document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A modified navigation key on a tile is the browser's, not grid navigation: it does not turn keyboard mode on. The tile has
/// focus (a script put it there) and `key` is pressed on it with CDP `modifiers` (Alt 1, Ctrl 2, Meta 4, Shift 8); motion on an
/// overflow camera then takes the one shown place at 360 px.
async fn a_modified_key_pins_nothing(key: &str, vk: u32, modifiers: u32) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(base_world(), ui, live).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let shown = open_narrow(f).await;
            let page = f.page();
            focus(f, ".tile-open").await;
            wait_active(f, &shown).await;
            for kind in ["rawKeyDown", "keyUp"] {
                page.send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": vk, "modifiers": modifiers }),
                )
                .await
                .unwrap();
            }
            let mover = other_than(&shown);
            open_motion(f, 13, mover);
            f.wait_for(&format!(
                "document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn alt_arrow_on_a_tile_does_not_turn_keyboard_mode_on() {
    a_modified_key_pins_nothing("ArrowRight", 39, 1).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn ctrl_end_on_a_tile_does_not_turn_keyboard_mode_on() {
    a_modified_key_pins_nothing("End", 35, 2).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn meta_arrow_on_a_tile_does_not_turn_keyboard_mode_on() {
    a_modified_key_pins_nothing("ArrowRight", 39, 4).await;
}

#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn shift_arrow_on_a_tile_does_not_turn_keyboard_mode_on() {
    a_modified_key_pins_nothing("ArrowRight", 39, 8).await;
}
