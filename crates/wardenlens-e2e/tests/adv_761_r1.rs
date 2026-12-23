//! Adversarial browser tests for task #761 (the Archive page plays recordings), round 1. Loopback only, an ephemeral port,
//! no sleeps: every wait is a condition on the page. The camera's recordings listing is held in the page (a `fetch`
//! wrapper whose promise the test releases), so the window between a camera change and its listing is reached
//! deterministically, never by timing.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use common::GUARD;
use serde_json::json;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, Run, START_UNIX_MS, Session, Theme, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// `cam-sub`'s minute at 11:30 today (hot). `cam-main` has nothing today.
const A_START: i64 = START_UNIX_MS - 1_800_000;

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_recordings(
            "cam-sub",
            &[Run {
                ago_ms: 1_800_000,
                segments: 30,
            }],
        )
        .unwrap()
        .with_recordings(
            "cam-main",
            &[Run {
                ago_ms: 25 * 3_600_000,
                segments: 30,
            }],
        )
        .unwrap()
}

async fn start() -> Fixture {
    Fixture::start(world(), dist::load_default().unwrap())
        .await
        .unwrap()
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

async fn open_archive(f: &Fixture) {
    f.open("/archive").await.unwrap();
    f.wait_for(&format!("{READY} === 'archive'")).await.unwrap();
    f.wait_for("document.querySelector('#archive-timeline')?.dataset.recordings === 'ready'")
        .await
        .unwrap();
    f.set_view(1280, Theme::Light).await.unwrap();
}

/// Holds every recordings listing of `cam-main` until `window.__release()` is called.
const HOLD_CAM_MAIN_LISTING: &str = "(() => { const real = window.fetch.bind(window); window.__held = []; window.__release = () => { for (const go of window.__held) go(); window.__held = []; return true; }; window.fetch = (u, i) => { const url = String(u?.url ?? u); if (url.includes('/api/v1/recordings') && url.includes('camera=cam-main')) { return new Promise((res, rej) => window.__held.push(() => real(u, i).then(res, rej))); } return real(u, i); }; return true; })()";

/// Switches to `cam-main` with its listing held: the page now shows `cam-main` and its listing is loading.
async fn switch_with_listing_held(page: &Session) {
    page.evaluate(HOLD_CAM_MAIN_LISTING).await.unwrap();
    page.evaluate(
        "(() => { const s = document.querySelector('#archive-camera'); s.value = 'cam-main'; s.dispatchEvent(new Event('change', { bubbles: true })); return s.value; })()",
    )
    .await
    .unwrap();
    page.wait_for("document.querySelector('#archive-page').dataset.cameraId === 'cam-main' && document.querySelector('#archive-timeline').dataset.recordings === 'loading' && window.__held.length > 0")
        .await
        .unwrap();
}

/// While `cam-main`'s listing loads, the list must not offer `cam-sub`'s stretches as links that play `cam-main`: a link named
/// "Play Garage from 11:30:00" to `/live/cam-main?t=<cam-sub's start>` plays the wrong camera at a time it never recorded.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv761_list_never_links_the_new_camera_to_the_old_cameras_stretches() {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            assert_eq!(
                page.evaluate("document.querySelectorAll('#archive-spans a.archive-play').length")
                    .await
                    .unwrap(),
                1
            );
            switch_with_listing_held(&page).await;
            let wrong = page
                .evaluate(&format!(
                    "[...document.querySelectorAll('#archive-spans a.archive-play')].filter((a) => a.getAttribute('href') === '/live/cam-main?t={A_START}').map((a) => a.getAttribute('aria-label'))"
                ))
                .await
                .unwrap();
            assert_eq!(
                wrong,
                json!([]),
                "the list offers cam-sub's stretch as a link that plays cam-main"
            );
            page.evaluate("window.__release()").await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// While `cam-main`'s listing loads, a click on the timeline where `cam-sub`'s stretch is drawn must not open the player
/// for `cam-main` at a time `cam-main` never recorded.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn adv761_timeline_click_while_the_new_camera_loads_never_plays_it_at_the_old_cameras_stretch()
 {
    tokio::time::timeout(GUARD, async {
        let f = start().await;
        f.run(async |f| {
            sign_in(f).await;
            open_archive(f).await;
            let page = f.page();
            switch_with_listing_held(&page).await;
            let at = page
                .evaluate(&format!(
                    "(() => {{ const t = document.querySelector('#archive-timeline'); const r = t.querySelector('.timeline-svg').getBoundingClientRect(); const a = Number(t.dataset.windowStart); const b = Number(t.dataset.windowEnd); return [r.left + ({ms} - a) / (b - a) * r.width, r.top + r.height / 2]; }})()",
                    ms = A_START + 30_000
                ))
                .await
                .unwrap();
            let (x, y) = (at[0].as_f64().unwrap(), at[1].as_f64().unwrap());
            for (kind, buttons) in [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 0)] {
                page.send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" { "none" } else { "left" }, "buttons": buttons, "clickCount": 1 }),
                )
                .await
                .unwrap();
            }
            // Either the click opened something or the page drew the cursor where it was pressed.
            page.wait_for("location.pathname !== '/archive/cam-main' || document.querySelectorAll('.timeline-cursor').length === 1")
                .await
                .unwrap();
            assert_eq!(
                page.evaluate("location.pathname + location.search").await.unwrap(),
                "/archive/cam-main",
                "a click on cam-sub's drawn stretch opened cam-main's player"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
