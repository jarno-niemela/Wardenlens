//! Adversarial browser tests of the #706 keyboard-pin follow-ups (round 1): the idle limit against a full-screen view and a
//! clock stepped back, a lost right-button release, a drag off the pinned tile, listener cleanup, presses in a two-tile grid.
//! Real Chrome, real CDP input, the real bundle. Loopback only, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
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
    with_live_world(three_world(), body).await;
}

/// [`with_live`] against `world`.
async fn with_live_world(world: World, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world, dist::load_default().unwrap(), live)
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

/// Moves the page clock to `ms` (backwards as well, which `Fixture::advance` never does: a wall clock stepped back by NTP or a
/// user), and waits for the page's motion clock to read exactly that instant.
async fn set_page_clock(f: &Fixture, ms: i64) {
    f.page()
        .evaluate(&format!(
            "globalThis[Symbol.for('wardenlens.clock.set')]({ms}); true"
        ))
        .await
        .unwrap();
    f.wait_for(&format!("Number({PAGE}?.dataset.motionNow) === {ms}"))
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
    f.wait_for(&format!("Number({PAGE}?.dataset.motionNow) >= {now}"))
        .await
        .unwrap();
}

async fn wait_first_tile(f: &Fixture, camera: &str, why: &str) {
    f.wait_for(&format!(
        "document.querySelector('.live-tile')?.dataset.cameraId === {}",
        json!(camera)
    ))
    .await
    .unwrap_or_else(|e| panic!("{why}: {camera} never shown: {e}"));
}

/// A keyboard user opens the pinned tile full screen with Enter and watches it for more than a minute (what a full-screen view
/// is for), then closes it with Escape. The #619 rule: Escape puts focus back on the opener. The idle limit must not drop the
/// pin under the open view (the grid is covered, so the kiosk concern does not apply there).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn escape_after_watching_a_full_screen_camera_for_over_a_minute_returns_focus_to_the_opener()
{
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        advance_and_tick(f, Duration::from_secs(61)).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "Escape after 61 s of full-screen viewing put focus on {:?}, not the opener {shown} (mover {mover}); tiles {}",
            active(&page).await,
            tiles(&page).await
        );
    })
    .await;
}

/// The same as above, closed with the close button from the keyboard (the view puts focus on it; Enter on it makes a `click` with
/// `detail` 0, the keyboard's): the opener, not the mover, gets focus back.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_close_button_after_watching_a_full_screen_camera_for_over_a_minute_returns_focus_to_the_opener()
 {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        advance_and_tick(f, Duration::from_secs(61)).await;
        f.wait_for("document.activeElement?.classList.contains('live-full-close')")
            .await
            .unwrap();
        press_enter(&page).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "the close button after 61 s of full-screen viewing put focus on {:?}, not the opener {shown} (mover {mover}); tiles {}",
            active(&page).await,
            tiles(&page).await
        );
    })
    .await;
}

/// The doc of `keyboard_fresh`: "a clock that went backwards counts as recent (a key just pressed), never as expired". A key
/// just pressed expires 60 s later. The wall clock steps back an hour (NTP, a user), then two minutes pass with no key: the pin
/// must be over and the mover shown, not held for the hour the clock went back.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_wall_clock_stepped_back_does_not_hold_the_pin_past_the_idle_limit() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let back = T0 - 60 * MIN;
        set_page_clock(f, back).await;
        set_page_clock(f, back + 2 * MIN).await;
        wait_first_tile(
            f,
            &mover,
            &format!(
                "two minutes without a key after the clock stepped back, {shown} is still pinned"
            ),
        )
        .await;
    })
    .await;
}

/// Control for the test above: the same helper moving the clock forward two minutes ends the pin (so the failure above is the
/// step back, not the helper).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn control_the_page_clock_moved_forward_two_minutes_ends_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        set_page_clock(f, T0 + 2 * MIN).await;
        wait_first_tile(f, &mover, &format!("{shown} still pinned two minutes on")).await;
    })
    .await;
}

/// A right press whose release never reaches the page (Chrome on Linux and macOS opens the context menu on the press, and the
/// menu takes the release). The user then moves the mouse with no button down: the gesture is over, so keyboard mode must end
/// and motion take the place, not only at the idle limit.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_right_press_whose_release_is_lost_still_ends_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        mouse_at(&page, "mousePressed", x, y, "right").await;
        two_frames(&page).await;
        let (ax, ay) = centre(&page, "#after").await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": ax, "y": ay, "button": "none", "buttons": 0 }),
        )
        .await
        .unwrap();
        two_frames(&page).await;
        let (lx, ly) = centre(&page, "#before").await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": lx, "y": ly, "button": "none", "buttons": 0 }),
        )
        .await
        .unwrap();
        wait_first_tile(
            f,
            &mover,
            &format!("a right press on {shown} with a lost release left the pin on"),
        )
        .await;
    })
    .await;
}

