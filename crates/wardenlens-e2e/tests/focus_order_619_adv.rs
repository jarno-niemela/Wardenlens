//! Adversarial browser tests of the live grid's roving tabindex (#619). Real Chrome, real CDP key events, the real bundle.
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

fn id(i: usize) -> String {
    let letter = char::from(b'a'.saturating_add(u8::try_from(i).unwrap()));
    format!("cam-{letter}")
}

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

fn n_world(n: usize) -> World {
    let mut w = World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_events();
    for i in 0..n {
        w = w.with_camera(&id(i), &id(i)).unwrap();
    }
    w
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

/// WCAG 2.4.3 with sequential navigation: Shift+Tab must walk the same sequence as Tab, reversed. From the element after the grid,
/// Shift+Tab should reach every tile in reverse visual order and then the element before. The PR names this its "known limit".
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn shift_tab_from_after_the_grid_walks_every_tile_in_reverse_visual_order() {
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
            // Forward walk records the sequence.
            focus(f, "#before").await;
            let mut forward = Vec::new();
            for _ in 0..4 {
                press(&page, "Tab", 9, false).await;
                forward.push(active(&page).await);
            }
            assert_eq!(
                forward,
                vec![
                    json!("cam-sub"),
                    json!("cam-main"),
                    json!("cam-yard"),
                    json!("after")
                ]
            );
            // Backward from the element after: the same sequence reversed.
            let mut backward = Vec::new();
            for _ in 0..4 {
                press(&page, "Tab", 9, true).await;
                backward.push(active(&page).await);
            }
            assert_eq!(
                backward,
                vec![
                    json!("cam-yard"),
                    json!("cam-main"),
                    json!("cam-sub"),
                    json!("before")
                ],
                "Shift+Tab is not the reverse of Tab"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The overflow ("+N more") state: a motion reorder pushes the focused tile out of the shown set. The AC says a reorder under
/// focus keeps focus; at the very least focus must not be lost to `<body>` (WCAG 2.4.3).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_reorder_that_pushes_the_focused_tile_into_overflow_does_not_drop_focus_to_the_body() {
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
                .unwrap()
                .as_u64()
                .unwrap();
            assert_eq!(visible, 1, "precondition: one tile shown at 360 px");
            let last_shown = page.evaluate(&format!("{VISUAL}.at(-1)")).await.unwrap();
            let last_shown = last_shown.as_str().unwrap().to_owned();
            // Keyboard-driven (the pin is for keyboard focus): Tab from the element before the grid enters at the only tile.
            focus(f, "#before").await;
            press(&page, "Tab", 9, false).await;
            wait_active(f, &last_shown).await;
            // `cam-yard` (not shown) gets motion and moves first: the last shown tile drops out.
            let mover = if last_shown == "cam-yard" { "cam-main" } else { "cam-yard" };
            open_motion(f, 7, mover);
            // The #619 round-2 decision: the pin keeps the focused tile shown, so the mover waits in "+N more" and is not at place 0.
            // An older event on the focused camera, sent after the mover's, is the barrier: the socket delivers in order, so once the
            // focused tile is `active` the mover's event has been applied (and, newest first, the mover outranks the focused tile).
            f.world()
                .open_event(&EventSeed {
                    id: 8,
                    camera: &last_shown,
                    kind: "motion",
                    started_at_ms: T0 - 5 * MIN,
                    ended_at_ms: None,
                })
                .unwrap();
            f.wait_for(&format!(
                "document.querySelector('.live-tile[data-camera-id=\"{last_shown}\"]')?.dataset.motion === 'active'"
            ))
            .await
            .unwrap();
            let now = active(&page).await;
            assert_ne!(now, json!("BODY"), "focus was dropped to <body> by a reorder (it was on {last_shown})");
            assert_eq!(now, json!(last_shown), "focus stays on the focused tile's link");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Exactly one tab stop in every reachable state: on load, after focusing a middle tile, after a synthetic window-style focusout
/// (relatedTarget null while the link stays the active element), after a real blur, and after full screen and back.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn there_is_exactly_one_tab_stop_through_focus_blur_and_a_full_screen_round_trip() {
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
            focus(f, &link_of("cam-main")).await;
            f.wait_for(&format!("JSON.stringify({TAB_ORDER}) === '[\"cam-main\"]'")).await.unwrap();
            // The window losing focus: Chrome fires focusout with no relatedTarget and keeps the active element.
            page.evaluate(&format!(
                "document.querySelector({}).dispatchEvent(new FocusEvent('focusout', {{ bubbles: true, relatedTarget: null }}))",
                json!(link_of("cam-main"))
            ))
            .await
            .unwrap();
            assert_eq!(page.evaluate(TAB_ORDER).await.unwrap(), json!(["cam-main"]), "a window blur keeps the place");
            // A real blur to nothing resets to the first visual tile.
            page.evaluate("document.activeElement.blur()").await.unwrap();
            f.wait_for(&format!("JSON.stringify({TAB_ORDER}) === '[\"cam-sub\"]'")).await.unwrap();
            // Full screen and back.
            focus(f, &link_of("cam-yard")).await;
            wait_active(f, "cam-yard").await;
            for kind in ["keyDown", "keyUp"] {
                let mut p = json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
                if kind == "keyDown" {
                    p["text"] = json!("\r");
                }
                page.send("Input.dispatchKeyEvent", p).await.unwrap();
            }
            f.wait_for("location.pathname === '/live/cam-yard'").await.unwrap();
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')").await.unwrap();
            f.wait_for(&format!("{TAB_ORDER}.length === 1")).await.unwrap();
            // Zero or two stops would fail here; also check every tile link is -1 or 0.
            let bad = page
                .evaluate("[...document.querySelectorAll('.tile-open')].filter((l) => l.tabIndex !== 0 && l.tabIndex !== -1).length")
                .await
                .unwrap();
            assert_eq!(bad, json!(0));
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Closing full screen returns focus to the tile that opened it (WCAG 2.4.3 for a modal dialog).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn closing_full_screen_returns_focus_to_the_tile_that_opened_it() {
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
            focus(f, &link_of("cam-yard")).await;
            wait_active(f, "cam-yard").await;
            for kind in ["keyDown", "keyUp"] {
                let mut p = json!({ "type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 });
                if kind == "keyDown" {
                    p["text"] = json!("\r");
                }
                page.send("Input.dispatchKeyEvent", p).await.unwrap();
            }
            f.wait_for("!!document.getElementById('live-full')").await.unwrap();
            press(&page, "Escape", 27, false).await;
            f.wait_for("location.pathname === '/live' && !document.getElementById('live-full')").await.unwrap();
            let now = active(&page).await;
            let stop = page.evaluate(TAB_ORDER).await.unwrap();
            assert_eq!((now, stop), (json!("cam-yard"), json!(["cam-yard"])), "focus and the tab stop after closing");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Ctrl, Alt and Meta with an arrow, Home, End or Tab are the browser's: the grid neither moves focus nor prevents the default.
/// Shift with an arrow (text selection, caret browsing) is not swallowed either.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn modified_keys_are_not_taken_by_the_grid() {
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
            page.evaluate("(() => { window.__prevented = []; document.addEventListener('keydown', (e) => window.__prevented.push([e.key, e.ctrlKey, e.altKey, e.metaKey, e.shiftKey, e.defaultPrevented])); return true; })()")
                .await
                .unwrap();
            focus(f, &link_of("cam-main")).await;
            wait_active(f, "cam-main").await;
            let mut table = Vec::new();
            for (key, vk) in [("ArrowRight", 39), ("ArrowLeft", 37), ("Home", 36), ("End", 35), ("ArrowDown", 40)] {
                for modifiers in [1_u32, 2, 4] {
                    press_mod(&page, key, vk, modifiers).await;
                    table.push((key, modifiers, active(&page).await));
                    // Back to a known place in case it moved.
                    focus(f, &link_of("cam-main")).await;
                }
            }
            for (key, modifiers, now) in &table {
                assert_eq!(*now, json!("cam-main"), "{key} with modifiers {modifiers} moved focus");
            }
            let prevented = page.evaluate("window.__prevented.filter((p) => p[5]).length").await.unwrap();
            assert_eq!(prevented, json!(0), "a modified key had its default prevented: {}", page.evaluate("JSON.stringify(window.__prevented)").await.unwrap());
            // Shift+arrow.
            press(&page, "ArrowRight", 39, true).await;
            assert_eq!(active(&page).await, json!("cam-main"), "Shift+ArrowRight is taken by the grid");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A geometric oracle: on a real multi-row layout, `ArrowDown` lands on the tile drawn directly below (or the last tile of a
/// short last row), `ArrowRight` on the next in reading order of the drawn boxes, and Tab walks
/// the tiles in drawn reading order, after a reorder that moves a late tile first. Also Tab past the last shown tile leaves the
/// grid to the element after it, never to a hidden ("+N more") camera.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn keys_follow_the_drawn_boxes_on_a_multi_row_grid_with_overflow() {
    for width in [768_u32, 1280] {
        keys_follow_the_drawn_boxes_at(width).await;
    }
}

async fn keys_follow_the_drawn_boxes_at(width: u32) {
    let done = tokio::time::timeout(GUARD, async {
        let n = 12;
        let f = Fixture::start(n_world(n), dist::load_default().unwrap()).await.unwrap();
        f.run(async |f| {
            sign_in(f).await;
            {
                open_live(f, width, n).await;
                let page = f.page();
                // Move a late camera first (visible or not) so the DOM and the visual order differ.
                let eid = u64::from(width);
                open_motion(f, eid, &id(n - 1));
                f.wait_for(&format!(
                    "document.querySelector('.live-tile[data-camera-id=\"{}\"]')?.dataset.position === '0'",
                    id(n - 1)
                ))
                .await
                .unwrap();
                // Reading order of the drawn boxes.
                let drawn: Value = page
                    .evaluate("(() => { const t = [...document.querySelectorAll('.live-tile')].map((e) => { const b = e.getBoundingClientRect(); return { id: e.dataset.cameraId, x: Math.round(b.left), y: Math.round(b.top) }; }); t.sort((a, b) => a.y - b.y || a.x - b.x); return t; })()")
                    .await
                    .unwrap();
                let drawn = drawn.as_array().unwrap().clone();
                let ids: Vec<String> = drawn.iter().map(|t| t["id"].as_str().unwrap().to_owned()).collect();
                assert_eq!(page.evaluate(VISUAL).await.unwrap(), json!(ids), "data-position order is the drawn order at {width}");
                // Tab through.
                focus(f, "#before").await;
                for want in &ids {
                    press(&page, "Tab", 9, false).await;
                    assert_eq!(active(&page).await, json!(want), "Tab at {width}");
                }
                press(&page, "Tab", 9, false).await;
                assert_eq!(active(&page).await, json!("after"), "Tab past the last shown tile at {width}");
                // Arrows against geometry.
                for (i, t) in drawn.iter().enumerate() {
                    let (x, y) = (t["x"].as_i64().unwrap(), t["y"].as_i64().unwrap());
                    let below_row: Vec<&Value> = drawn.iter().filter(|o| o["y"].as_i64().unwrap() > y).collect();
                    let next_y = below_row.iter().map(|o| o["y"].as_i64().unwrap()).min();
                    let want_down = next_y.map(|ny| {
                        let row: Vec<&&Value> = below_row.iter().filter(|o| o["y"].as_i64().unwrap() == ny).collect();
                        row.iter()
                            .find(|o| o["x"].as_i64().unwrap() == x)
                            .or_else(|| row.iter().max_by_key(|o| o["x"].as_i64().unwrap()))
                            .map(|o| o["id"].as_str().unwrap().to_owned())
                            .unwrap()
                    });
                    let me = t["id"].as_str().unwrap();
                    focus(f, &link_of(me)).await;
                    wait_active(f, me).await;
                    press(&page, "ArrowDown", 40, false).await;
                    let got = active(&page).await;
                    assert_eq!(got, json!(want_down.clone().unwrap_or_else(|| me.to_owned())), "ArrowDown from {me} (#{i}) at {width}");
                    focus(f, &link_of(me)).await;
                    press(&page, "ArrowRight", 39, false).await;
                    let want_right = drawn.get(i.saturating_add(1)).map_or(me, |o| o["id"].as_str().unwrap());
                    assert_eq!(active(&page).await, json!(want_right), "ArrowRight from {me} at {width}");
                }
                let tab_stops = page.evaluate(&format!("{TAB_ORDER}.length")).await.unwrap();
                assert_eq!(tab_stops, json!(1), "one tab stop at {width}");
            }
        })
        .await
        .unwrap();
    })
    .await;
    assert!(done.is_ok(), "the test hung at {width} px");
}
