//! Round-5 adversarial browser tests of the live grid's roving tabindex (#619): other buttons, other pointers, keyboard-made
//! clicks on the close button, scripted clicks and keys that must not turn keyboard mode on. Real Chrome, real CDP input, the real bundle.
//! Loopback only, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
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

/// Runs `body` against a signed-in live page of the three-camera world, under the hang guard.
async fn with_live(body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(three_world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            sign_in(f).await;
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

async fn centre(page: &Session, selector: &str) -> (f64, f64) {
    let at = page
        .evaluate(&format!(
            "(() => {{ const b = document.querySelector({}).getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; }})()",
            json!(selector)
        ))
        .await
        .unwrap();
    (
        at.get(0).and_then(Value::as_f64).unwrap(),
        at.get(1).and_then(Value::as_f64).unwrap(),
    )
}

/// A mouse event of `kind` with `button` ("left", "middle", "right") at (x, y).
async fn mouse_at(page: &Session, kind: &str, x: f64, y: f64, button: &str) {
    let buttons = match (kind, button) {
        ("mouseReleased", _) => 0,
        (_, "left") => 1,
        (_, "right") => 2,
        _ => 4,
    };
    page.send(
        "Input.dispatchMouseEvent",
        json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": 1 }),
    )
    .await
    .unwrap();
}

async fn tiles(page: &Session) -> Value {
    page.evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
        .await
        .unwrap()
}

/// Records the camera of the tile each event of `kinds` lands on, in `window.__seen`.
async fn record(page: &Session, kinds: &[&str]) {
    page.evaluate(&format!(
        "(() => {{ window.__seen = []; for (const k of {}) addEventListener(k, (e) => window.__seen.push([k, e.target?.closest?.('.live-tile')?.dataset.cameraId ?? null]), true); return true; }})()",
        json!(kinds)
    ))
    .await
    .unwrap();
}

/// A key press with the text it types (so the browser acts on it: Enter activates, Space presses a button).
async fn press_text(page: &Session, key: &str, code: &str, vk: u32, text: &str) {
    let down = json!({ "type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "text": text });
    let up = json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk });
    for params in [down, up] {
        page.send("Input.dispatchKeyEvent", params).await.unwrap();
    }
}

async fn wait_full(f: &Fixture, camera: &str) {
    f.wait_for(&format!(
        "location.pathname === {} && !!document.getElementById('live-full')",
        json!(format!("/live/{camera}"))
    ))
    .await
    .unwrap();
}

async fn wait_closed(f: &Fixture) {
    f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
        .await
        .unwrap();
}

/// A right press on the keyboard-pinned tile (the user is about to pick "Open link in new tab" for the camera they see) must not
/// swap the tile under the pointer: the context menu has to be the pressed tile's. The press does not end keyboard mode until the
/// gesture is over (#706), so the pin holds for `mouseup` and `auxclick` and the tile stays where the pointer is.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_right_press_on_the_pinned_tile_keeps_that_tile_under_the_pointer() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        record(&page, &["contextmenu", "mousedown", "mouseup"]).await;
        mouse_at(&page, "mousePressed", x, y, "right").await;
        two_frames(&page).await;
        let under = page
            .evaluate(&format!(
                "document.elementFromPoint({x}, {y})?.closest('.live-tile')?.dataset.cameraId ?? null"
            ))
            .await
            .unwrap();
        mouse_at(&page, "mouseReleased", x, y, "right").await;
        two_frames(&page).await;
        let seen = page.evaluate("window.__seen").await.unwrap();
        assert_eq!(
            (under, seen.clone()),
            (
                json!(shown.clone()),
                json!([["mousedown", shown.clone()], ["contextmenu", shown.clone()], ["mouseup", shown.clone()]])
            ),
            "a right press on {shown} swapped the tile under the pointer for {mover}: {seen}"
        );
    })
    .await;
}

/// The same with the middle button (a middle click on a link opens it in a new tab): the release and the `auxclick` must land on
/// the pressed tile.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_middle_press_on_the_pinned_tile_keeps_that_tile_under_the_pointer() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        record(&page, &["mousedown", "mouseup", "auxclick"]).await;
        // A real middle click on a link opens it in a new tab, a page target the harness refuses at the end of the test (#706):
        // the page cancels the default action, which leaves every event this test asserts on untouched.
        page.evaluate("addEventListener('auxclick', (e) => e.preventDefault(), true); true")
            .await
            .unwrap();
        mouse_at(&page, "mousePressed", x, y, "middle").await;
        two_frames(&page).await;
        mouse_at(&page, "mouseReleased", x, y, "middle").await;
        two_frames(&page).await;
        let seen = page.evaluate("window.__seen").await.unwrap();
        assert_eq!(
            seen,
            json!([
                ["mousedown", shown.clone()],
                ["mouseup", shown.clone()],
                ["auxclick", shown.clone()]
            ]),
            "a middle click on {shown} did not land on {shown} (mover {mover})"
        );
    })
    .await;
}

/// Keyboard only: Enter on the pinned tile opens it, Enter on the close button (a keyboard click, `detail` 0) closes it. Focus is
/// back on the opener and the pin holds while the mover waits.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn enter_on_the_close_button_returns_focus_to_the_pinned_opener() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        focus(f, ".live-full-close").await;
        f.wait_for("document.activeElement?.classList.contains('live-full-close')")
            .await
            .unwrap();
        press_text(&page, "Enter", "Enter", 13, "\r").await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "Enter on the close button dropped the pin of {shown} ({mover} waits)"
        );
    })
    .await;
}