/// A left press on the keyboard-pinned (already focused) tile dragged off and released on the "after" button: no focus move
/// into the grid, so only the click (if any) can end the mode. The user is a pointer user now; the pin must end.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_press_on_the_pinned_tile_dragged_off_ends_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        let (ax, ay) = centre(&page, "#after").await;
        // A link is draggable: a real drag off it is a native drag-and-drop (pointercancel, no click). Intercepted here so the
        // CDP input does not wait on the native drag.
        page.send("Input.setInterceptDrags", json!({ "enabled": true }))
            .await
            .unwrap();
        record(&page, &["pointercancel", "pointerup", "dragstart", "click", "focusin"]).await;
        mouse_at(&page, "mousePressed", x, y, "left").await;
        for step in 1..=5_i32 {
            let t = f64::from(step) / 5.0;
            page.send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x + (ax - x) * t, "y": y + (ay - y) * t, "button": "left", "buttons": 1 }),
            )
            .await
            .unwrap();
        }
        mouse_at(&page, "mouseReleased", ax, ay, "left").await;
        two_frames(&page).await;
        let seen = page.evaluate("window.__seen").await.unwrap();
        wait_first_tile(
            f,
            &mover,
            &format!("a press on the pinned {shown} dragged off left the pin on (events {seen})"),
        )
        .await;
    })
    .await;
}

/// The window listeners of the live page (keydown, keyup, pointerdown, pointerup, click, blur, focus, visibilitychange) are
/// removed when the page goes: two round trips to another section and back leave the same number as one visit.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn leaving_the_live_page_removes_its_window_listeners() {
    with_live(async |f| {
        open_live(f, 360, 3).await;
        let page = f.page();
        let count = async || -> Value {
            let win = page
                .send("Runtime.evaluate", json!({ "expression": "window" }))
                .await
                .unwrap();
            let id = win
                .pointer("/result/objectId")
                .and_then(Value::as_str)
                .unwrap()
                .to_owned();
            let ls = page
                .send("DOMDebugger.getEventListeners", json!({ "objectId": id }))
                .await
                .unwrap();
            let mut by = std::collections::BTreeMap::<String, u64>::new();
            for l in ls.get("listeners").and_then(Value::as_array).unwrap() {
                let t = l.get("type").and_then(Value::as_str).unwrap().to_owned();
                *by.entry(t).or_default() += 1;
            }
            json!(by)
        };
        let on_live = count().await;
        assert!(
            on_live.get("pointerup").is_some(),
            "precondition: the live page listens to pointerup: {on_live}"
        );
        let mut away = Vec::new();
        for _ in 0..2 {
            page.evaluate("document.querySelector('a[href=\"/recent\"]').click(); true")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            away.push(count().await);
            page.evaluate("document.querySelector('a[href=\"/live\"]').click(); true")
                .await
                .unwrap();
            f.wait_for(&format!(
                "{READY} === 'live' && !!document.querySelector('.live-tile')"
            ))
            .await
            .unwrap();
        }
        let back = count().await;
        assert_eq!(
            (away[0].get("pointerup"), &back),
            (None, &on_live),
            "live listeners leak: on live {on_live}, away {away:?}, back {back}"
        );
        assert_eq!(away[0], away[1], "listeners grow while away: {away:?}");
    })
    .await;
}

/// Signs in again to get a CSRF token, sets the `grid_max` preference to 2 and opens the live page at 1280 px: two tiles shown
/// of three. Returns the two shown cameras in visual order and the one in the overflow.
async fn open_two_of_three(f: &Fixture) -> (String, String, String) {
    let page = f.page();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = page
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.json().then((j) => fetch('/api/v1/me/preferences', {{ method: 'PUT', headers: {{ 'Content-Type': 'application/json', 'X-Wardenlens-Csrf': j.csrf_token }}, body: JSON.stringify({{ grid_max: 2 }}) }})).then((r) => r.text().then(() => r.status)))"
        ))
        .await
        .unwrap();
    assert!(
        status == json!(200) || status == json!(204),
        "preferences: {status}"
    );
    open_live(f, 1280, 3).await;
    let v = page
        .evaluate("Number(document.getElementById('live-grid').dataset.visible)")
        .await
        .unwrap();
    assert_eq!(v, json!(2), "precondition: two of three tiles shown");
    let vis = page.evaluate(VISUAL).await.unwrap();
    let first = vis.get(0).and_then(Value::as_str).unwrap().to_owned();
    let second = vis.get(1).and_then(Value::as_str).unwrap().to_owned();
    let third = ["cam-sub", "cam-main", "cam-yard"]
        .into_iter()
        .find(|c| *c != first && *c != second)
        .unwrap()
        .to_owned();
    (first, second, third)
}

