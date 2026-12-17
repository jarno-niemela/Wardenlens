//! #717: a failure of the live capabilities fetch is kept for its session only, through the real Leptos bundle in a real
//! Chrome, the real `wardenlens-api` live routes and a fake hub. The first fetch answers `503` (the page detects: it
//! believes it is on HTTP/2, so its tile uses HTTP); the server then recovers, the session ends, the user signs in again
//! **without a page load**, and the next tile asks again and uses the server's advice (`ws`: the harness speaks plain
//! HTTP/1.1, so the real handler recommends `ws`). Before the fix the failure was kept for the life of the page and the
//! tile stayed on what the page detected.
//!
//! The page's monotonic clock (`performance.now()`) is **frozen** once the first failure has been seen, so the 10 s backoff of a
//! transient failure can never pass: only the session change explains the second request. (The backoff inside one session is
//! `adv_717_r1.rs`.)
//!
//! The revoke is noticed by the page's own camera refresh (every 10 s of real time); nothing sleeps: every wait is a
//! condition on the page, under a hang guard.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::ClientClass;
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, World, dist, password};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const CAPABILITIES: &str = "/api/v1/live/capabilities";
/// How long the page may take to notice the ended session (its camera refresh runs every 10 s).
const REVOKE_WAIT: Duration = Duration::from_secs(40);
const TILE: &str = ".live-tile[data-camera-id=\"cam-sub\"]";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
}

fn capability_requests(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.as_str() == CAPABILITIES)
        .count()
}

/// The tile plays and uses `transport`.
fn tile_plays_over(transport: &str) -> String {
    format!(
        "(() => {{ const t = document.querySelector({TILE:?}); return !!t && t.dataset.streamState === 'playing' && t.dataset.transport === {transport:?}; }})()"
    )
}

async fn type_into(f: &Fixture, id: &str, value: &str) {
    f.page()
        .evaluate(&format!(
            "(() => {{ const e = document.getElementById({id:?}); e.value = {value:?}; e.dispatchEvent(new Event('input', {{ bubbles: true }})); return e.value; }})()"
        ))
        .await
        .unwrap();
}

/// #717: the `503` of the first fetch is not kept past the session that met it.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_503_of_the_capabilities_is_asked_again_in_a_new_session_and_the_next_tile_follows_it() {
    tokio::time::timeout(GUARD, async {
        let hub = LiveHub::new().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
            .await
            .unwrap();
        f.run(async |f| {
            // Only the page pretends to be on h2 (the server sees plain HTTP/1.1 and recommends `ws`).
            f.page()
                .send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); const now = performance.now.bind(performance); window.__wl_frozen = null; performance.now = () => (window.__wl_frozen === null ? now() : window.__wl_frozen); })();" }),
                )
                .await
                .unwrap();
            f.world().answer_503_on(CAPABILITIES);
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
            // The first fetch failed: the page detects (h2, so HTTP).
            f.wait_for(&tile_plays_over("http")).await.unwrap();
            assert_eq!(capability_requests(f), 1, "{:?}", f.world().requests());
            f.page()
                .evaluate("(() => { window.__same_page = true; window.__wl_frozen = performance.now(); return true; })()")
                .await
                .unwrap();

            // The server recovers and the session ends; the page notices and shows the login (no page load).
            f.world().stop_answering_503_on(CAPABILITIES);
            assert_eq!(f.world().end_sessions(), 1);
            f.page()
                .wait_for_within(&format!("{READY} === 'login'"), REVOKE_WAIT)
                .await
                .unwrap();
            type_into(f, "login-username", "viewer-1").await;
            type_into(f, "login-password", password()).await;
            click(&f.page(), f.browser().layers(), "#login-submit").await;
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();

            // The new session asks again and the tile follows the server's advice, over the socket.
            f.wait_for(&tile_plays_over("ws")).await.unwrap();
            assert_eq!(capability_requests(f), 2, "{:?}", f.world().requests());
            assert_eq!(
                f.page().evaluate("window.__same_page === true").await.unwrap(),
                true,
                "the page was not reloaded: its cache lived through the sign-in"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
