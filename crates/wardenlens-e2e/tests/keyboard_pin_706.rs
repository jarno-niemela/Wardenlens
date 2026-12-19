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

use common::{
    GUARD, MIN, PAGE, T0, VISUAL, active, centre, focus, link_of, open_live, open_motion, press,
    sign_in, three_world, tiles, wait_active,
};
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_e2e::{EventSeed, Fixture, LiveHub, Session, dist};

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

async fn two_frames(page: &Session) {
    page.evaluate_awaited(
        "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))",
    )
    .await
    .unwrap();
}

/// A mouse event of `kind` with the right button at (x, y).
async fn right_at(page: &Session, kind: &str, x: f64, y: f64) {
    let buttons = if kind == "mouseReleased" { 0 } else { 2 };
    page.send(
        "Input.dispatchMouseEvent",
        json!({ "type": kind, "x": x, "y": y, "button": "right", "buttons": buttons, "clickCount": 1 }),
    )
    .await
    .unwrap();
}

/// A right press is held on the pinned tile, and `stray` (a script, standing for another pointer's event: a pointer id that is not
/// the mouse's) is dispatched on the window meanwhile. The mouse's own release is then lost (a move with no button down, as the
/// context menu leaves it): the press is still tracked, so that move ends it, the keyboard mode ends and the newest mover takes
/// the place.
async fn a_stray_pointer_event_does_not_clear_a_held_mouse_press(stray: &str) {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        let (ax, ay) = centre(&page, "#after").await;
        right_at(&page, "mousePressed", x, y).await;
        two_frames(&page).await;
        page.evaluate(&format!("window.dispatchEvent({stray}); true"))
            .await
            .unwrap();
        two_frames(&page).await;
        for (mx, my) in [(ax, ay), (x, y)] {
            page.send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": mx, "y": my, "button": "none", "buttons": 0 }),
            )
            .await
            .unwrap();
            two_frames(&page).await;
        }
        let shown_mover = f
            .wait_for(&format!(
                "document.querySelector('.live-tile')?.dataset.cameraId === {}",
                json!(mover)
            ))
            .await;
        assert!(
            shown_mover.is_ok(),
            "{stray} cleared the mouse press on {shown}; {mover} never shown: {shown_mover:?}"
        );
    })
    .await;
}

/// A touch that the browser cancels while a mouse button is held is another pointer's event: it must not clear the mouse press.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_touch_cancel_does_not_clear_a_held_mouse_press() {
    a_stray_pointer_event_does_not_clear_a_held_mouse_press(
        "new PointerEvent('pointercancel', { pointerType: 'touch', pointerId: 4242, isPrimary: true })",
    )
    .await;
}

/// A pen lifted while a mouse button is held is another pointer's event: it must not clear the mouse press.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_pen_release_does_not_clear_a_held_mouse_press() {
    a_stray_pointer_event_does_not_clear_a_held_mouse_press(
        "new PointerEvent('pointerup', { pointerType: 'pen', pointerId: 4243, isPrimary: true, button: 0 })",
    )
    .await;
}

/// A full-screen view watched through a gap of five minutes between page-clock ticks (a sleep, a throttled tab), a key pressed
/// under it, then closed with Escape: the mode was live all along (the count is paused under the view, and the key is no sign of
/// an expired mode), so the pin still holds the opener, and focus is on it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_key_pressed_under_a_view_after_a_long_tick_gap_keeps_the_hold() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let down = json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "text": "\r" });
        let up =
            json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
        for params in [down, up] {
            page.send("Input.dispatchKeyEvent", params).await.unwrap();
        }
        f.wait_for(&format!(
            "location.pathname === {} && !!document.getElementById('live-full')",
            json!(format!("/live/{shown}"))
        ))
        .await
        .unwrap();
        advance_and_tick(f, Duration::from_millis(5 * MIN.unsigned_abs())).await;
        // Any key counts as a key down; a letter is no navigation key and no shortcut of the view.
        press(&page, "x", 88, false).await;
        two_frames(&page).await;
        press(&page, "Escape", 27, false).await;
        f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
            .await
            .unwrap();
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "a key under the view after a five-minute tick gap ended the hold on {shown} (mover {mover})"
        );
    })
    .await;
}
