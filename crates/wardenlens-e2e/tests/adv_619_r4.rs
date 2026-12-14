//! Round-4 adversarial browser tests of the live grid's roving tabindex (#619): what ends keyboard mode (a keyboard-made click,
//! a modified arrow, a cancelled touch) and the close of a full screen opened from a pinned tile. Real Chrome, real CDP input, the real bundle.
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

/// Enter on the focused tile link: a key down that carries the text, so the browser activates the link (a click with no
/// pointer behind it).
async fn press_enter(page: &Session) {
    let down = json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r" });
    let up =
        json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
    for params in [down, up] {
        page.send("Input.dispatchKeyEvent", params).await.unwrap();
    }
}

async fn two_frames(page: &Session) {
    page.evaluate_awaited(
        "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))",
    )
    .await
    .unwrap();
}

/// Keyboard only, end to end: Tab onto the pinned tile (motion waits in the overflow), Enter opens it, Escape closes it. No
/// pointer is ever used, so the user is a keyboard user throughout: focus returns to the tile that opened the view, and the tile
/// is still the one shown. (Enter on a link makes a `click`; the window's click listener must not take it for a pointer.)
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn enter_and_escape_on_a_keyboard_pinned_tile_return_focus_to_that_tile() {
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
            press_enter(&page).await;
            f.wait_for(&format!(
                "location.pathname === {} && !!document.getElementById('live-full')",
                json!(format!("/live/{shown}"))
            ))
            .await
            .unwrap();
            two_frames(&page).await;
            let under = page
                .evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
                .await
                .unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
                .await
                .unwrap();
            two_frames(&page).await;
            let tiles = page
                .evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
                .await
                .unwrap();
            assert_eq!(
                (under, tiles, active(&page).await),
                (json!([shown.clone()]), json!([shown.clone()]), json!(shown.clone())),
                "keyboard only (Tab, Enter, Escape): the opener {shown} stays in the grid under the view and gets focus back; {mover} waits"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Keyboard only, the other order: Tab onto the one tile at 360 px, Enter, Escape (focus is back on the tile), and only then
/// motion on an overflow camera. Focus is still a keyboard user's and must not jump to the mover (ticket: a reorder while a
/// tile has focus keeps focus on that tile).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_keyboard_full_screen_round_trip_a_reorder_keeps_focus_on_the_tile() {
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
            focus(f, "#before").await;
            press(&page, "Tab", 9, false).await;
            wait_active(f, &shown).await;
            press_enter(&page).await;
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
                .await
                .unwrap();
            wait_active(f, &shown).await;
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 7, mover);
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
                "document.querySelector('.live-tile[data-camera-id=\"{shown}\"]')?.dataset.motion === 'active' || document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await
            .unwrap();
            two_frames(&page).await;
            let tiles = page
                .evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
                .await
                .unwrap();
            assert_eq!(
                (tiles, active(&page).await),
                (json!([shown.clone()]), json!(shown.clone())),
                "a keyboard user's focus on {shown} jumped when motion on {mover} arrived"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A mouse user opens the one tile full screen and goes back with Alt+Left (the browser's history shortcut; the page sees the
/// arrow key with Alt). Alt+Left is not grid navigation (the grid's own handler ignores Alt), so it must not switch keyboard
/// mode on: after the history close puts focus back on the tile, motion on an overflow camera takes the place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn alt_left_history_close_after_a_mouse_open_does_not_pin() {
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
            // Alt (modifier 1) + ArrowLeft; headless Chrome may or may not act on it, so go back by script if still open.
            press_mod(&page, "ArrowLeft", 37, 1).await;
            page.evaluate("if (location.pathname !== '/live') history.back(); true")
                .await
                .unwrap();
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
                .await
                .unwrap();
            wait_active(f, &shown).await;
            let mover = if shown == "cam-yard" {
                "cam-main"
            } else {
                "cam-yard"
            };
            open_motion(f, 9, mover);
            f.wait_for(&format!(
                "document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await
            .unwrap_or_else(|e| {
                panic!(
                    "after Alt+Left, {shown} stayed pinned and {mover} never took the place: {e}"
                )
            });
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A touch that starts on the keyboard-pinned tile and is cancelled (a scroll, a palm) makes no click: nothing opens, focus and
/// the pinned tile stay, and the mover still waits.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_cancelled_touch_on_the_pinned_tile_changes_nothing() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            let (shown, _mover) = keyboard_pin_one_tile(f).await;
            let page = f.page();
            let at = page
                .evaluate(&format!(
                    "(() => {{ const b = document.querySelector({}).getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; }})()",
                    json!(link_of(&shown))
                ))
                .await
                .unwrap();
            let (x, y) = (
                at.get(0).and_then(Value::as_f64).unwrap(),
                at.get(1).and_then(Value::as_f64).unwrap(),
            );
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchStart", "touchPoints": [{ "x": x, "y": y }] }))
                .await
                .unwrap();
            page.send("Input.dispatchTouchEvent", json!({ "type": "touchCancel", "touchPoints": [] }))
                .await
                .unwrap();
            two_frames(&page).await;
            let tiles = page
                .evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
                .await
                .unwrap();
            let path = page.evaluate("location.pathname").await.unwrap();
            assert_eq!(
                (path, tiles, active(&page).await),
                (json!("/live"), json!([shown.clone()]), json!(shown.clone()))
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
