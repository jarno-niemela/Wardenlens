//! Adversarial browser tests of the #706 keyboard-pin follow-ups (round 2): the idle count paused under a full-screen view,
//! a clock jump or step under the view, a lost release ended by a hover, pointercancel by pointer type, listener cleanup.
//! Real Chrome, real CDP input, the real bundle. Loopback only, no sleeps: every wait is a condition on the page.

mod common;

use std::time::Duration;

use common::{
    MIN, READY, T0, active, advance_and_tick, centre, keyboard_pin_one_tile, link_of, mouse_at,
    now, open_live, press, press_enter, press_mod, set_page_clock, tiles, two_frames, wait_closed,
    wait_first_tile, wait_full, watch_tiles, with_live,
};
use serde_json::{Value, json};
use wardenlens_e2e::EventSeed;

/// Under the open full-screen view the clock jumps five minutes in one tick (a laptop that slept, a background tab whose timers
/// Chrome throttles to once a minute). The idle count is paused while the view is open, so the opener must never leave the grid
/// under the view, not even for one render, and Escape must put focus back on it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clock_jump_under_a_full_screen_view_never_swaps_the_opener_out() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        two_frames(&page).await;
        watch_tiles(&page).await;
        let at = now(&page).await + 5 * MIN;
        set_page_clock(f, at).await;
        two_frames(&page).await;
        // One more tick, at the same instant.
        set_page_clock(f, at + 1_000).await;
        two_frames(&page).await;
        let changes = page.evaluate("window.__tiles").await.unwrap();
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            (changes.clone(), active(&page).await),
            (json!([]), json!(shown.clone())),
            "a five-minute clock jump under the view of {shown}: tile changes {changes} (mover {mover}); tiles after close {}",
            tiles(&page).await
        );
    })
    .await;
}

/// The view is closed by the browser's back (no key and no click reaches the page) after five minutes of watching. The pin may
/// hold for one idle limit after the close, no longer: two minutes on with no key, the mover is shown.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_view_closed_by_history_back_after_a_long_watch_holds_the_pin_at_most_the_idle_limit() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        advance_and_tick(f, Duration::from_secs(300)).await;
        page.evaluate("history.back(); true").await.unwrap();
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "precondition: focus back on the opener"
        );
        let at = now(&page).await + 2 * MIN;
        set_page_clock(f, at).await;
        wait_first_tile(
            f,
            &mover,
            &format!("two minutes after the view closed, {shown} is still pinned"),
        )
        .await;
    })
    .await;
}

/// The wall clock steps back an hour while the view is open, then the view is closed with Escape. Two minutes on with no key, the
/// pin must be over (the count restarted at the close, not an hour ahead of the clock).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clock_stepped_back_under_a_full_screen_view_still_ends_the_pin_after_the_close() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        let back = T0 - 60 * MIN;
        set_page_clock(f, back).await;
        set_page_clock(f, back + 1_000).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "precondition: focus back on the opener"
        );
        set_page_clock(f, back + 1_000 + 2 * MIN).await;
        wait_first_tile(
            f,
            &mover,
            &format!("two minutes after the close, {shown} is still pinned"),
        )
        .await;
    })
    .await;
}

/// The clock steps forward an hour while the view is open (an NTP step forward), then Escape: the user is still the keyboard's,
/// so focus goes back to the opener.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_clock_stepped_forward_under_a_full_screen_view_still_returns_focus_to_the_opener() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        let ahead = now(&page).await + 60 * MIN;
        set_page_clock(f, ahead).await;
        set_page_clock(f, ahead + 1_000).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(
            active(&page).await,
            json!(shown.clone()),
            "Escape after an hour's clock step under the view: focus on {:?}, not the opener {shown} (mover {mover}); tiles {}",
            active(&page).await,
            tiles(&page).await
        );
    })
    .await;
}

/// Mouse hover with no button ever pressed (the keyboard user's mouse is bumped): a `pointermove` with `buttons` 0 and no press
/// recorded must not end keyboard mode.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_hover_with_no_press_keeps_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        let (ax, ay) = centre(&page, "#after").await;
        for (px, py) in [(x, y), (ax, ay), (x + 3.0, y + 3.0)] {
            page.send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": px, "y": py, "button": "none", "buttons": 0 }),
            )
            .await
            .unwrap();
            two_frames(&page).await;
        }
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "a hover ended the pin (mover {mover})"
        );
    })
    .await;
}