/// The same with Space on the close button (a button's keyboard click comes on the key up).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn space_on_the_close_button_returns_focus_to_the_pinned_opener() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        focus(f, ".live-full-close").await;
        f.wait_for("document.activeElement?.classList.contains('live-full-close')")
            .await
            .unwrap();
        press_text(&page, " ", "Space", 32, " ").await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "Space on the close button dropped the pin of {shown} ({mover} waits)"
        );
    })
    .await;
}

/// Keyboard open, mouse close: the mouse click on the close button (`detail` 1) ends keyboard mode, so motion wins. Focus must
/// still land on a tile (the one now at the opener's place), never on the page.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_mouse_click_on_the_close_button_after_a_keyboard_open_puts_focus_on_the_tile_now_shown()
{
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        let (x, y) = centre(&page, ".live-full-close").await;
        mouse_at(&page, "mousePressed", x, y, "left").await;
        mouse_at(&page, "mouseReleased", x, y, "left").await;
        wait_closed(f).await;
        f.wait_for(&format!(
            "document.querySelector('.live-tile')?.dataset.cameraId === {}",
            json!(mover)
        ))
        .await
        .unwrap();
        wait_active(f, &mover).await;
    })
    .await;
}

/// A scripted `click()` on the pinned tile (assistive technology activates the same way: no pointer, `detail` 0) opens that tile
/// and is not a pointer: after Escape focus is back on it and the pin holds.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_scripted_click_on_the_pinned_tile_opens_it_and_keeps_keyboard_mode() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        page.evaluate(&format!(
            "document.querySelector({}).click(); true",
            json!(link_of(&shown))
        ))
        .await
        .unwrap();
        wait_full(f, &shown).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "after a scripted click and Escape, {shown} lost the pin to {mover}"
        );
    })
    .await;
}

/// A touch tap on the keyboard-pinned tile opens that tile (not the mover that takes its place once keyboard mode ends).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_touch_tap_on_the_pinned_tile_opens_that_tile() {
    with_live(async |f| {
        let (shown, _mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        page.send(
            "Input.dispatchTouchEvent",
            json!({ "type": "touchStart", "touchPoints": [{ "x": x, "y": y }] }),
        )
        .await
        .unwrap();
        page.send(
            "Input.dispatchTouchEvent",
            json!({ "type": "touchEnd", "touchPoints": [] }),
        )
        .await
        .unwrap();
        wait_full(f, &shown).await;
    })
    .await;
}

/// The keyboard's context-menu key is keyboard use: it makes no pointer press, so the pin holds.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_context_menu_key_on_the_pinned_tile_keeps_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_mod(&page, "ContextMenu", 93, 0).await;
        page.evaluate("document.activeElement.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); true")
            .await
            .unwrap();
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "the context-menu key dropped the pin of {shown} ({mover} waits)"
        );
    })
    .await;
}

/// Keys that are not grid navigation leave keyboard mode off: an IME's "Process" key, AltGr+Tab (reported as Ctrl+Alt), and
/// arrows, Home and End pressed in the full-screen view. A mouse user opens the one tile, presses them in the view, closes with
/// Escape: focus a script put back pins nothing, and motion takes the place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn keys_in_the_full_screen_view_and_ime_keys_do_not_turn_keyboard_mode_on() {
    with_live(async |f| {
        open_live(f, 360, 3).await;
        let page = f.page();
        let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
        let shown = shown.as_str().unwrap().to_owned();
        mouse(&page, &link_of(&shown), true).await;
        wait_full(f, &shown).await;
        focus(f, ".live-full-close").await;
        for (key, vk) in [
            ("ArrowLeft", 37),
            ("ArrowDown", 40),
            ("Home", 36),
            ("End", 35),
            ("Process", 229),
        ] {
            press_mod(&page, key, vk, 0).await;
        }
        press_mod(&page, "Tab", 9, 3).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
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
        .unwrap();
    })
    .await;
}

/// A press that starts on a tile the mouse focused and is dragged off (no click) leaves the user a pointer user: the press-and-drag
/// must not leave the tile pinned for good. The focus move that came with the press ends keyboard mode (#706).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_press_dragged_off_a_mouse_focused_tile_does_not_pin_it() {
    with_live(async |f| {
        open_live(f, 360, 3).await;
        let page = f.page();
        let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
        let shown = shown.as_str().unwrap().to_owned();
        // A keyboard user earlier (Tab from before the grid onto the tile and back out).
        focus(f, "#before").await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, &shown).await;
        press(&page, "Tab", 9, true).await;
        wait_active(f, "before").await;
        // Then the mouse: press the tile, drag off it to the "after" button, release there.
        let (x, y) = centre(&page, &link_of(&shown)).await;
        let (ax, ay) = centre(&page, "#after").await;
        mouse_at(&page, "mousePressed", x, y, "left").await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": ax, "y": ay, "button": "left", "buttons": 1 }),
        )
        .await
        .unwrap();
        mouse_at(&page, "mouseReleased", ax, ay, "left").await;
        two_frames(&page).await;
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
            panic!("a mouse press-and-drag on {shown} left it pinned; {mover} never shown: {e}")
        });
    })
    .await;
}
