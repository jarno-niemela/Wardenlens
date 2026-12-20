//! Adversarial browser tests of the #734 keyboard-pin follow-ups (round 1): an expired mode must never come back by itself (a wall
//! clock stepped back after the expiry), a view closed with no key after a long tick gap keeps the opener in the DOM, and the
//! per-pointer press state. Real Chrome, real CDP input, the real bundle. Loopback only, no sleeps: every wait is a condition on
//! the page.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{
    MIN, T0, active, centre, keyboard_pin_one_tile, link_of, now, press, press_enter,
    set_page_clock, tiles, two_frames, wait_active, wait_closed, wait_first_tile, wait_full,
    watch_tiles, with_live,
};
use serde_json::json;
use wardenlens_e2e::EventSeed;

fn third_of(a: &str, b: &str) -> String {
    ["cam-sub", "cam-main", "cam-yard"]
        .into_iter()
        .find(|c| *c != a && *c != b)
        .unwrap()
        .to_owned()
}

/// The new `live.rs` comment: "A mode that has ended never comes back by itself: only a navigation key turns it on again", and
/// the #734 finding: "the clock stepping back after expiry brings the mode back". The pin expires (two minutes, no key; the mover
/// takes the place and focus). Then the wall clock steps back to one second before the last key (NTP, a user), with no view open
/// and no key. A newer motion on the third camera must take the place: the mode is over.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_expired_keyboard_mode_does_not_come_back_when_the_wall_clock_steps_back() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let third = third_of(&shown, &mover);
        let last_key = now(&page).await;
        set_page_clock(f, last_key + 2 * MIN).await;
        wait_first_tile(f, &mover, "precondition: the pin expires").await;
        wait_active(f, &mover).await;
        set_page_clock(f, last_key - 1_000).await;
        two_frames(&page).await;
        f.world()
            .open_event(&EventSeed {
                id: 9,
                camera: &third,
                kind: "motion",
                started_at_ms: T0 - MIN + 1,
                ended_at_ms: None,
            })
            .unwrap();
        wait_first_tile(
            f,
            &third,
            &format!(
                "the expired mode came back when the clock stepped back: focus {}, tiles {} (mover {mover}, newest {third})",
                active(&page).await,
                tiles(&page).await
            ),
        )
        .await;
    })
    .await;
}

/// Control for the step-back test: the same steps with the clock stepped back to after the last key (no clamp) let the newest
/// mover in.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn control_an_expired_mode_with_a_small_step_back_lets_the_newest_mover_in() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let third = third_of(&shown, &mover);
        let last_key = now(&page).await;
        set_page_clock(f, last_key + 2 * MIN).await;
        wait_first_tile(f, &mover, "precondition: the pin expires").await;
        wait_active(f, &mover).await;
        set_page_clock(f, last_key + MIN + 1_000).await;
        two_frames(&page).await;
        f.world()
            .open_event(&EventSeed {
                id: 9,
                camera: &third,
                kind: "motion",
                started_at_ms: T0 - MIN + 1,
                ended_at_ms: None,
            })
            .unwrap();
        wait_first_tile(f, &third, "control").await;
    })
    .await;
}

/// A view watched through a five-minute tick gap is closed by the browser's back (no key, so `last_key` is old when `covered`
/// turns false). The #619 rule holds across the close: the opener never leaves the grid, not even for one render (the effect
/// that restarts the count must not run after the grid rendered without the pin), and focus is back on it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_view_closed_by_history_back_after_a_tick_gap_never_swaps_the_opener_out() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        page.evaluate(&format!(
            "window.__opener = document.querySelector('.live-tile[data-camera-id=\"{shown}\"]'); true"
        ))
        .await
        .unwrap();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        two_frames(&page).await;
        watch_tiles(&page).await;
        let at = now(&page).await + 5 * MIN;
        set_page_clock(f, at).await;
        two_frames(&page).await;
        page.evaluate("history.back(); true").await.unwrap();
        wait_closed(f).await;
        two_frames(&page).await;
        two_frames(&page).await;
        let changes = page.evaluate("window.__tiles").await.unwrap();
        let same = page
            .evaluate(&format!(
                "window.__opener === document.querySelector('.live-tile[data-camera-id=\"{shown}\"]') && window.__opener.isConnected"
            ))
            .await
            .unwrap();
        assert_eq!(
            (changes.clone(), same.clone(), active(&page).await),
            (json!([]), json!(true), json!(shown.clone())),
            "closing the view of {shown} by back after a tick gap: tile changes {changes}, same element {same} (mover {mover}); tiles {}",
            tiles(&page).await
        );
    })
    .await;
}

/// A view opened by Forward while the mode is still live (by the page clock), then a key under it after a five-minute gap, then
/// closed by back: the hold lasts at most one idle limit after the close. Two minutes on with no key the mover is shown.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_live_hold_under_a_view_ends_one_idle_limit_after_a_close_by_back() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        let at = now(&page).await + 5 * MIN;
        set_page_clock(f, at).await;
        press(&page, "x", 88, false).await;
        two_frames(&page).await;
        page.evaluate("history.back(); true").await.unwrap();
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "precondition: focus back on the opener"
        );
        set_page_clock(f, at + 2 * MIN).await;
        wait_first_tile(
            f,
            &mover,
            &format!("two minutes after the close, {shown} is still pinned"),
        )
        .await;
    })
    .await;
}

/// A right press held on the pinned tile, and a pen pressed and lifted elsewhere meanwhile (a second pointer's own press: it
/// replaces the recorded press). The mouse's right button is then released for real: the right press is over, so keyboard mode
/// ends and the mover takes the place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_right_press_still_ends_the_pin_after_another_pointer_pressed_meanwhile() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        page.evaluate("addEventListener('contextmenu', (e) => e.preventDefault(), true); true")
            .await
            .unwrap();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "right", "buttons": 2, "clickCount": 1 }),
        )
        .await
        .unwrap();
        two_frames(&page).await;
        page.evaluate(
            "window.dispatchEvent(new PointerEvent('pointerdown', { pointerType: 'pen', pointerId: 4244, button: 0, buttons: 1 })); window.dispatchEvent(new PointerEvent('pointerup', { pointerType: 'pen', pointerId: 4244, button: 0, buttons: 0 })); true",
        )
        .await
        .unwrap();
        two_frames(&page).await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseReleased", "x": x, "y": y, "button": "right", "buttons": 0, "clickCount": 1 }),
        )
        .await
        .unwrap();
        wait_first_tile(
            f,
            &mover,
            &format!("the right press on {shown} was over, the pin still holds"),
        )
        .await;
    })
    .await;
}