/// A right press whose release was lost, then a key (the user is back on the keyboard), then a hover: the key ended the press,
/// so the hover must not end the mode.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_hover_after_a_key_that_followed_a_lost_release_keeps_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        page.evaluate("addEventListener('contextmenu', (e) => e.preventDefault(), true); true")
            .await
            .unwrap();
        mouse_at(&page, "mousePressed", x, y, "right").await;
        two_frames(&page).await;
        press_mod(&page, "Shift", 16, 8).await;
        two_frames(&page).await;
        let (ax, ay) = centre(&page, "#after").await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": ax, "y": ay, "button": "none", "buttons": 0 }),
        )
        .await
        .unwrap();
        two_frames(&page).await;
        two_frames(&page).await;
        assert_eq!(
            (tiles(&page).await, active(&page).await),
            (json!([shown.clone()]), json!(shown.clone())),
            "a hover after a key ended the pin (mover {mover})"
        );
    })
    .await;
}

/// A right press held on the pinned tile while a pen hovers elsewhere (a second pointer: its `pointermove` reports no button
/// of its own). The right press is not over: the tile under the mouse must stay put until the right button is released.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_hovering_pen_does_not_end_a_held_right_press() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        let (ax, ay) = centre(&page, "#after").await;
        page.evaluate("addEventListener('contextmenu', (e) => e.preventDefault(), true); window.__moves = []; addEventListener('pointermove', (e) => window.__moves.push([e.pointerType, e.buttons]), true); true")
            .await
            .unwrap();
        mouse_at(&page, "mousePressed", x, y, "right").await;
        two_frames(&page).await;
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": ax, "y": ay, "button": "none", "buttons": 0, "pointerType": "pen" }),
        )
        .await
        .unwrap();
        two_frames(&page).await;
        two_frames(&page).await;
        let pen_moves = page.evaluate("window.__moves").await.unwrap();
        let under = page
            .evaluate(&format!(
                "document.elementFromPoint({x}, {y})?.closest('.live-tile')?.dataset.cameraId ?? null"
            ))
            .await
            .unwrap();
        mouse_at(&page, "mouseReleased", x, y, "right").await;
        assert_eq!(
            under,
            json!(shown.clone()),
            "with the right button still down on {shown}, a pen hover (moves {pen_moves}) ended the pin: {under} under the mouse (mover {mover})"
        );
    })
    .await;
}

/// A pen press on the pinned tile that the browser takes over (`pointercancel` with `pointerType` "pen"; CDP's intercepted pen drag
/// sends none, so the cancel is dispatched by script after the real pen press): a pen is a pointer, so keyboard mode ends.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_pen_press_on_the_pinned_tile_cancelled_by_the_browser_ends_the_pin() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        page.evaluate("window.__downs = []; addEventListener('pointerdown', (e) => window.__downs.push([e.pointerType, e.button, e.pointerId]), true); true")
            .await
            .unwrap();
        page.send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1, "pointerType": "pen", "force": 0.5 }),
        )
        .await
        .unwrap();
        two_frames(&page).await;
        let downs = page.evaluate("window.__downs").await.unwrap();
        page.evaluate(&format!(
            "document.querySelector({}).dispatchEvent(new PointerEvent('pointercancel', {{ bubbles: true, pointerType: 'pen', pointerId: window.__downs[0]?.[2] ?? 2, isPrimary: true }})); true",
            json!(link_of(&shown))
        ))
        .await
        .unwrap();
        wait_first_tile(
            f,
            &mover,
            &format!("a cancelled pen press on the pinned {shown} left the pin on (downs {downs})"),
        )
        .await;
    })
    .await;
}

/// Control for the history-forward test below: with no view in between, the expired mode stays over and the newest mover is
/// shown.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn control_an_expired_keyboard_mode_lets_the_newest_mover_in() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let third = ["cam-sub", "cam-main", "cam-yard"]
            .into_iter()
            .find(|c| *c != shown && *c != mover)
            .unwrap()
            .to_owned();
        let at = now(&page).await + 2 * MIN;
        set_page_clock(f, at).await;
        wait_first_tile(f, &mover, "precondition: the pin expires").await;
        set_page_clock(f, at + 2_000).await;
        two_frames(&page).await;
        let focused = active(&page).await;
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
                "control: focus {focused}, tiles {} (mover {mover}, newest {third})",
                tiles(&page).await
            ),
        )
        .await;
    })
    .await;
}

