//! Keyboard-pin follow-ups of #619 (#706): a pointer press that moves focus without a click, the idle limit of keyboard mode.
//! Real Chrome, real CDP input, the real bundle.
//! Loopback only, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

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

async fn tiles(page: &Session) -> Value {
    page.evaluate("[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)")
        .await
        .unwrap()
}

/// A right press and release at (x, y).
async fn right_click(page: &Session, x: f64, y: f64) {
    for (kind, buttons) in [("mousePressed", 2), ("mouseReleased", 0)] {
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": kind, "x": x, "y": y, "button": "right", "buttons": buttons, "clickCount": 1 }),
        )
        .await
        .unwrap();
    }
}

/// A left mouse press (no release) with CDP `modifiers` held at (x, y): Ctrl is 2.
async fn press_with(page: &Session, x: f64, y: f64, modifiers: u32) {
    page.send(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1, "modifiers": modifiers }),
    )
    .await
    .unwrap();
}

fn other_than(a: &str, b: &str) -> String {
    ["cam-sub", "cam-main", "cam-yard"]
        .into_iter()
        .find(|c| *c != a && *c != b)
        .unwrap()
        .to_owned()
}

/// Waits until the page's motion clock has reached `at` (it ticks every second, from `Date`, which `Fixture::advance` moves).
async fn wait_clock(f: &Fixture, at: i64) {
    f.wait_for(&format!("Number({PAGE}?.dataset.motionNow) >= {at}"))
        .await
        .unwrap();
}

async fn advance_and_tick(f: &Fixture, by: Duration) {
    f.advance(by).await.unwrap();
    let now = f
        .page()
        .evaluate("Date.now()")
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    wait_clock(f, now).await;
}

/// Ctrl+left press on a tile that is not pinned (what a macOS Ctrl+click is: a press that makes a context menu, no click) after
/// earlier keyboard use: the pointer's focus move must not pin the tile. No release: no `click` follows.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_ctrl_left_press_on_a_tile_after_keyboard_use_does_not_pin_it() {
    with_live(async |f| {
        open_live(f, 360, 3).await;
        let page = f.page();
        let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
        let shown = shown.as_str().unwrap().to_owned();
        // A keyboard user earlier: Tab from before the grid onto the tile and back out.
        focus(f, "#before").await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, &shown).await;
        press(&page, "Tab", 9, true).await;
        wait_active(f, "before").await;
        let (x, y) = centre(&page, &link_of(&shown)).await;
        press_with(&page, x, y, 2).await;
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
            panic!("a Ctrl+press on {shown} left it pinned; {mover} never shown: {e}")
        });
    })
    .await;
}

/// The idle limit (60 s without a key down): the pin holds for 30 s, a key down restarts the count (40 s later it still holds,
/// 70 s after the Tab), and 70 s after that key it is over: the mover is shown and focus is on a tile.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_keyboard_pin_ends_after_a_minute_without_a_key_down() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        advance_and_tick(f, Duration::from_secs(30)).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "the pin of {shown} ended after 30 s"
        );
        // A key down (an arrow with nowhere to go) restarts the count.
        press(&page, "ArrowRight", 39, false).await;
        advance_and_tick(f, Duration::from_secs(40)).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "the pin of {shown} ended 40 s after a key down"
        );
        advance_and_tick(f, Duration::from_secs(30)).await;
        f.wait_for(&format!(
            "document.querySelector('.live-tile')?.dataset.cameraId === {}",
            json!(mover)
        ))
        .await
        .unwrap_or_else(|e| panic!("the pin of {shown} outlived the idle limit: {e}"));
        wait_active(f, &mover).await;
    })
    .await;
}

/// A mode that expired stays over: a key that is no navigation key (a letter) must not bring the pin back for the tile that now
/// has focus, so motion that is newer still takes the place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_letter_key_after_the_idle_limit_does_not_bring_the_pin_back() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        advance_and_tick(f, Duration::from_secs(61)).await;
        wait_active(f, &mover).await;
        press(&page, "a", 65, false).await;
        let third = other_than(&shown, &mover);
        f.world()
            .open_event(&EventSeed {
                id: 11,
                camera: &third,
                kind: "motion",
                started_at_ms: T0,
                ended_at_ms: None,
            })
            .unwrap();
        f.wait_for(&format!(
            "document.querySelector('.live-tile')?.dataset.cameraId === {}",
            json!(third)
        ))
        .await
        .unwrap_or_else(|e| {
            panic!("a letter after the idle limit pinned {mover}; {third} never shown: {e}")
        });
    })
    .await;
}

/// A right click on the pinned tile ends keyboard mode once it is over (no `click` ever comes for it): the pin drops and motion
/// takes the place, instead of the tile staying pinned until the idle limit.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_right_click_on_the_pinned_tile_ends_the_pin_when_it_is_over() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        right_click(&page, x, y).await;
        f.wait_for(&format!(
            "document.querySelector('.live-tile')?.dataset.cameraId === {}",
            json!(mover)
        ))
        .await
        .unwrap_or_else(|e| {
            panic!("a right click on {shown} left it pinned; {mover} never shown: {e}")
        });
    })
    .await;
}
