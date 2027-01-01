//! Attacks on the editor of the ignored areas (task #833) in a real Chrome: a mouse that only passes over the picture after the
//! keyboard has selected, a second finger that lifts, and changes that have to outlive a sign-in although leaving was tried before.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click, focus, press_enter};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "/cameras/cam-a/filter";
const IS_OPEN: &str = "document.getElementById('filter-editor') !== null";
const PLACE: &str = "document.getElementById('filter-editor-place').textContent";
const DIRTY: &str = "document.getElementById('filter-editor-note')?.dataset.dirty";
const ASKS: &str = "document.getElementById('filter-leave')?.open";
const PATH: &str = "location.pathname";

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

/// Runs a statement whose value does not matter.
async fn act(f: &Fixture, script: &str) {
    eval(f, &format!("(() => {{ {script}; return true; }})()")).await;
}

async fn wait(f: &Fixture, condition: &str) {
    let is_so = f.wait_for(condition).await.is_ok();
    let page = "document.getElementById('filter-editor')?.textContent ?? document.body.textContent";
    assert!(is_so, "{condition}: {}", eval(f, page).await);
}

async fn open(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    wait(f, &format!("{READY} === 'cameras'")).await;
}

/// Runs `body` signed in as an admin, under the hang guard, without live video.
async fn run(body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let world = World::new()
            .with_user("user-1", Role::Admin)
            .and_then(|w| w.with_camera_and_sub("cam-a", "Garden path"))
            .and_then(|w| w.with_mask("cam-a"))
            .unwrap();
        let ui = dist::load_default().unwrap();
        let f = Fixture::start(world, ui).await.unwrap();
        f.run(async |f| {
            let emulate = json!({ "enabled": true });
            f.page()
                .send("Emulation.setFocusEmulationEnabled", emulate)
                .await
                .unwrap();
            f.open("/login").await.unwrap();
            wait(f, &format!("{READY} === 'login'")).await;
            sign_in(f).await;
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// With a request of its own, so the page that is open does not notice.
async fn sign_in(f: &Fixture) {
    let login = json!({ "username": "user-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login");
}

/// Brings `selector` to the middle of the window and clicks it.
async fn press(f: &Fixture, selector: &str) {
    to_the_middle(f, selector).await;
    click(&f.page(), f.browser().layers(), selector).await;
}

async fn to_the_middle(f: &Fixture, selector: &str) {
    wait(f, &format!("document.querySelector({selector:?}) !== null")).await;
    eval(f, &format!("(() => {{ document.querySelector({selector:?}).scrollIntoView({{ block: 'center' }}); return true; }})()")).await;
}

async fn begin(f: &Fixture) {
    press(f, "#filter-edit").await;
    wait(f, IS_OPEN).await;
    to_the_middle(f, "#filter-mask-surface").await;
}

/// The middle of a cell in the window. Without a picture the grid fills the box.
async fn middle(f: &Fixture, [column, row]: [u32; 2]) -> [f64; 2] {
    let at = eval(f, &format!("(() => {{ const b = document.getElementById('filter-mask-surface').getBoundingClientRect(); return [b.x + ({column} + 0.5) * b.width / 32, b.y + ({row} + 0.5) * b.height / 24]; }})()")).await;
    [0, 1].map(|n: usize| at.get(n).and_then(Value::as_f64).unwrap())
}

/// The left button goes down on the first cell, along the others, and up on the last one.
async fn drag(f: &Fixture, way: &[[u32; 2]]) {
    to_the_middle(f, "#filter-mask-surface").await;
    let mouse = async |kind: &str, [x, y]: [f64; 2]| {
        let params = json!({ "type": kind, "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1 });
        f.page()
            .send("Input.dispatchMouseEvent", params)
            .await
            .unwrap();
    };
    let (Some(first), Some(last)) = (way.first(), way.last()) else {
        return;
    };
    mouse("mousePressed", middle(f, *first).await).await;
    for cell in way.iter().skip(1) {
        mouse("mouseMoved", middle(f, *cell).await).await;
    }
    mouse("mouseReleased", middle(f, *last).await).await;
}

async fn key(f: &Fixture, key: &str, code: u32, with_shift: bool) {
    let modifiers = if with_shift { 8 } else { 0 };
    for kind in ["rawKeyDown", "keyUp"] {
        let params = json!({ "type": kind, "key": key, "code": if key == " " { "Space" } else { key }, "windowsVirtualKeyCode": code, "modifiers": modifiers });
        f.page()
            .send("Input.dispatchKeyEvent", params)
            .await
            .unwrap();
    }
}

/// Adds the square at column 1, row 2, and nothing else.
async fn add_one(f: &Fixture) {
    begin(f).await;
    drag(f, &[[0, 1]]).await;
    press(f, "[data-tool=\"added\"]").await;
    wait(f, &format!("{DIRTY} === 'true'")).await;
}

/// Shift and the arrows have selected three squares. The mouse then crosses the picture on its way to the buttons, without a
/// button pressed: it selects nothing.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_mouse_that_only_passes_does_not_change_what_the_keyboard_selected() {
    run(async |f| {
        open(f, PAGE).await;
        begin(f).await;
        focus(f, "#filter-mask-surface").await;
        for _ in 0..2 {
            key(f, "ArrowRight", 39, true).await;
        }
        wait(f, &format!("{PLACE}.endsWith('3 squares selected.')")).await;
        for cell in [[25, 2], [28, 12], [30, 22]] {
            let [x, y] = middle(f, cell).await;
            let params =
                json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none", "buttons": 0 });
            f.page()
                .send("Input.dispatchMouseEvent", params)
                .await
                .unwrap();
        }
        let place = eval(f, PLACE).await;
        assert!(
            place.as_str().unwrap().ends_with("3 squares selected."),
            "{place}"
        );
    })
    .await;
}

/// One finger draws, and the hand touches the picture with another one for a moment.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_second_finger_that_lifts_does_not_end_the_drag_of_the_first() {
    run(async |f| {
        open(f, PAGE).await;
        begin(f).await;
        // What the browser tells, so that it is known that only the second finger has lifted.
        act(f, "window.__told = []; for (const kind of ['pointerdown', 'pointerup', 'pointercancel']) document.addEventListener(kind, (e) => window.__told.push(`${kind} ${e.isPrimary}`), true)").await;
        let mut at = Vec::new();
        for (id, cell) in [(1, [3, 3]), (1, [5, 3]), (2, [20, 15]), (1, [9, 3])] {
            let [x, y] = middle(f, cell).await;
            at.push(json!({ "x": x, "y": y, "id": id }));
        }
        for (kind, points) in [
            ("touchStart", json!([at[0]])),
            ("touchMove", json!([at[1]])),
            ("touchStart", json!([at[1], at[2]])),
            ("touchEnd", json!([at[2]])),
            ("touchMove", json!([at[3]])),
            ("touchEnd", json!([])),
        ] {
            let params = json!({ "type": kind, "touchPoints": points });
            f.page()
                .send("Input.dispatchTouchEvent", params)
                .await
                .unwrap();
        }
        assert_eq!(
            eval(f, "window.__told").await,
            json!(["pointerdown true", "pointerdown false", "pointerup false", "pointerup true"])
        );
        let place = eval(f, PLACE).await;
        assert!(
            place.as_str().unwrap().ends_with("7 squares selected."),
            "{place}"
        );
    })
    .await;
}

/// "Leave without saving" for a sign-out that failed: the page stays, and so do the changes. When the sign-in ends later, nobody
/// has agreed to lose them.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn changes_outlive_an_ended_sign_in_also_after_a_sign_out_that_failed() {
    run(async |f| {
        open(f, PAGE).await;
        add_one(f).await;
        act(f, "window.__real = window.fetch; window.fetch = () => Promise.reject(new TypeError('no network'))").await;
        act(f, "document.getElementById('logout-button').click()").await;
        wait(f, &format!("{ASKS} === true")).await;
        press(f, "#filter-leave-go").await;
        wait(f, "document.getElementById('logout-error') !== null").await;
        act(f, "window.fetch = window.__real").await;
        assert_eq!(eval(f, DIRTY).await, "true", "the page and its changes are still there");

        f.world().end_sessions();
        press(f, "#filter-editor-save").await;
        wait(f, &format!("{READY} === 'login'")).await;
        for (id, value) in [("login-username", "user-1"), ("login-password", password())] {
            focus(f, &format!("#{id}")).await;
            f.page().send("Input.insertText", json!({ "text": value })).await.unwrap();
        }
        press_enter(&f.page()).await;
        wait(f, &format!("{PATH} === '{PAGE}' && {READY} === 'cameras' && document.getElementById('filter-mask-box') !== null")).await;
        assert_eq!(eval(f, IS_OPEN).await, true, "the changes are gone");
        assert_eq!(eval(f, DIRTY).await, "true");
    })
    .await;
}