/// The two listeners round 2 added (`pointermove`, `pointercancel`) are on the window while the live page is shown, one of each
/// per visit, and gone while away.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_pointermove_and_pointercancel_listeners_go_with_the_live_page() {
    with_live(async |f| {
        open_live(f, 360, 3).await;
        let page = f.page();
        let count = async || -> (u64, u64) {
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
            let n = |kind: &str| {
                let c = ls
                    .get("listeners")
                    .and_then(Value::as_array)
                    .unwrap()
                    .iter()
                    .filter(|l| l.get("type").and_then(Value::as_str) == Some(kind))
                    .count();
                u64::try_from(c).unwrap()
            };
            (n("pointermove"), n("pointercancel"))
        };
        let on_live = count().await;
        let mut seen = vec![on_live];
        for _ in 0..3 {
            page.evaluate("document.querySelector('a[href=\"/recent\"]').click(); true")
                .await
                .unwrap();
            f.wait_for(&format!("{READY} === 'recent'")).await.unwrap();
            seen.push(count().await);
            page.evaluate("document.querySelector('a[href=\"/live\"]').click(); true")
                .await
                .unwrap();
            f.wait_for(&format!(
                "{READY} === 'live' && !!document.querySelector('.live-tile')"
            ))
            .await
            .unwrap();
            seen.push(count().await);
        }
        assert!(
            on_live.0 >= 1 && on_live.1 >= 1,
            "precondition: the live page listens: {on_live:?}"
        );
        for (i, c) in seen.iter().enumerate() {
            let want = if i % 2 == 0 {
                on_live
            } else {
                (on_live.0 - 1, on_live.1 - 1)
            };
            assert_eq!(*c, want, "visit {i}: (pointermove, pointercancel) {seen:?}");
        }
    })
    .await;
}

/// The keydown handler: "A mode that expired is over for good (a later key that is no navigation key must not bring it back)".
/// The keyboard user's pin expires (two minutes, no key; the mover takes the place). Then the full-screen view is opened by the
/// browser's forward button (no key, no click reaches the page) and closed with Escape (no navigation key). The paused count
/// under the view must not bring the expired mode back: a newer mover on the third camera takes the place.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_expired_keyboard_mode_does_not_come_back_through_a_view_opened_by_history_forward() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let third = ["cam-sub", "cam-main", "cam-yard"]
            .into_iter()
            .find(|c| *c != shown && *c != mover)
            .unwrap()
            .to_owned();
        press_enter(&page).await;
        wait_full(f, &shown).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        assert_eq!(active(&page).await, json!(shown.clone()), "precondition: focus back on the opener");
        let at = now(&page).await + 2 * MIN;
        set_page_clock(f, at).await;
        wait_first_tile(f, &mover, "precondition: the pin expires").await;
        watch_tiles(&page).await;
        page.evaluate("history.forward(); true").await.unwrap();
        wait_full(f, &shown).await;
        two_frames(&page).await;
        // The view opened over a mode that had expired: no reactive pass may hold the pin, so no tile is mounted or removed.
        assert_eq!(
            page.evaluate("window.__tiles").await.unwrap(),
            json!([]),
            "opening the view over an expired mode changed the tiles"
        );
        set_page_clock(f, at + 1_000).await;
        set_page_clock(f, at + 2_000).await;
        press(&page, "Escape", 27, false).await;
        wait_closed(f).await;
        two_frames(&page).await;
        let focused = active(&page).await;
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
                "the expired mode came back through the view: focus {focused}, tiles {} (mover {mover}, newest {third})",
                tiles(&page).await
            ),
        )
        .await;
    })
    .await;
}

/// Control for the pen-hover test: the same held right press with no second pointer keeps the tile under the mouse.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn control_a_held_right_press_keeps_the_tile_under_the_mouse() {
    with_live(async |f| {
        let (shown, mover) = keyboard_pin_one_tile(f).await;
        let page = f.page();
        let (x, y) = centre(&page, &link_of(&shown)).await;
        page.evaluate("addEventListener('contextmenu', (e) => e.preventDefault(), true); true")
            .await
            .unwrap();
        mouse_at(&page, "mousePressed", x, y, "right").await;
        two_frames(&page).await;
        two_frames(&page).await;
        two_frames(&page).await;
        let under = page
            .evaluate(&format!(
                "document.elementFromPoint({x}, {y})?.closest('.live-tile')?.dataset.cameraId ?? null"
            ))
            .await
            .unwrap();
        mouse_at(&page, "mouseReleased", x, y, "right").await;
        assert_eq!(under, json!(shown.clone()), "control: {under} under the mouse (mover {mover})");
    })
    .await;
}
