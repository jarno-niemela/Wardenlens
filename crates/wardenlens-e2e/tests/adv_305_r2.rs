//! Adversary round 2 for task #305: the player over a plain HTTP/1.1 origin (the e2e server, and any loopback or
//! TLS-less deployment). ADR 0008 section 8: `recommended` is `ws` for every HTTP/1.1 connection because "an h1 page would
//! otherwise hit the browser's per-host limit of about 6 connections with several HTTP tiles". Loopback only, an ephemeral
//! port, no sleeps: every wait is a condition on the page or on the hub; the real clock is only a hang guard.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::GUARD;
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

const HUB_GUARD: Duration = Duration::from_secs(20);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const CAMERAS: usize = 9;

fn world() -> World {
    let mut w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
    for i in 0..CAMERAS {
        w = w
            .with_camera_and_sub(&format!("cam-{i}"), &format!("Camera {i}"))
            .unwrap();
    }
    w
}

async fn open_live(f: &Fixture) {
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
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.set_view(1920, Theme::Light).await.unwrap();
}

/// Every tile in the viewport of a local client on an HTTP/1.1 origin must hold a stream, and the page's other requests
/// must still complete. With HTTP for every tile, Chrome's six-connections-per-host limit for HTTP/1.1 queues the
/// seventh live `fetch` (and every API call after it) behind streams that never end.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle"]
async fn every_tile_in_view_streams_on_an_http1_origin_and_the_api_still_answers() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), ui, live).await.unwrap();
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            // Six streams: as many as Chrome lets one HTTP/1.1 host hold.
            hub.wait_until("six tiles stream", HUB_GUARD, |s| s.open >= 6)
                .await
                .unwrap();
            let in_view = page
                .evaluate(
                    "Array.from(document.querySelectorAll('.live-tile')).filter((t) => { const r = t.getBoundingClientRect(); return r.bottom > 0 && r.top < innerHeight && r.right > 0 && r.left < innerWidth; }).length",
                )
                .await
                .unwrap()
                .as_u64()
                .unwrap();
            let in_view = usize::try_from(in_view).unwrap();
            assert!(in_view > 6, "the attack needs more than six tiles in view, got {in_view}");
            // An ordinary API request on the same origin, while the tiles stream (the real clock is only a hang guard).
            let api = tokio::time::timeout(
                HUB_GUARD,
                page.evaluate_awaited("fetch('/api/v1/cameras').then((r) => r.status)"),
            )
            .await;
            let waited = hub
                .wait_until("every tile in view holds a stream", HUB_GUARD, |s| {
                    s.open == in_view
                })
                .await;
            let states = page
                .evaluate(
                    "Array.from(document.querySelectorAll('.live-tile')).map((t) => t.dataset.cameraId + ':' + t.dataset.transport + ':' + t.dataset.streamState).join(' ')",
                )
                .await
                .unwrap();
            assert!(
                matches!(api, Ok(Ok(ref v)) if v == 200),
                "the camera list did not answer while the tiles streamed: {api:?}; tiles: {states}"
            );
            assert!(waited.is_ok(), "{waited:?}; tiles: {states}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
