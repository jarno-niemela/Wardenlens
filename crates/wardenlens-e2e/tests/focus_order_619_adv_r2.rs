//! Round-2 adversarial browser tests of the live grid's roving tabindex (#619): the held Shift+Tab flag, the focus pin and
//! the full-screen return. Real Chrome, real CDP key and mouse events, the real bundle.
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

/// A Shift+Tab whose key-up the page never sees (it went to the browser's own UI, or the window lost focus), then a window
/// blur: the held-key flag must not outlive it. A later mouse press on the first tile (the tab stop) must focus that tile, not
/// be redirected to the last one as if it were a Shift+Tab entry from after the grid.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_lost_shift_tab_key_up_does_not_redirect_a_later_mouse_press() {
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
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!(["cam-sub"]));
            // Shift+Tab from #before: the browser moves focus out backwards; the key-up is lost (no keyUp is sent).
            focus(f, "#before").await;
            page.send(
                "Input.dispatchKeyEvent",
                json!({ "type": "rawKeyDown", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9, "modifiers": 8 }),
            )
            .await
            .unwrap();
            // The window loses focus, as it does when focus goes to the browser's UI.
            page.evaluate("window.dispatchEvent(new FocusEvent('blur')); true").await.unwrap();
            // Back in the page with the mouse: the element after the grid, then the first tile.
            mouse(&page, "#after", true).await;
            wait_active(f, "after").await;
            mouse(&page, &link_of("cam-sub"), false).await;
            let now = active(&page).await;
            assert_eq!(now, json!("cam-sub"), "a mouse press on a tile focuses that tile");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The same lost key-up, seen end to end: a click opens the tile's full screen and closing it must return focus to the tile that
/// was clicked.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_lost_shift_tab_key_up_closing_full_screen_returns_to_the_clicked_tile() {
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
            focus(f, "#before").await;
            page.send(
                "Input.dispatchKeyEvent",
                json!({ "type": "rawKeyDown", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9, "modifiers": 8 }),
            )
            .await
            .unwrap();
            mouse(&page, "#after", true).await;
            wait_active(f, "after").await;
            mouse(&page, &link_of("cam-sub"), true).await;
            f.wait_for("location.pathname === '/live/cam-sub' && !!document.getElementById('live-full')")
                .await
                .unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')").await.unwrap();
            let got = (active(&page).await, page.evaluate(TAB_ORDER).await.unwrap());
            assert_eq!(got, (json!("cam-sub"), json!(["cam-sub"])), "focus and the tab stop after closing");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The pin outlives the keyboard: on a one-tile phone grid, a mouse (or touch) user who opens a tile full screen and closes it
/// has focus put back on the tile (by the close), and from then on motion on another camera never takes the one shown place.
/// The pin is meant for keyboard focus moving through the grid; here nobody is navigating.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn after_a_mouse_full_screen_round_trip_motion_still_takes_the_shown_place() {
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
            let visible = page
                .evaluate("Number(document.getElementById('live-grid').dataset.visible)")
                .await
                .unwrap();
            assert_eq!(visible, json!(1), "precondition: one tile shown at 360 px");
            let shown = page.evaluate(&format!("{VISUAL}[0]")).await.unwrap();
            let shown = shown.as_str().unwrap().to_owned();
            mouse(&page, &link_of(&shown), true).await;
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            // Close with the full-screen view's own close button, by mouse.
            mouse(&page, "#live-full-close", true).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')").await.unwrap();
            let mover = if shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 9, mover);
            f.wait_for(&format!("document.querySelector('.live-tile')?.dataset.cameraId === {}", json!(mover)))
            .await
            .unwrap_or_else(|e| {
                panic!("motion on {mover} never took the one shown place (still {shown}, focus on {shown}'s link after the close): {e}")
            });
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Closing full screen after the opening tile was moved by motion while full screen was open: focus and the single tab stop
/// return to that tile, wherever it now is.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn closing_full_screen_after_a_reorder_returns_focus_to_the_moved_tile() {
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
            focus(f, &link_of("cam-sub")).await;
            wait_active(f, "cam-sub").await;
            for kind in ["keyDown", "keyUp"] {
                let mut p = json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
                if kind == "keyDown" {
                    p["text"] = json!("\r");
                }
                page.send("Input.dispatchKeyEvent", p).await.unwrap();
            }
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            open_motion(f, 5, "cam-yard");
            f.wait_for("document.querySelector('.live-tile[data-camera-id=\"cam-yard\"]')?.dataset.position === '0'")
                .await
                .unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')").await.unwrap();
            let got = (active(&page).await, page.evaluate(TAB_ORDER).await.unwrap());
            assert_eq!(got, (json!("cam-sub"), json!(["cam-sub"])));
            // Tab then continues in visual order from the moved tile's new place.
            assert_eq!(page.evaluate(VISUAL).await.unwrap(), json!(["cam-yard", "cam-sub", "cam-main"]));
            press(&page, "Tab", 9, false).await;
            assert_eq!(active(&page).await, json!("cam-main"));
            press(&page, "Tab", 9, true).await;
            assert_eq!(active(&page).await, json!("cam-sub"));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A layout change while the focused tile is pinned: narrowing the window from three shown tiles to fewer keeps focus on the
