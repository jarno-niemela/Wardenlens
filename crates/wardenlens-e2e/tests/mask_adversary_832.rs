//! Attacks on the ignored areas over the live picture (task #832) in a real Chrome: what the page says when the picture shows no
//! area, a stream that changes its shape, and a page that is left or hidden before its live stream has begun.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, click};
use serde_json::{Value, json};
use wardenlens_core::live::{ClientClass, Stream};
use wardenlens_core::motion::{AreaMark, AreasEdit, Cell, CellSet, FilterSwitch};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, SeededMask, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const PICTURE: &str = "document.getElementById('filter-mask-box')?.dataset.picture";
const HUB_WAIT: Duration = Duration::from_secs(20);
const PAGE: &str = "/cameras/cam-a/filter";

fn cells(columns: std::ops::Range<u8>, rows: std::ops::Range<u8>) -> CellSet {
    rows.flat_map(|row| {
        columns
            .clone()
            .filter_map(move |column| Cell::new(column, row))
    })
    .collect()
}

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .and_then(|w| w.with_camera_and_sub("cam-a", "Garden path"))
        .and_then(|w| w.with_camera("cam-b", "Garage"))
        .and_then(|w| w.with_mask("cam-a"))
        .and_then(|w| w.with_mask("cam-b"))
        .unwrap()
}

async fn eval(f: &Fixture, script: &str) -> Value {
    f.page().evaluate(script).await.unwrap()
}

async fn wait(f: &Fixture, condition: &str) {
    f.wait_for(condition).await.unwrap();
}

async fn open(f: &Fixture, path: &str) {
    f.open(path).await.unwrap();
    wait(f, &format!("{READY} === 'cameras'")).await;
}

/// What a page without a picture would say goes on until one is there.
async fn picture(f: &Fixture, is: &str) {
    wait(f, &format!("{PICTURE} === '{is}'")).await;
}

/// Runs `body` signed in as a viewer, under the hang guard, with live video or without.
async fn run(hub: Option<&LiveHub>, body: impl AsyncFnOnce(&Fixture)) {
    tokio::time::timeout(GUARD, async {
        let ui = dist::load_default().unwrap();
        let f = match hub {
            Some(hub) => Fixture::start_live(world(), ui, hub.settings(ClientClass::Local).unwrap()).await,
            None => Fixture::start(world(), ui).await,
        }
        .unwrap();
        f.run(async |f| {
            f.page()
                .send("Emulation.setFocusEmulationEnabled", json!({ "enabled": true }))
                .await
                .unwrap();
            f.open("/login").await.unwrap();
            wait(f, &format!("{READY} === 'login'")).await;
            let login = json!({ "username": "viewer-1", "password": password() }).to_string();
            let status = f
                .page()
                .evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {login:?} }}).then((r) => r.text().then(() => r.status))"
                ))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login");
            body(f).await;
        })
        .await
        .unwrap();
    })
    .await
    .unwrap();
}

/// Waits until `open` streams of cam-a (sub) and cam-b (main) are open at the hub: the requests themselves, not what the page
/// says of them.
async fn streams(hub: &LiveHub, what: &str, open: [usize; 2]) {
    hub.wait_until(what, HUB_WAIT, |s| {
        [
            s.open_of("cam-a", Stream::Sub),
            s.open_of("cam-b", Stream::Main),
        ] == open
    })
    .await
    .unwrap();
}

const TEXT: &str = "document.getElementById('filter-mask').textContent";

/// The camera films by day, and only its infrared pictures have taught the filter something.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn what_is_learned_in_the_other_mode_is_not_denied() {
    run(None, async |f| {
        f.world()
            .change_mask("cam-a", |m: &mut SeededMask| {
                m.learned_in_infrared = cells(2..7, 3..10);
            })
            .unwrap();
        open(f, PAGE).await;
        picture(f, "lost").await;
        let text = eval(f, TEXT).await;
        let text = text.as_str().unwrap();
        assert!(!text.contains("nothing is learned"), "{text}");
        assert!(
            text.contains("In infrared, at night: the ignored areas cover"),
            "{text}"
        );
    })
    .await;
}

