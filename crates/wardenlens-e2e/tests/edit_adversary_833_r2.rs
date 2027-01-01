//! Attacks on round 2 of the editor of the ignored areas (task #833) in a real Chrome: the browser takes a finger away from the page
//! ("cancelled"), the own one or another one.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PAGE: &str = "/cameras/cam-a/filter";
const IS_OPEN: &str = "document.getElementById('filter-editor') !== null";
const PLACE: &str = "document.getElementById('filter-editor-place').textContent";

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

/// The browser takes a finger away. If it is the one that selects, its selection goes back to what it was before it; if it is
/// another one, the first goes on.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn only_the_finger_that_selects_takes_its_selection_back_when_it_is_cancelled() {
    run(async |f| {
        open(f, PAGE).await;
        begin(f).await;
        // Without a capture: the pointers are made here, and the browser does not know them.
        act(f, "document.getElementById('filter-mask-surface').setPointerCapture = () => {}").await;
        let finger = async |kind: &str, is_primary: bool, cell: [u32; 2]| {
            let [x, y] = middle(f, cell).await;
            let (id, buttons) = (if is_primary { 7 } else { 8 }, u8::from(kind != "pointerup" && kind != "pointercancel"));
            act(f, &format!("document.getElementById('filter-mask-surface').dispatchEvent(new PointerEvent('{kind}', {{ bubbles: true, cancelable: true, pointerType: 'touch', pointerId: {id}, isPrimary: {is_primary}, button: 0, buttons: {buttons}, clientX: {x}, clientY: {y} }}))")).await;
        };
        finger("pointerdown", true, [3, 3]).await;
        finger("pointermove", true, [5, 3]).await;
        wait(f, &format!("{PLACE}.endsWith('3 squares selected.')")).await;
        finger("pointerdown", false, [20, 15]).await;
        finger("pointermove", false, [25, 18]).await;
        finger("pointercancel", false, [25, 18]).await;
        wait(f, &format!("{PLACE}.endsWith('3 squares selected.')")).await;
        finger("pointermove", true, [9, 3]).await;
        wait(f, &format!("{PLACE}.endsWith('7 squares selected.')")).await;
        finger("pointerup", true, [9, 3]).await;
        finger("pointerdown", true, [3, 10]).await;
        finger("pointermove", true, [5, 10]).await;
        wait(f, &format!("{PLACE}.endsWith('10 squares selected.')")).await;
        finger("pointercancel", true, [5, 10]).await;
        wait(f, &format!("{PLACE}.endsWith('7 squares selected.')")).await;
    })
    .await;
}
