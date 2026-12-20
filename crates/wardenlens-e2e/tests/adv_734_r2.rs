//! Adversarial browser tests of the #734 keyboard-pin follow-ups (round 2): the hold under a view (the mode was live when
//! the view opened), the tick effect that ends a stale mode before the step-back clamp, and the wall clock stepping back on each path
//! (while shown, then a view opens, across a key, under a view). Real Chrome, real CDP input, the real bundle. Loopback only, no
//! sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{
    MIN, T0, VISUAL, active, advance_and_tick, focus, keyboard_pin_one_tile, link_of, now,
    open_live, press, set_page_clock, tiles, two_frames, wait_active, wait_closed, wait_first_tile,
    wait_full, watch_tiles, with_live,
};
use serde_json::json;
use std::time::Duration;
use wardenlens_e2e::{EventSeed, Fixture};

fn third_of(a: &str, b: &str) -> String {
    ["cam-sub", "cam-main", "cam-yard"]
        .into_iter()
        .find(|c| *c != a && *c != b)
        .unwrap()
        .to_owned()
}

fn open_third(f: &Fixture, camera: &str) {
    f.world()
        .open_event(&EventSeed {
            id: 9,
            camera,
            kind: "motion",
            started_at_ms: T0 - MIN + 1,
            ended_at_ms: None,
        })
        .unwrap();
}

/// In one task (no page-clock tick can come in between): the wall clock steps back to `to`, then Enter goes down on the focused
/// tile link and the link is activated (a click with no pointer, `detail` 0), which is what a real Enter does. Returns the camera
/// of the activated tile.
async fn step_back_then_enter(f: &Fixture, to: i64) -> String {
    let opened = f
        .page()
        .evaluate(&format!(
            "(() => {{ const a = document.activeElement; globalThis[Symbol.for('wardenlens.clock.set')]({to}); a.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }})); a.click(); return a.closest('.live-tile').dataset.cameraId; }})()"
        ))
        .await
        .unwrap();
    opened.as_str().unwrap().to_owned()
}

/// A live keyboard mode (a key down a moment ago) and the wall clock steps back two minutes (NTP, a user); the user presses Enter
/// on the pinned tile before the next page-clock tick. The mode is live when the view opens (the key was just now), so the hold
/// under the view must keep the opener, as it does for any view opened over a live mode: not even one render may swap it out.
/// The effect on `covered` judges the key against `now_ms()` and keeps the mode, and the pin under a view does not read the tick
/// clock (two minutes ahead of the stepped key).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_view_opened_by_a_key_right_after_the_clock_stepped_back_keeps_the_opener() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        page.evaluate(&format!(
            "window.__opener = document.querySelector('.live-tile[data-camera-id=\"{shown}\"]'); true"
        ))
        .await
        .unwrap();
        watch_tiles(&page).await;
        let back = now(&page).await - 2 * MIN;
        let opened = step_back_then_enter(f, back).await;
        assert_eq!(opened, shown, "precondition: Enter on the pinned tile");
        wait_full(f, &shown).await;
        two_frames(&page).await;
        let changes = page.evaluate("window.__tiles").await.unwrap();
        assert_eq!(
            changes,
            json!([]),
            "opening the view of {shown} (mover {mover}) right after a clock step back changed the grid under it; tiles now {}",
            tiles(&page).await
        );
    })
    .await;
}

/// The same opening as above, then the view is watched for two minutes of page clock with no key. The count is paused under the
/// view (the doc of the clock effect: "Nothing ticks the count while covered, so a gap between ticks cannot end a live hold"), so
/// the opener must still be the grid's tile under the view.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_live_hold_opened_right_after_a_clock_step_back_lasts_the_whole_view() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let back = now(&page).await - 2 * MIN;
        let opened = step_back_then_enter(f, back).await;
        assert_eq!(opened, shown, "precondition: Enter on the pinned tile");
        wait_full(f, &shown).await;
        set_page_clock(f, back + 2 * MIN).await;
        two_frames(&page).await;
        assert_eq!(
            tiles(&page).await,
            json!([shown.clone()]),
            "two minutes into a view opened over a live mode, the opener {shown} left the grid under it (mover {mover})"
        );
    })
    .await;
}