/// The marks are there, but the server cannot read them, and nothing is learned yet.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn marks_that_cannot_be_read_are_not_said_to_be_none() {
    run(None, async |f| {
        f.world()
            .change_mask("cam-a", |m: &mut SeededMask| {
                m.edit(&AreasEdit::new([(AreaMark::Locked, 3, 4)], FilterSwitch::On).unwrap());
                m.is_unreadable = true;
            })
            .unwrap();
        open(f, PAGE).await;
        picture(f, "lost").await;
        let text = eval(f, TEXT).await;
        let text = text.as_str().unwrap();
        assert!(
            text.contains("cannot read the areas that were set by hand"),
            "{text}"
        );
        assert!(!text.contains("none was set by hand"), "{text}");
    })
    .await;
}

/// The stream comes back in another shape. The size of the video is given here; its event is the one of the browser.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn the_grid_follows_a_stream_that_changes_its_shape() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        f.world()
            .change_mask("cam-a", |m: &mut SeededMask| m.learned_by_day = cells(0..32, 0..24))
            .unwrap();
        open(f, PAGE).await;
        picture(f, "shown").await;
        for (width, height) in [(640, 480), (1080, 1920), (2560, 720), (0, 0), (320, 180)] {
            eval(f, &format!("(() => {{ const v = document.querySelector('.mask-video'); Object.defineProperty(v, 'videoWidth', {{ configurable: true, get: () => {width} }}); Object.defineProperty(v, 'videoHeight', {{ configurable: true, get: () => {height} }}); v.dispatchEvent(new Event('resize')); return true; }})()")).await;
            // A video that says nothing keeps the last shape.
            let (w, h) = if width == 0 { (2560, 720) } else { (width, height) };
            wait(f, &format!("(() => {{ const b = document.getElementById('filter-mask-box').getBoundingClientRect(); const s = Math.min(b.width / {w}, b.height / {h}); const want = [b.x + (b.width - {w} * s) / 2, b.y + (b.height - {h} * s) / 2, b.x + (b.width + {w} * s) / 2, b.y + (b.height + {h} * s) / 2]; const g = document.querySelector('#filter-mask-grid path[data-kind=\"learned\"]').getBoundingClientRect(); return [g.left, g.top, g.right, g.bottom].every((edge, n) => Math.abs(edge - want[n]) <= 1.5); }})()")).await;
        }
    })
    .await;
}

/// The page waits for what the server says about live video when it is left; and the next one is opened while hidden.
#[tokio::test]
#[ignore = "needs Chrome and the UI bundle; run by scripts/gate-ui"]
async fn a_page_that_is_left_or_hidden_before_its_stream_begins_never_asks_for_it() {
    let hub = LiveHub::endless().unwrap();
    run(Some(&hub), async |f| {
        let filter_of = |id: &str| format!("li[data-camera-id=\"{id}\"] [data-hook=\"camera-filter\"]");
        let set = |state: &str| format!("(() => {{ Object.defineProperty(document, 'visibilityState', {{ configurable: true, get: () => '{state}' }}); document.dispatchEvent(new Event('visibilitychange')); return true; }})()");
        let (page, layers) = (f.page(), f.browser().layers());
        open(f, "/cameras").await;
        f.set_view(1280, Theme::Light).await.unwrap();
        eval(f, "(() => { const real = window.fetch; window.__held = []; window.__open = false; window.fetch = async (...a) => { const url = typeof a[0] === 'string' ? a[0] : a[0].url; if (url.includes('capabilities') && !window.__open) await new Promise((go) => window.__held.push(go)); return real(...a); }; return true; })()").await;
        click(&page, layers, &filter_of("cam-a")).await;
        wait(f, "window.__held.length === 1").await;
        click(&page, layers, ".filter-back a").await;
        wait(f, "document.querySelectorAll('.camera-card').length === 2").await;
        eval(f, &set("hidden")).await;
        eval(f, "(() => { window.__open = true; window.__held.forEach((go) => go()); return true; })()").await;
        click(&page, layers, &filter_of("cam-b")).await;
        wait(f, "document.getElementById('filter-page')?.dataset.cameraId === 'cam-b' && document.querySelector('.mask-video') !== null").await;
        assert_eq!(hub.snapshot().asked("cam-b", Stream::Main), 0, "a hidden page asks for nothing");
        eval(f, &set("visible")).await;
        streams(&hub, "only the page that is seen", [0, 1]).await;
        assert_eq!(hub.snapshot().asked("cam-a", Stream::Sub), 0, "the page that was left asks for nothing");
    })
    .await;
}
