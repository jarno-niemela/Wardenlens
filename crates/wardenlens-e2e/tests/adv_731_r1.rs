//! Adversarial browser tests of #731 (round 1): `dom_slots` keeps a tile that stays shown at its DOM index, but when the grid
//! shrinks it moves a tile from beyond the new end into a free slot. The keyed `<For>` then re-inserts that tile, and a
//! re-insert blurs a focused tile (the #731 root cause). Before #731 the DOM was the registry order, and the same shrink moved
//! nothing. Real Chrome, real CDP input, the real bundle. Loopback only, no sleeps: every wait is a condition on the page.

#![expect(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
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
/// Tiles in visual order (by `data-position`).
const VISUAL: &str = "[...document.querySelectorAll('.live-tile')].sort((a, b) => Number(a.dataset.position) - Number(b.dataset.position)).map((t) => t.dataset.cameraId)";
/// Tiles in DOM order.
const DOM: &str = "[...document.querySelectorAll('.live-tile')].map((t) => t.dataset.cameraId)";
const VISIBLE: &str = "Number(document.getElementById('live-grid').dataset.visible)";

fn four_world() -> World {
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
        .with_camera("cam-lot", "Car park")
        .unwrap()
        .with_recordings("cam-main", &[run])
        .unwrap()
        .with_recordings("cam-yard", &[run])
        .unwrap()
        .with_events()
}

fn open_motion(f: &Fixture, eid: u64, camera: &str, started_at_ms: i64) {
    f.world()
        .open_event(&EventSeed {
            id: eid,
            camera,
            kind: "motion",
            started_at_ms,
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
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.json().then((j) => fetch('/api/v1/me/preferences', {{ method: 'PUT', headers: {{ 'Content-Type': 'application/json', 'X-Wardenlens-Csrf': j.csrf_token }}, body: JSON.stringify({{ grid_max: 4 }}) }})).then((r) => r.text().then(() => r.status)))"
        ))
        .await
        .unwrap();
    assert!(
        status == json!(200) || status == json!(204),
        "preferences: {status}"
    );
}

async fn open_live(f: &Fixture, width: u32, n: usize) {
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

async fn press(page: &Session, key: &str, vk: u32) {
    for kind in ["rawKeyDown", "keyUp"] {
        page.send(
            "Input.dispatchKeyEvent",
            json!({ "type": kind, "key": key, "code": key, "windowsVirtualKeyCode": vk, "modifiers": 0 }),
        )
        .await
        .unwrap();
    }
}

async fn active(page: &Session) -> Value {
    page.evaluate(ACTIVE).await.unwrap()
}

async fn wait_active(f: &Fixture, expect: &str) {
    f.wait_for(&format!("{ACTIVE} === {}", json!(expect)))
        .await
        .unwrap();
}

async fn strings(page: &Session, js: &str) -> Vec<String> {
    page.evaluate(js)
        .await
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

async fn two_frames(page: &Session) {
    page.evaluate_awaited(
        "new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))",
    )
    .await
    .unwrap();
}

async fn with_live(body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(four_world(), dist::load_default().unwrap(), live)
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

/// Four of four shown at 1280 px. The keyboard user moves to the tile LAST in the DOM, motion arrives on the DOM tile at index
/// `mover_at`, and the window narrows until two tiles are shown. The pin keeps the focused tile in the last place, so the grid
/// shows [mover, focused]; the focused tile must keep focus. Returns (DOM before, DOM after) for the message.
async fn narrow_with_pinned_last_dom_tile(movers_at: &[usize]) {
    with_live(async |f| {
        let page = f.page();
        open_live(f, 1280, 4).await;
        assert_eq!(
            page.evaluate(VISIBLE).await.unwrap(),
            json!(4),
            "precondition: four shown"
        );
        let dom = strings(&page, DOM).await;
        let visual = strings(&page, VISUAL).await;
        let focused = dom.last().unwrap().clone();
        let movers: Vec<String> = movers_at.iter().map(|i| dom.get(*i).unwrap().clone()).collect();
        let mover = movers.last().unwrap().clone();
        let place = visual.iter().position(|c| *c == focused).unwrap();
        f.page()
            .evaluate("document.querySelector('#before').focus()")
            .await
            .unwrap();
        press(&page, "Tab", 9).await;
        wait_active(f, visual.first().unwrap()).await;
        for step in 1..=place {
            press(&page, "ArrowRight", 39).await;
            wait_active(f, visual.get(step).unwrap()).await;
        }
        // Oldest first; the newest motion takes the first place.
        let n = movers.len();
        for (i, m) in movers.iter().enumerate() {
            let ago = i64::try_from(n - i).unwrap();
            open_motion(f, 20 + u64::try_from(i).unwrap(), m, T0 - ago * MIN);
            f.wait_for(&format!(
                "document.querySelector('.live-tile[data-camera-id=\"{m}\"]')?.dataset.motion === 'active'"
            ))
            .await
            .unwrap();
        }
        f.wait_for(&format!("{VISUAL}[0] === {}", json!(mover)))
            .await
            .unwrap();
        let ranked = strings(&page, VISUAL).await;
        assert_eq!(
            active(&page).await,
            json!(focused),
            "precondition: still on {focused}"
        );
        // Narrow the window until fewer than four tiles are shown (no key press in between: the pin is still on).
        let mut width = 1280;
        let mut steps = Vec::new();
        loop {
            width -= 10;
            assert!(width >= 200, "never fewer tiles: {steps:?}");
            f.set_view(width, Theme::Light).await.unwrap();
            f.wait_for(&format!(
                "innerWidth === {width} && document.querySelectorAll('.live-tile').length === {VISIBLE}"
            ))
            .await
            .unwrap();
            two_frames(&page).await;
            let visible = page.evaluate(VISIBLE).await.unwrap();
            steps.push((width, visible.clone(), page.evaluate(DOM).await.unwrap(), active(&page).await));
            if visible != json!(4) {
                break;
            }
        }
        let after = strings(&page, VISUAL).await;
        assert!(
            after.contains(&focused) && active(&page).await == json!(focused),
            "the keyboard-pinned {focused} lost focus or its place: DOM before {dom:?}, visual before {visual:?}, ranked {ranked:?}, movers {movers:?}, steps {steps:?}, visual after {after:?}"
        );
    })
    .await;
}

/// Control: the mover is the FIRST DOM tile, so the shrunk DOM is [mover, focused] and nothing is re-inserted.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn narrowing_keeps_the_pinned_tile_when_the_mover_is_first_in_the_dom() {
    narrow_with_pinned_last_dom_tile(&[0]).await;
}

/// The defect: the mover is the SECOND DOM tile, `dom_slots` gives [focused, mover], and the focused tile is moved from DOM
/// index 3 to 0 (re-inserted), which blurs it. Before #731 (registry order) the DOM was [mover, focused] with no move.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn narrowing_keeps_the_pinned_tile_when_the_mover_is_second_in_the_dom() {
    narrow_with_pinned_last_dom_tile(&[1]).await;
}

/// Motion on the third, then the second DOM tile: ranked [main, yard, sub, lot]; three places keep [main, yard, lot], and
/// `dom_slots` moves the focused `lot` from DOM index 3 to the slot `sub` freed at index 0.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn narrowing_keeps_the_pinned_tile_when_the_first_dom_tile_leaves() {
    narrow_with_pinned_last_dom_tile(&[2, 1]).await;
}