/// focused last tile, never shows more tiles than the layout's budget, and after focus leaves the grid the shown set is the
/// plain motion order again.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn narrowing_the_window_under_focus_keeps_the_budget_and_the_focus() {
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
            // A navigation key has been pressed: the focus that follows is a keyboard user's, and is pinned.
            press(&page, "Tab", 9, false).await;
            focus(f, &link_of("cam-yard")).await;
            wait_active(f, "cam-yard").await;
            f.set_view(360, Theme::Light).await.unwrap();
            f.wait_for("(() => { const g = document.getElementById('live-grid'); return Number(g.dataset.visible) < 3 && document.querySelectorAll('.live-tile').length === Number(g.dataset.visible); })()")
                .await
                .unwrap();
            assert_eq!(active(&page).await, json!("cam-yard"), "focus kept through the layout change");
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!(["cam-yard"]));
            let n = page.evaluate("document.querySelectorAll('.live-tile').length").await.unwrap();
            let v = page.evaluate("Number(document.getElementById('live-grid').dataset.visible)").await.unwrap();
            assert_eq!(n, v, "within the budget");
            let positions = page
                .evaluate("[...document.querySelectorAll('.live-tile')].map((t) => Number(t.dataset.position)).sort()")
                .await
                .unwrap();
            let want: Vec<u64> = (0..v.as_u64().unwrap()).collect();
            assert_eq!(positions, json!(want), "places 0..visible, each once");
            // Focus leaves: the pin ends and the first registry camera is back.
            focus(f, "#after").await;
            f.wait_for("document.querySelector('.live-tile')?.dataset.cameraId === 'cam-sub'").await.unwrap();
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!(["cam-sub"]));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A mouse user: pressing a tile focuses it (the press is not redirected without a held Shift+Tab), and opening and closing its
/// full screen returns focus and the single tab stop to it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_mouse_open_and_close_of_full_screen_returns_focus_to_the_clicked_tile() {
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
            mouse(&page, "#after", true).await;
            wait_active(f, "after").await;
            mouse(&page, &link_of("cam-main"), false).await;
            let a1 = active(&page).await;
            page.send(
                "Input.dispatchMouseEvent",
                json!({"type":"mouseReleased","x":0,"y":0,"button":"left","clickCount":1}),
            )
            .await
            .unwrap();
            mouse(&page, &link_of("cam-main"), true).await;
            f.wait_for("!!document.getElementById('live-full')")
                .await
                .unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')")
                .await
                .unwrap();
            let got = (
                a1,
                active(&page).await,
                page.evaluate(TAB_ORDER).await.unwrap(),
            );
            assert_eq!(
                got,
                (json!("cam-main"), json!("cam-main"), json!(["cam-main"]))
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
