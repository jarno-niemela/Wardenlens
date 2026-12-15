//! Round-3 adversarial browser tests of the live grid's roving tabindex (#619): the keyboard-only pin against a pointer press,
//! the default keyboard modality, and focus restoration after layout changes. Real Chrome, real CDP input, the real bundle.
//! Loopback only, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::{Value, json};
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "document.getElementById('live-page')";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;
const ACTIVE: &str = "(() => { const a = document.activeElement; return a?.closest?.('.live-tile')?.dataset.cameraId ?? (a?.id || a?.tagName); })()";
const TAB_ORDER: &str = "[...document.querySelectorAll('.live-tile')].filter((t) => t.querySelector('.tile-open').tabIndex === 0).map((t) => t.dataset.cameraId)";
/// Tiles in visual order (by `data-position`).
const VISUAL: &str = "[...document.querySelectorAll('.live-tile')].sort((a, b) => Number(a.dataset.position) - Number(b.dataset.position)).map((t) => t.dataset.cameraId)";

fn three_world() -> World {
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

fn open_motion(f: &Fixture, eid: u64, camera: &str) {
    f.world()
        .open_event(&EventSeed {
            id: eid,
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

async fn open_live(f: &Fixture, width: u32, n: usize) {
    // Headless Chrome gives the page no system focus, and then `focus()` fires no focus events; emulate a focused window.
    f.page()
        .send(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        )
        .await
        .unwrap();
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(width, Theme::Light).await.unwrap();
    f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'"))
        .await
        .unwrap();
    f.wait_for(&format!(
        "(() => {{ const g = document.getElementById('live-grid'); return !!g && innerWidth === {width} && g.dataset.total === '{n}' && document.querySelectorAll('.live-tile').length === Number(g.dataset.visible); }})()"
    ))
    .await
    .unwrap();
    f.page()
        .evaluate(
            "(() => { const g = document.getElementById('live-grid'); for (const [id, where] of [['before', 'beforebegin'], ['after', 'afterend']]) { const b = document.createElement('button'); b.id = id; b.textContent = id; g.insertAdjacentElement(where, b); } return true; })()",
        )
        .await
        .unwrap();
}

/// CDP modifiers: Alt 1, Ctrl 2, Meta 4, Shift 8.
async fn press_mod(page: &Session, key: &str, vk: u32, modifiers: u32) {
    for kind in ["rawKeyDown", "keyUp"] {
        page.send(
            "Input.dispatchKeyEvent",
            json!({ "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": vk, "modifiers": modifiers }),
        )
        .await
        .unwrap();
    }
}

async fn press(page: &Session, key: &str, vk: u32, shift: bool) {
    press_mod(page, key, vk, if shift { 8 } else { 0 }).await;
}

async fn active(page: &Session) -> Value {
    page.evaluate(ACTIVE).await.unwrap()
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

fn link_of(camera: &str) -> String {
    format!(".live-tile[data-camera-id=\"{camera}\"] .tile-open")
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
    let (x, y) = (
        at.get(0).and_then(Value::as_f64).unwrap(),
        at.get(1).and_then(Value::as_f64).unwrap(),
    );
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

/// At 360 px (one tile shown) a keyboard user Tabs onto the only tile, then motion on an overflow camera arrives: the pin keeps
/// the focused tile. Returns (the focused, pinned camera, the mover waiting in the overflow).
async fn keyboard_pin_one_tile(f: &Fixture) -> (String, String) {
    open_live(f, 360, 3).await;
    let page = f.page();
    let visible = page
        .evaluate("Number(document.getElementById('live-grid').dataset.visible)")
        .await
        .unwrap();
    assert_eq!(visible, json!(1), "precondition: one tile shown at 360 px");
    let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
    let shown = shown.as_str().unwrap().to_owned();
    focus(f, "#before").await;
    press(&page, "Tab", 9, false).await;
    wait_active(f, &shown).await;
    let mover = if shown == "cam-yard" {
        "cam-main"
    } else {
        "cam-yard"
    }
    .to_owned();
    open_motion(f, 7, &mover);
    // Barrier: an older event on the focused camera, sent after the mover's; the socket keeps order.
    f.world()
        .open_event(&EventSeed {
            id: 8,
            camera: &shown,
            kind: "motion",
            started_at_ms: T0 - 5 * MIN,
            ended_at_ms: None,
        })
        .unwrap();
    f.wait_for(&format!(
        "document.querySelector('.live-tile[data-camera-id=\"{shown}\"]')?.dataset.motion === 'active'"
    ))
    .await
    .unwrap();
    assert_eq!(
        active(&page).await,
        json!(shown),
        "precondition: the pin holds"
    );
    (shown, mover)
}

/// Mixed input: keyboard focus pins a tile, then the user clicks that very tile with the mouse. The press ends the pin, so the
/// tile under the pointer is swapped for the motion camera between the press and the release. A click must open the tile that
/// was under the pointer when it was pressed, never another camera (and never nothing).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_click_on_a_keyboard_pinned_tile_opens_that_tile() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let (shown, mover) = keyboard_pin_one_tile(f).await;
            let page = f.page();
            mouse(&page, &link_of(&shown), true).await;
            // Either a full screen opens, or nothing does; wait for the page to settle on one of the two.
            f.wait_for(&format!(
                "location.pathname !== '/live' || (document.querySelector('.live-tile')?.dataset.cameraId === {} && document.activeElement !== document.body)",
                json!(mover)
            ))
            .await
            .unwrap();
            let path = page.evaluate("location.pathname").await.unwrap();
            assert_eq!(
                path,
                json!(format!("/live/{shown}")),
                "the user clicked {shown} (the tile on screen at the press); {mover} had been waiting in the overflow"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The same press, held: after a mouse press on the keyboard-pinned tile, focus is on a tile (not the page) and the tile under
/// the pointer is still the one pressed while the button is down.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_held_press_on_a_keyboard_pinned_tile_does_not_swap_the_tile_under_the_pointer() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let (shown, mover) = keyboard_pin_one_tile(f).await;
            let page = f.page();
            mouse(&page, &link_of(&shown), false).await;
            // A barrier on the page: two animation frames, so any reactive swap has landed.
            page.evaluate_awaited("new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))")
                .await
                .unwrap();
            let under = page
                .evaluate("document.querySelector('.live-tile')?.dataset.cameraId")
                .await
                .unwrap();
            let focused = active(&page).await;
            assert_eq!(
                (under, focused),
                (json!(shown), json!(shown)),
                "while the button is down the pressed tile ({shown}) stays under the pointer and focused; {mover} waits"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A pointer user's focused tile is dropped by a layout change (the window narrows from three shown tiles to one, and the
/// pointer-focused tile is not pinned): focus must go to the tile now at its place, never to the page.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn narrowing_the_window_under_pointer_focus_moves_focus_to_a_shown_tile() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f, 1280, 3).await;
            let page = f.page();
            let last = page.evaluate(&format!("{VISUAL}.at(-1)")).await.unwrap();
            let last = last.as_str().unwrap().to_owned();
            mouse(&page, &link_of(&last), false).await;
            wait_active(f, &last).await;
            page.send(
                "Input.dispatchMouseEvent",
                json!({"type":"mouseReleased","x":0,"y":0,"button":"left","clickCount":1}),
            )
            .await
            .unwrap();
            f.set_view(360, Theme::Light).await.unwrap();
            f.wait_for("(() => { const g = document.getElementById('live-grid'); return Number(g.dataset.visible) === 1 && document.querySelectorAll('.live-tile').length === 1; })()")
                .await
                .unwrap();
            let first = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
            let first = first.as_str().unwrap().to_owned();
            assert_ne!(first, last, "precondition: the focused tile was dropped");
            wait_active(f, &first).await;
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!([first]));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The default modality is "keyboard" until a pointer is seen. A full screen reached by a link (a fresh load of
/// `/live/<camera>`) and closed by the view's own close button, activated without a Tab, arrow, Home or End: the close's
/// scripted refocus must not pin the tile on a one-tile grid, so motion on another camera takes the place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_deep_linked_full_screen_closed_without_navigation_keys_does_not_pin() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            f.page()
                .send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))
                .await
                .unwrap();
            f.set_view(360, Theme::Light).await.unwrap();
            f.open("/live/cam-main").await.unwrap();
            f.wait_for("!!document.getElementById('live-full') && !!document.getElementById('live-full-close')")
                .await
                .unwrap();
            f.wait_for(&format!("{PAGE}?.dataset.motionFeed === 'synced'")).await.unwrap();
            let page = f.page();
            // Close by the script path a remote, an assistive tool or the view itself takes (no pointer, no navigation key).
            page.evaluate("document.getElementById('live-full-close').click(); true").await.unwrap();
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full') && document.querySelectorAll('.live-tile').length === 1")
                .await
                .unwrap();
            let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            let focused = active(&page).await;
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 9, mover);
            f.wait_for(&format!("document.querySelector('.live-tile')?.dataset.cameraId === {}", json!(mover)))
                .await
                .unwrap_or_else(|e| panic!("motion on {mover} never took the one place; {shown} kept it (focus after the close: {focused}): {e}"));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Keyboard pin, then the window blurs (pin off: the mover takes the place, focus moves to it), then the window regains focus.
/// Afterwards exactly one tile is shown, focus is on it, it is the single tab stop, and Tab leaves the grid.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn blur_then_refocus_after_a_pin_leaves_one_consistent_tab_stop() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let (_shown, mover) = keyboard_pin_one_tile(f).await;
            let page = f.page();
            page.evaluate("window.dispatchEvent(new FocusEvent('blur')); true").await.unwrap();
            f.wait_for(&format!("document.querySelector('.live-tile')?.dataset.cameraId === {}", json!(mover)))
                .await
                .unwrap();
            wait_active(f, &mover).await;
            page.evaluate("window.dispatchEvent(new FocusEvent('focus')); true").await.unwrap();
            page.evaluate_awaited("new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))")
                .await
                .unwrap();
            let tiles = page
                .evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
                .await
                .unwrap();
            let got = (tiles, active(&page).await, page.evaluate(TAB_ORDER).await.unwrap());
            assert_eq!(got, (json!([mover.clone()]), json!(mover.clone()), json!([mover.clone()])));
            press(&page, "Tab", 9, false).await;
            assert_eq!(active(&page).await, json!("after"));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A complete Shift+Tab (key-down and key-up both seen) clears the held flag by its key-up alone: no other key, press, blur or
/// hidden page comes in between. A later scripted focus of the tab stop tile, coming from after the grid, is not a backwards
/// entry and is not redirected to the last tile. (Isolates the key-up clear; the lost-key-up tests never reach it alone.)
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_shift_tab_key_up_alone_ends_the_backwards_entry() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f, 1280, 3).await;
            let page = f.page();
            focus(f, "#after").await;
            wait_active(f, "after").await;
            press(&page, "Tab", 9, true).await;
            wait_active(f, "cam-yard").await;
            focus(f, "#after").await;
            wait_active(f, "after").await;
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!(["cam-sub"]));
            focus(f, &link_of("cam-sub")).await;
            assert_eq!(
                active(&page).await,
                json!("cam-sub"),
                "a script focus after the key-up is not redirected"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// One-tile grid, mouse user: the opener is pushed out of the shown set by motion while its full screen is open. Closing (by
/// mouse) cannot return focus to the opener, which is gone: focus goes to the tile now at its place, never to the page, and that
/// tile is the one tab stop.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn closing_full_screen_after_motion_moved_the_opener_out_focuses_the_tile_in_its_place() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            open_live(f, 360, 3).await;
            let page = f.page();
            let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            mouse(&page, &link_of(&shown), true).await;
            f.wait_for("!!document.getElementById('live-full')")
                .await
                .unwrap();
            let mover = if shown == "cam-yard" {
                "cam-main"
            } else {
                "cam-yard"
            };
            open_motion(f, 11, mover);
            f.wait_for(&format!(
                "document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await
            .unwrap();
            mouse(&page, "#live-full-close", true).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
                .await
                .unwrap();
            wait_active(f, mover).await;
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!([mover]));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