/// Two tiles of three shown. The keyboard user Tabs onto the first tile; motion on the other two cameras (the overflow one
/// newest) would push it out, so it is pinned in the last place. A right, middle or left press on the tile that is NOT pinned
/// moves focus to it, which (#706, `on_focus_in`) ends keyboard mode at once and drops the pin of the other tile. The pressed
/// tile must stay under the pointer for the whole gesture, and a left click must open that tile.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_press_on_the_other_tile_of_a_pinned_two_tile_grid_lands_on_that_tile() {
    for button in ["right", "middle", "left"] {
        with_live(async |f| {
            let page = f.page();
            let (first, second, third) = open_two_of_three(f).await;
            focus(f, "#before").await;
            press(&page, "Tab", 9, false).await;
            wait_active(f, &first).await;
            open_motion(f, 6, &second);
            f.world()
                .open_event(&EventSeed {
                    id: 7,
                    camera: &third,
                    kind: "motion",
                    started_at_ms: T0 - MIN + 1,
                    ended_at_ms: None,
                })
                .unwrap();
            f.wait_for(&format!("{VISUAL}[0] === {}", json!(third)))
                .await
                .unwrap();
            two_frames(&page).await;
            let before = page.evaluate(VISUAL).await.unwrap();
            assert_eq!(
                (before.clone(), active(&page).await),
                (json!([third.clone(), first.clone()]), json!(first.clone())),
                "precondition: {first} pinned in the last place"
            );
            let (x, y) = centre(&page, &link_of(&third)).await;
            record(&page, &["mousedown", "mouseup", "contextmenu", "auxclick", "click"]).await;
            page.evaluate("addEventListener('auxclick', (e) => e.preventDefault(), true); addEventListener('contextmenu', (e) => e.preventDefault(), true); true")
                .await
                .unwrap();
            mouse_at(&page, "mousePressed", x, y, button).await;
            two_frames(&page).await;
            let under = page
                .evaluate(&format!(
                    "document.elementFromPoint({x}, {y})?.closest('.live-tile')?.dataset.cameraId ?? null"
                ))
                .await
                .unwrap();
            mouse_at(&page, "mouseReleased", x, y, button).await;
            two_frames(&page).await;
            let seen = page.evaluate("window.__seen").await.unwrap();
            let landed: Vec<Value> = seen
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|e| e.get(1).cloned())
                .collect();
            assert!(
                under == json!(third) && !landed.is_empty() && landed.iter().all(|c| *c == json!(third)),
                "{button} press on {third} (pinned {first}): under {under}, events {seen}"
            );
            if button == "left" {
                wait_full(f, &third).await;
            }
        })
        .await;
    }
}

/// Pre-existing (#619, reproduces at the base of #706): two tiles of three shown, the keyboard user moves to the SECOND tile
/// (Tab in, `ArrowDown` in the one-column grid) and motion arrives on the overflow camera. The pin must keep the focused tile in
/// the last place and keep focus on it; observed, the tile is unmounted and focus falls to the page (BODY), with no restore.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_keyboard_pin_holds_a_focused_second_tile_of_two() {
    with_live(async |f| {
        let page = f.page();
        let (first, second, third) = open_two_of_three(f).await;
        focus(f, "#before").await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, &first).await;
        press(&page, "ArrowDown", 40, false).await;
        wait_active(f, &second).await;
        open_motion(f, 7, &third);
        f.wait_for(&format!("{VISUAL}[0] === {}", json!(third)))
            .await
            .unwrap();
        two_frames(&page).await;
        assert_eq!(
            (page.evaluate(VISUAL).await.unwrap(), active(&page).await),
            (
                json!([third.clone(), second.clone()]),
                json!(second.clone())
            ),
            "the keyboard-focused {second} was not pinned against motion on {third}"
        );
    })
    .await;
}

/// Five cameras: the three of [`three_world`] and two more, for a grid that shows four of them in two columns.
fn five_world() -> World {
    three_world()
        .with_camera("cam-lot", "Car park")
        .unwrap()
        .with_camera("cam-dock", "Loading dock")
        .unwrap()
}