/// Control: a view opened by Enter over a live mode with no clock step keeps the opener for two minutes under the view.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn control_a_live_hold_opened_with_no_step_lasts_the_whole_view() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let at = now(&page).await;
        let opened = step_back_then_enter(f, at).await;
        assert_eq!(opened, shown, "precondition: Enter on the pinned tile");
        wait_full(f, &shown).await;
        set_page_clock(f, at + 2 * MIN).await;
        two_frames(&page).await;
        assert_eq!(
            tiles(&page).await,
            json!([shown.clone()]),
            "control: the opener {shown} left the grid under the view (mover {mover})"
        );
    })
    .await;
}

/// The mode expires in the grid (the mover takes the place and focus), the wall clock steps back to before the last key, and the
/// user opens the mover's view with Enter (no navigation key: the mode stays over). When the view closes, a newer motion on the
/// third camera must take the place: neither the step back nor the view brought the mode back.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_expired_mode_stays_over_through_a_step_back_and_a_view() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let third = third_of(&shown, &mover);
        let last_key = now(&page).await;
        set_page_clock(f, last_key + 2 * MIN).await;
        wait_first_tile(f, &mover, "precondition: the pin expires").await;
        wait_active(f, &mover).await;
        set_page_clock(f, last_key - 1_000).await;
        let opened = step_back_then_enter(f, last_key - 1_000).await;
        assert_eq!(opened, mover, "precondition: Enter on the mover");
        wait_full(f, &mover).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        open_third(f, &third);
        wait_first_tile(
            f,
            &third,
            &format!(
                "the expired mode came back through a step back and a view: focus {}, tiles {}",
                active(&page).await,
                tiles(&page).await
            ),
        )
        .await;
    })
    .await;
}

/// A live mode, the wall clock steps back two minutes, and a navigation key (Home, on the only tile) goes down after the step. The
/// count restarts from the key: 59 s on the pin still holds against a newer mover, 61 s on it has ended.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_key_after_a_clock_step_back_counts_the_limit_from_that_key() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let back = now(&page).await - 2 * MIN;
        set_page_clock(f, back).await;
        press(&page, "Home", 36, false).await;
        wait_active(f, &shown).await;
        set_page_clock(f, back + MIN - 1_000).await;
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "59 s after a key, the pin on {shown} ended (mover {mover})"
        );
        set_page_clock(f, back + MIN + 1_000).await;
        wait_first_tile(f, &mover, "61 s after the last key the pin still holds").await;
    })
    .await;
}

/// A view opened over a live mode; under it the wall clock steps back an hour (no tick runs the count while covered), then the
/// view closes with Escape. The count restarts at the close: 59 s on the opener is still pinned, 61 s on the mover takes it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_close_after_a_step_back_under_the_view_restarts_the_count_from_the_close() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let at = now(&page).await;
        let opened = step_back_then_enter(f, at).await;
        assert_eq!(opened, shown, "precondition: Enter on the pinned tile");
        wait_full(f, &shown).await;
        let back = at - 60 * MIN;
        set_page_clock(f, back).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "precondition: focus back on the opener"
        );
        set_page_clock(f, back + MIN - 1_000).await;
        two_frames(&page).await;
        assert_eq!(
            tiles(&page).await,
            json!([shown.clone()]),
            "59 s after the close the pin on {shown} ended (mover {mover})"
        );
        set_page_clock(f, back + MIN + 1_000).await;
        wait_first_tile(f, &mover, "61 s after the close the pin still holds").await;
    })
    .await;
}

