//! #647: a `401` on a live stream tile ends the session at once, through the real Leptos bundle in a real Chrome, the real
//! `wardenlens-api` live routes and a fake hub. Before the fix a tile that met a `401` (or an auth close) only stopped itself
//! and the user stayed on Live until the camera list's own refresh, every 10 s, met a `401` of its own.
//!
//! Rows: (a) the HTTP stream endpoint alone answers `401` (`World::answer_401_on`; the cameras, the preferences and the
//! session stay valid, so nothing but the tile can tell) and Live goes to `/login?next=%2Flive`; (b) the WebSocket stream: a
//! browser reports a refused upgrade as close `1006`, never as a `401`, so the only way to the tile's auth close is the
//! server's own: the live socket re-validates its credential every 30 s of real time (`revalidation::watch`, a tokio interval
//! that `World::advance` cannot drive) and closes `4401` after `end` `auth`. The row ends the sessions in the fake store and
//! waits on the page.
//!
//! Both rows stop the page's intervals (its camera refresh and clock tick) after the page is ready, so that the refresh cannot
//! be what ends the session: the wait is on the page, under a hang guard, never on a sleep.
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`.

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
use wardenlens_e2e::{Fixture, LiveHub, START_GUARD, World, dist, password};

/// The hang guard of the WebSocket row: the server's re-validation period is 30 s of real time.
const WS_GUARD: Duration = START_GUARD.saturating_add(Duration::from_secs(150));
/// How long the wait for the server's re-validation may take (its period is 30 s).
const REVOKE_WAIT: Duration = Duration::from_secs(60);
const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
}

async fn start(class: ClientClass) -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let live = hub.settings(class).unwrap();
    let f = Fixture::start_live(world(), dist::load_default().unwrap(), live)
        .await
        .unwrap();
    (f, hub)
}

/// Makes the page believe its connection is HTTP/2, so that a local client's tiles use the HTTP transport (see
/// `live_305::pretend_http2`).
async fn pretend_http2(f: &Fixture) {
    // The server describes the connection the same way (#570): the page reads the capabilities before it decides.
    f.world().describe_connections_as_h2();
    f.page()
        .send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); })();" }),
        )
        .await
        .unwrap();
}

/// Signs in through the real login route from the page's own origin; the browser keeps the cookie.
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

/// Stops the page's intervals (the camera refresh and the clock tick), so that only the tile can end the session. The browser
/// numbers intervals and timeouts from one counter, so `clearInterval` over the range also clears any pending `setTimeout`.
async fn stop_page_timers(f: &Fixture) {
    f.page()
        .evaluate("(() => { for (let i = 0; i < 100000; i++) clearInterval(i); return true; })()")
        .await
        .unwrap();
}

async fn location(f: &Fixture) -> String {
    f.page()
        .evaluate("location.pathname + location.search")
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// (a) The HTTP stream endpoint alone answers `401`: the tile's request is refused, the session is still valid for every
/// other call, and Live goes to `/login?next=%2Flive` at once.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_401_on_the_http_stream_alone_ends_the_session_and_shows_the_login() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            pretend_http2(f).await;
            sign_in(f).await;
            f.world().answer_401_on("/api/v1/cameras/cam-sub/live");
            f.open("/live").await.unwrap();
            stop_page_timers(f).await;
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            assert_eq!(location(f).await, "/login?next=%2Flive");
            let streams = f
                .world()
                .requests()
                .iter()
                .filter(|r| r.split('?').next() == Some("/api/v1/cameras/cam-sub/live"))
                .count();
            assert!(streams >= 1, "the tile asked for its stream");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// (b) The WebSocket stream's auth close (`end` `auth`, then `4401`, after the server's re-validation finds the session
/// gone) ends the session at once. `world()` has no `with_events`, so the page's event socket is not connected: the tile's auth
/// close is the only `4401` that can end the session here.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn an_auth_close_on_the_websocket_stream_ends_the_session_and_shows_the_login() {
    tokio::time::timeout(WS_GUARD, async {
        let (f, hub) = start(ClientClass::Remote).await;
        f.run(async |f| {
            sign_in(f).await;
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            // The tile's socket is open before the session ends, and nothing but the socket can end it afterwards.
            hub.wait_until("the tile's socket is open", Duration::from_secs(20), |s| {
                s.open == 1
            })
            .await
            .unwrap();
            stop_page_timers(f).await;
            assert_eq!(f.world().end_sessions(), 1);
            f.page()
                .wait_for_within(&format!("{READY} === 'login'"), REVOKE_WAIT)
                .await
                .unwrap();
            assert_eq!(location(f).await, "/login?next=%2Flive");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