/// Signs in again, sets the `grid_max` preference to `grid_max` and opens the live page at `width` px with `total` cameras.
/// Returns the shown cameras in visual order, the cameras in the overflow, and the grid's column count.
async fn open_grid(
    f: &Fixture,
    grid_max: u32,
    width: u32,
    total: usize,
) -> (Vec<String>, Vec<String>, u64) {
    let page = f.page();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = page
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.json().then((j) => fetch('/api/v1/me/preferences', {{ method: 'PUT', headers: {{ 'Content-Type': 'application/json', 'X-Wardenlens-Csrf': j.csrf_token }}, body: JSON.stringify({{ grid_max: {grid_max} }}) }})).then((r) => r.text().then(() => r.status)))"
        ))
        .await
        .unwrap();
    assert!(
        status == json!(200) || status == json!(204),
        "preferences: {status}"
    );
    open_live(f, width, total).await;
    let visible = page
        .evaluate("Number(document.getElementById('live-grid').dataset.visible)")
        .await
        .unwrap();
    assert_eq!(
        visible,
        json!(grid_max),
        "precondition: {grid_max} tiles shown"
    );
    let columns = page
        .evaluate("Number(document.getElementById('live-grid').dataset.columns)")
        .await
        .unwrap()
        .as_u64()
        .unwrap();
    let shown: Vec<String> = page
        .evaluate(VISUAL)
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect();
    let overflow = [
        "cam-sub", "cam-main", "cam-yard", "cam-lot", "cam-dock", "cam-barn", "cam-gate",
    ]
    .into_iter()
    .take(total)
    .filter(|c| !shown.iter().any(|s| s == c))
    .map(str::to_owned)
    .collect();
    (shown, overflow, columns)
}

/// A keyboard user Tabs into the grid and moves to visual place `place` with `ArrowRight`, then motion arrives on the first
/// overflow camera. The focused tile must stay shown and keep focus, and the mover must take the first place.
async fn pin_holds_at_place(
    world: World,
    grid_max: u32,
    width: u32,
    total: usize,
    place: usize,
) -> u64 {
    let columns = std::cell::Cell::new(0);
    with_live_world(world, async |f| {
        let page = f.page();
        let (shown, overflow, cols) = open_grid(f, grid_max, width, total).await;
        columns.set(cols);
        focus(f, "#before").await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, shown.first().unwrap()).await;
        for step in 1..=place {
            press(&page, "ArrowRight", 39, false).await;
            wait_active(f, shown.get(step).unwrap()).await;
        }
        let focused = shown.get(place).unwrap().clone();
        let mover = overflow.first().unwrap().clone();
        open_motion(f, 20, &mover);
        f.wait_for(&format!("{VISUAL}[0] === {}", json!(mover)))
            .await
            .unwrap();
        two_frames(&page).await;
        let after = page.evaluate(VISUAL).await.unwrap();
        assert!(
            after.as_array().unwrap().contains(&json!(focused)),
            "{} columns, place {place}: the keyboard-focused {focused} was unmounted: shown {after}",
            columns.get()
        );
        assert_eq!(
            active(&page).await,
            json!(focused),
            "{} columns, place {place}: focus left {focused}: shown {after}",
            columns.get()
        );
        assert_eq!(
            after.as_array().unwrap().len(),
            shown.len(),
            "the grid still shows {} tiles",
            shown.len()
        );
    })
    .await;
    columns.get()
}

/// Seven cameras: the five of [`five_world`] and two more, for a grid that shows six of them in three columns.
fn seven_world() -> World {
    five_world()
        .with_camera("cam-barn", "Barn")
        .unwrap()
        .with_camera("cam-gate", "Gate")
        .unwrap()
}

/// The pin holds a focused tile in the last place of a full grid: place 5 of six shown, in three columns (two full rows).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_keyboard_pin_holds_the_last_tile_of_a_full_grid_of_two_rows() {
    let columns = pin_holds_at_place(seven_world(), 6, 1800, 7, 5).await;
    assert_eq!(columns, 3, "precondition: three columns");
}

/// The pin holds a focused tile at every place of a full two-column grid (four of five shown), including the last place and a
/// place in the middle, where the tile keeps its index but the ones around it come and go.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_keyboard_pin_holds_a_focused_tile_at_every_place_of_a_two_column_grid() {
    for place in 0..4 {
        let columns = pin_holds_at_place(five_world(), 4, 1280, 5, place).await;
        assert_eq!(columns, 2, "precondition: two columns");
    }
}