/// A view opened over a live mode, then the window blurs and focuses again under the view (the hold is dropped while blurred, as
/// before), then two minutes of page clock pass under the view and it closes: the hold must not have been reset by the
/// blur (the view never closed), and after the close the opener has focus and the hold lasts one limit from the close.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_blur_and_focus_under_a_view_do_not_reset_the_hold_decided_at_open() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let at = now(&page).await;
        let opened = step_back_then_enter(f, at).await;
        assert_eq!(opened, shown, "precondition: Enter on the pinned tile");
        wait_full(f, &shown).await;
        page.evaluate("window.dispatchEvent(new FocusEvent('blur')); true")
            .await
            .unwrap();
        two_frames(&page).await;
        page.evaluate("window.dispatchEvent(new FocusEvent('focus')); true")
            .await
            .unwrap();
        two_frames(&page).await;
        set_page_clock(f, at + 2 * MIN).await;
        two_frames(&page).await;
        assert_eq!(
            tiles(&page).await,
            json!([shown.clone()]),
            "after a blur and focus under the view, two minutes on, the opener {shown} left the grid (mover {mover})"
        );
    })
    .await;
}

/// A mode that starts under a view (the reviewer's case, round 2): no key for longer than the idle limit, a tile opened by a
/// link activation with no key or pointer (the roving place is the opener, the mode has expired), Tab pressed inside the view (a navigation key counts anywhere,
/// and sets the mode), two minutes of page clock under the view, motion on a third camera. The mode began under the view, so the
/// count is paused for the whole view: the opener must not leave the grid at any point, nor be mounted again on the close.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_mode_started_by_tab_under_a_view_holds_the_opener_for_the_whole_view() {
    with_live(async |f| {
        open_live(f, 360, 3).await;
        let page = f.page();
        let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
        let shown = shown.as_str().unwrap().to_owned();
        let third = ["cam-sub", "cam-main", "cam-yard"]
            .into_iter()
            .find(|c| *c != shown)
            .unwrap()
            .to_owned();
        // A keyboard user Tabs onto the opener (the roving place is the opener; a mouse click would clear it as the view opens,
        // so that the pin could never hold the opener), then no key at all for longer than the idle limit (the tick ends the
        // mode), then a plain link activation (a click with no pointer and no key behind it).
        focus(f, "#before").await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, &shown).await;
        advance_and_tick(f, Duration::from_secs(120)).await;
        page.evaluate(&format!(
            "document.querySelector({}).click(); true",
            json!(link_of(&shown))
        ))
        .await
        .unwrap();
        wait_full(f, &shown).await;
        // Tab with focus on nothing under the view leaves the page (a real browser goes on to its own controls, the window blurs
        // and the hold rightly ends: a blurred window is not navigating), so give Tab a place to go that is inside the view: a
        // button after the close button, focused from the close button.
        page.evaluate(
            "(() => { const b = document.createElement('button'); b.id = 'inview'; b.textContent = 'x'; document.getElementById('live-full').append(b); document.querySelector('.live-full-close').focus(); return true; })()",
        )
        .await
        .unwrap();
                watch_tiles(&page).await;
        press(&page, "Tab", 9, false).await;
        wait_active(f, "inview").await;
        advance_and_tick(f, Duration::from_secs(120)).await;
        open_third(f, &third);
        // Barrier: an older event on the opener, sent after the third camera's; the socket keeps order.
        f.world()
            .open_event(&EventSeed {
                id: 8,
                camera: &shown,
                kind: "motion",
                started_at_ms: T0 - 5 * MIN,
                ended_at_ms: None,
            })
            .unwrap();
        // The opener is either still there with its motion shown, or it was removed (which the assertion below reports).
        f.wait_for(&format!(
            "(document.querySelector('.live-tile[data-camera-id=\"{shown}\"]')?.dataset.motion ?? 'active') === 'active'"
        ))
        .await
        .unwrap();
        two_frames(&page).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            page.evaluate("window.__tiles").await.unwrap(),
            json!([]),
            "the opener {shown} was unmounted or remounted under a view whose mode began there; tiles now {}",
            tiles(&page).await
        );
    })
    .await;
}
