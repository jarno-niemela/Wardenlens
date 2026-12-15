//! Live video in the tiles and the full-screen view (task #305), through the real Leptos bundle in a real Chrome, the real
//! `wardenlens-api` live routes (HTTP and WebSocket) and a fake hub that serves the synthetic H.264 fixture
//! (`fixtures/testpattern-320x180.mp4`). Loopback only, an ephemeral port (never 8080), no sleeps: every wait is a
//! condition on the page (`wait_for`) or on the hub (`LiveHub::wait_until`, a channel).
//!
//! Needs a Chrome and the built bundle (`scripts/ui-build`), so every test is `#[ignore]`d and run by `scripts/gate-ui`
//! (`cargo test -p wardenlens-e2e --tests -- --ignored`).

#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

mod common;

use std::time::Duration;

use common::{GUARD, click};
use serde_json::json;
use wardenlens_core::live::{ClientClass, Mode, Stream};
use wardenlens_core::user::Role;
use wardenlens_e2e::{Fixture, LiveHub, Theme, World, dist, password};

/// The hub waits' own guard (a hang guard, not a pause): the page conditions have their own.
const HUB_GUARD: Duration = Duration::from_secs(20);

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";

/// Cam `cam-sub` has a sub stream (its tile asks for `sub`); `cam-main` has only a main stream (its tile asks for `main` in
/// keyframes mode).
fn world() -> World {
    World::new()
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera_and_sub("cam-sub", "Front door")
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
}

async fn start(class: ClientClass) -> (Fixture, LiveHub) {
    let hub = LiveHub::new().unwrap();
    let ui = dist::load_default().unwrap();
    let live = hub.settings(class).unwrap();
    let f = Fixture::start_live(world(), ui, live).await.unwrap();
    (f, hub)
}

/// Signs in through the real login route (the browser keeps the cookie) and opens `/live` at 1280 px.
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
    f.set_view(1280, Theme::Light).await.unwrap();
}

/// A condition that latches what a tile's `<video>` did and is true once it has been at `readyState >= 2` and its
/// `currentTime` has advanced **by playing**: samples count only while it is not seeking, and a seek (the live-edge
/// policy seeks to the edge of a short buffer) restarts the measure. `wait_for` evaluates it on every mutation and
/// every animation frame; the state sits on `window`, so the first call may be before any media arrives.
fn plays(selector: &str) -> String {
    format!(
        r"(() => {{
  const v = document.querySelector({selector:?});
  if (!v) return false;
  const all = (window.__plays ??= {{}});
  const st = (all[{selector:?}] ??= {{ last: null, advanced: false, maxReady: 0, hooked: false, seeks: 0 }});
  if (!st.hooked) {{
    st.hooked = true;
    v.addEventListener('seeking', () => {{ st.last = null; st.seeks += 1; }});
    v.addEventListener('seeked', () => {{ st.last = null; }});
  }}
  st.maxReady = Math.max(st.maxReady, v.readyState);
  if (v.readyState >= 2 && !v.seeking && !v.paused) {{
    if (st.last === null) st.last = v.currentTime;
    else if (v.currentTime > st.last + 0.02) st.advanced = true;
  }}
  return st.maxReady >= 2 && st.advanced;
}})()"
    )
}

/// Waits until the page counts `want` running WebSocket sessions (`data-ws-sessions`), a condition, not a sleep.
async fn sessions(page: &wardenlens_e2e::Session, want: usize) {
    page.wait_for(&format!(
        "document.getElementById('live-page')?.dataset.wsSessions === '{want}'"
    ))
    .await
    .unwrap();
}

/// Waits until the page counts `want` HTTP live streams holding a slot (`data-http-open`), a condition, not a sleep.
async fn http_slots(page: &wardenlens_e2e::Session, want: usize) {
    page.wait_for(&format!(
        "document.getElementById('live-page')?.dataset.httpOpen === '{want}'"
    ))
    .await
    .unwrap();
}

fn tile(camera: &str) -> String {
    format!(".live-tile[data-camera-id=\"{camera}\"]")
}

fn hide_page() -> &'static str {
    "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()"
}

fn show_page() -> &'static str {
    "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' }); document.dispatchEvent(new Event('visibilitychange')); return true; })()"
}

async fn press_escape(f: &Fixture) {
    for kind in ["keyDown", "keyUp"] {
        f.page()
            .send(
                "Input.dispatchKeyEvent",
                json!({ "type": kind, "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27 }),
            )
            .await
            .unwrap();
    }
}

/// ADR 0008 section 8: on an HTTP/1.1 page every tile uses a `WebSocket`, a local client on loopback included (a browser
/// opens about six connections per host, so HTTP tiles would starve the API). Changed from the round 2 test that
/// expected HTTP for a local client on this HTTP/1.1 harness: that was the defect. The sub-stream tile asks for `sub`
/// and the camera without a sub stream asks for `main` in keyframes mode, as before.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_local_clients_tiles_on_an_http1_page_play_over_the_websocket() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            page.wait_for(&plays(&format!("{} video", tile("cam-sub"))))
                .await
                .unwrap();
            page.wait_for(&plays(&format!("{} video", tile("cam-main"))))
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                let transport = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(transport, "ws", "{camera}");
            }
            let snap = hub.snapshot();
            assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
            assert_eq!(snap.asked("cam-sub", Stream::Main), 0, "{snap:?}");
            assert!(
                snap.requests.iter().any(|r| r.camera == "cam-main"
                    && r.stream == Stream::Main
                    && r.mode == Mode::Keyframes),
                "{snap:?}"
            );
            assert!(
                snap.requests.iter().any(|r| r.camera == "cam-sub"
                    && r.stream == Stream::Sub
                    && r.mode == Mode::All),
                "{snap:?}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Makes the page believe its connection is HTTP/2 (`PerformanceNavigationTiming.nextHopProtocol`), before any page script
/// runs. The e2e server speaks plain HTTP/1.1, so this is the only way to reach the HTTP transport in a browser: the
/// decision itself is in `stream::plan::pick_transport` (table-tested), and the player reads the protocol once per page.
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

/// Criterion 1 and 6 (local, multiplexed page): the tiles of a client classed local on an HTTP/2 page play over HTTP
/// streaming (ADR 0008 section 8); the sub-stream tile asks for `sub` and the camera without a sub stream asks for `main`
/// in keyframes mode. The harness is HTTP/1.1, so the protocol is forced (see `pretend_http2`).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_local_clients_tiles_on_an_http2_page_play_over_http() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            pretend_http2(f).await;
            open_live(f).await;
            let page = f.page();
            page.wait_for(&plays(&format!("{} video", tile("cam-sub"))))
                .await
                .unwrap();
            page.wait_for(&plays(&format!("{} video", tile("cam-main"))))
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                let transport = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(transport, "http", "{camera}");
            }
            let snap = hub.snapshot();
            assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
            assert_eq!(snap.asked("cam-sub", Stream::Main), 0, "{snap:?}");
            assert!(
                snap.requests.iter().any(|r| r.camera == "cam-main"
                    && r.stream == Stream::Main
                    && r.mode == Mode::Keyframes),
                "{snap:?}"
            );
            assert!(
                snap.requests.iter().any(|r| r.camera == "cam-sub"
                    && r.stream == Stream::Sub
                    && r.mode == Mode::All),
                "{snap:?}"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// How many times the page asked for the capabilities (#570): once per page, whatever the number of tiles.
fn capability_requests(f: &Fixture) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.as_str() == "/api/v1/live/capabilities")
        .count()
}

/// #570: the server's `recommended` decides over what the page detects. The page believes it is on HTTP/2 (its own
/// detection alone would pick HTTP), the server sees the plain HTTP/1.1 connection and recommends `ws`: both tiles play over
/// the WebSocket, and the page asked for the capabilities exactly once for its two tiles.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_recommended_ws_makes_the_tiles_of_a_page_that_detects_h2_use_the_websocket() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            // Only the page pretends (not `pretend_http2`, which also tells the server).
            f.page()
                .send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'h2' }] : real(t)); })();" }),
                )
                .await
                .unwrap();
            open_live(f).await;
            let page = f.page();
            for camera in ["cam-sub", "cam-main"] {
                page.wait_for(&plays(&format!("{} video", tile(camera))))
                    .await
                    .unwrap();
                let transport = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(transport, "ws", "{camera}");
            }
            assert_eq!(capability_requests(f), 1, "{:?}", f.world().requests());
            let snap = hub.snapshot();
            assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// #570, the other way: the server sees (is told to describe) an h2 connection and recommends `http`, while the page
/// could not read its protocol (an empty `nextHopProtocol`: unknown, which alone would pick the WebSocket): both tiles
/// play over HTTP. (Round 1 pinned a page that read HTTP/1.1 here; that is the defect, see the next test.)
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_recommended_http_makes_the_tiles_of_a_page_that_cannot_read_its_protocol_use_http() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            f.world().describe_connections_as_h2();
            // Only the page pretends: its navigation entry reports this `nextHopProtocol`.
            f.page()
                .send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: '' }] : real(t)); })();" }),
                )
                .await
                .unwrap();
            open_live(f).await;
            let page = f.page();
            for camera in ["cam-sub", "cam-main"] {
                page.wait_for(&plays(&format!("{} video", tile(camera))))
                    .await
                    .unwrap();
                let transport = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(transport, "http", "{camera}");
            }
            assert_eq!(capability_requests(f), 1, "{:?}", f.world().requests());
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// #570 round 2: a page that positively read `http/1.1` never opens HTTP tiles, even when the server (told to describe
/// an h2 connection, as a trusted proxy's hop would be) recommends `http`: both tiles play over the WebSocket.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_recommended_http_does_not_move_the_tiles_of_a_page_that_read_http1_off_the_websocket() {
    tokio::time::timeout(GUARD, async {
        let (f, _hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            f.world().describe_connections_as_h2();
            // Only the page pretends: its navigation entry reports this `nextHopProtocol`.
            f.page()
                .send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": "(() => { const real = performance.getEntriesByType.bind(performance); performance.getEntriesByType = (t) => (t === 'navigation' ? [{ nextHopProtocol: 'http/1.1' }] : real(t)); })();" }),
                )
                .await
                .unwrap();
            open_live(f).await;
            let page = f.page();
            for camera in ["cam-sub", "cam-main"] {
                page.wait_for(&plays(&format!("{} video", tile(camera))))
                    .await
                    .unwrap();
                let transport = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(transport, "ws", "{camera}");
            }
            assert_eq!(capability_requests(f), 1, "{:?}", f.world().requests());
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 6 (remote): a client classed remote is refused HTTP live (`403 transport_not_allowed`) and plays the same
/// fixture over the WebSocket, without the user seeing an error.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_remote_clients_tiles_play_over_the_websocket() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Remote).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            page.wait_for(&plays(&format!("{} video", tile("cam-sub"))))
                .await
                .unwrap();
            page.wait_for(&plays(&format!("{} video", tile("cam-main"))))
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                let transport = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(transport, "ws", "{camera}");
                let state = page
                    .evaluate(&format!(
                        "document.querySelector({:?}).dataset.streamState",
                        tile(camera)
                    ))
                    .await
                    .unwrap();
                assert_eq!(state, "playing", "{camera}");
            }
            // The refused HTTP request never reached the hub: one subscription per tile, over the socket.
            let snap = hub.snapshot();
            assert_eq!(snap.asked("cam-sub", Stream::Sub), 1, "{snap:?}");
            assert_eq!(snap.requests.len(), 2, "{snap:?}");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 2: opening full screen asks for `stream=main`, Esc goes back to the grid at the same scroll offset, and the
/// request for the main stream is closed (the tiles, covered while it was open, play again).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn full_screen_asks_for_main_and_esc_returns_to_the_same_scroll_and_closes_it() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            page.wait_for(&plays(&format!("{} video", tile("cam-sub"))))
                .await
                .unwrap();
            // Give the page something to scroll and scroll it a little (CSSOM, which the CSP allows); the tile stays in view and
            // clickable.
            let y = page
                .evaluate(
                    "(() => { const d = document.createElement('div'); d.id = 'spacer'; d.style.height = '3000px'; document.body.appendChild(d); window.scrollTo(0, 100); return window.scrollY; })()",
                )
                .await
                .unwrap();
            assert_eq!(y, 100);

            click(&page, f.browser().layers(), &format!("{} .tile-open", tile("cam-sub"))).await;
            page.wait_for("!!document.querySelector('#live-full')").await.unwrap();
            let snap = hub
                .wait_until("the main stream is open and the tiles are closed", HUB_GUARD, |s| {
                    s.open_of("cam-sub", Stream::Main) == 1 && s.open == 1
                })
                .await
                .unwrap();
            assert!(
                snap.requests
                    .iter()
                    .any(|r| r.camera == "cam-sub" && r.stream == Stream::Main && r.mode == Mode::All),
                "{snap:?}"
            );
            page.wait_for(&plays("#live-full-video")).await.unwrap();
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live/cam-sub");
            assert_eq!(page.evaluate("window.scrollY").await.unwrap(), 100);

            press_escape(f).await;
            page.wait_for("!document.querySelector('#live-full')").await.unwrap();
            hub.wait_until("the main stream is closed and the tiles are back", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 0
                    && s.open_of("cam-sub", Stream::Sub) == 1
                    && s.open_of("cam-main", Stream::Main) == 1
            })
            .await
            .unwrap();
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live");
            assert_eq!(page.evaluate("window.scrollY").await.unwrap(), 100);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The other ways out: the browser's back button, the close button and a swipe down all return to the grid at the same
/// scroll offset and close the main stream; a link opened straight at `/live/<id>` closes to `/live`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn back_close_swipe_and_a_deep_link_leave_full_screen() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            page.wait_for("!!document.querySelector('.live-tile')").await.unwrap();
            page.evaluate(
                "(() => { const d = document.createElement('div'); d.style.height = '3000px'; document.body.appendChild(d); window.scrollTo(0, 100); return true; })()",
            )
            .await
            .unwrap();
            let open = format!("{} .tile-open", tile("cam-sub"));
            let swipe = "(() => { const e = document.querySelector('#live-full'); const fire = (t, y) => e.dispatchEvent(new PointerEvent(t, { pointerType: 'touch', clientX: 100, clientY: y, bubbles: true })); fire('pointerdown', 100); fire('pointerup', 300); return true; })()";
            for (how, script) in [
                ("back", "history.back()"),
                ("close button", "document.querySelector('#live-full-close').click()"),
                ("swipe down", swipe),
            ] {
                click(&page, f.browser().layers(), &open).await;
                page.wait_for("!!document.querySelector('#live-full')").await.unwrap();
                hub.wait_until(how, HUB_GUARD, |s| s.open_of("cam-sub", Stream::Main) == 1)
                    .await
                    .unwrap();
                page.evaluate(script).await.unwrap();
                page.wait_for("!document.querySelector('#live-full')").await.unwrap();
                hub.wait_until(how, HUB_GUARD, |s| {
                    s.open_of("cam-sub", Stream::Main) == 0 && s.open_of("cam-sub", Stream::Sub) == 1
                })
                .await
                .unwrap();
                assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live", "{how}");
                assert_eq!(page.evaluate("window.scrollY").await.unwrap(), 100, "{how}");
            }
            // A mouse drag down is not a swipe: only touch and pen close the view.
            click(&page, f.browser().layers(), &open).await;
            page.wait_for("!!document.querySelector('#live-full')").await.unwrap();
            page.evaluate(
                "(() => { const e = document.querySelector('#live-full'); const fire = (t, y) => e.dispatchEvent(new PointerEvent(t, { pointerType: 'mouse', clientX: 100, clientY: y, bubbles: true })); fire('pointerdown', 100); fire('pointerup', 400); return true; })()",
            )
            .await
            .unwrap();
            assert_eq!(page.evaluate("!!document.querySelector('#live-full')").await.unwrap(), true);
            page.evaluate("history.back()").await.unwrap();
            page.wait_for("!document.querySelector('#live-full')").await.unwrap();

            // A deep link: no step back in this tab's history belongs to the app, so close goes to the grid.
            f.open("/live/cam-sub").await.unwrap();
            page.wait_for("!!document.querySelector('#live-full')").await.unwrap();
            hub.wait_until("the deep link's main stream", HUB_GUARD, |s| s.open_of("cam-sub", Stream::Main) == 1)
                .await
                .unwrap();
            press_escape(f).await;
            page.wait_for("!document.querySelector('#live-full')").await.unwrap();
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live");
            hub.wait_until("the deep link's main stream is closed", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 0
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 3: hiding the page (the visibility API, and the `freeze` event) closes every live request, in the grid and in
/// the full-screen view alike, and showing it opens them again.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn hiding_the_page_closes_every_live_request() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            hub.wait_until("both tiles open", HUB_GUARD, |s| s.open == 2).await.unwrap();
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("every request closed by the hidden page", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                page.wait_for(&format!(
                    "document.querySelector({:?}).dataset.streamState === 'stopped'",
                    tile(camera)
                ))
                .await
                .unwrap();
            }
            page.evaluate(show_page()).await.unwrap();
            hub.wait_until("both tiles open again", HUB_GUARD, |s| s.open == 2).await.unwrap();
            page.wait_for(&plays(&format!("{} video", tile("cam-sub")))).await.unwrap();

            // The full-screen view holds one request, and a hidden page closes it too.
            click(&page, f.browser().layers(), &format!("{} .tile-open", tile("cam-sub"))).await;
            hub.wait_until("the full-screen stream", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 1 && s.open == 1
            })
            .await
            .unwrap();
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("the full-screen request closed", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            page.evaluate(show_page()).await.unwrap();
            hub.wait_until("the full-screen stream again", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 1
            })
            .await
            .unwrap();

            // A frozen page (`freeze`) is hidden too: the same visibility state is read when it fires.
            page.evaluate(
                "(() => { Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('freeze')); return true; })()",
            )
            .await
            .unwrap();
            hub.wait_until("closed by freeze", HUB_GUARD, |s| s.open == 0).await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Criterion 5: the full-screen view at 360, 768, 1280, 1920 and 2560 px, light and dark, each compared with its
/// committed baseline (`live-full.<width>.<theme>`, ADR 0011 sections 6 and 7). The page is hidden first, which closes the
/// stream and leaves the video element empty, so the picture is the same on every run (a frame of live video is not).
/// `WARDENLENS_BLESS=1` writes a baseline whose comparison failed (refused in CI).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn the_full_screen_view_shots_at_every_width_and_theme() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            open_live(f).await;
            f.open("/live/cam-sub").await.unwrap();
            f.wait_for(&format!(
                "{READY} === 'live' && !!document.querySelector('#live-full')"
            ))
            .await
            .unwrap();
            let page = f.page();
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("no stream while shooting", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            let baselines = f.baselines().unwrap();
            // Each shot: the view covers the window and holds no stream (read from the DOM, so a baseline blessed
            // with the wrong layout cannot pass quietly).
            f.matrix("live-full", &baselines, async |f, width, _theme| {
                let covers = f
                    .page()
                    .evaluate(&format!("(() => {{ const r = document.querySelector('#live-full').getBoundingClientRect(); return r.x === 0 && r.y === 0 && r.width === innerWidth && r.height === innerHeight && innerWidth === {width}; }})()"))
                    .await?;
                assert_eq!(covers, true, "the full-screen view must cover the window at {width} px");
                Ok(())
            })
            .await
            .unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Tiles that leave the viewport hold no request (ADR 0008 section 8, task #305), and play again when they return.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn tiles_that_leave_the_viewport_close_their_requests() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            hub.wait_until("both tiles open", HUB_GUARD, |s| s.open == 2).await.unwrap();
            page.evaluate(
                "(() => { const d = document.createElement('div'); d.style.height = '4000px'; document.body.appendChild(d); window.scrollTo(0, 3000); return true; })()",
            )
            .await
            .unwrap();
            hub.wait_until("both tiles closed out of view", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            page.evaluate("window.scrollTo(0, 0)").await.unwrap();
            hub.wait_until("both tiles open again", HUB_GUARD, |s| s.open == 2).await.unwrap();
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The same three ways a stream is closed (a hidden page, a tile leaving the viewport, Esc out of full screen), for a
/// client classed remote: its streams are `WebSockets`, and stopping one must end the session task and free the socket,
/// so the hub's open count drops to 0 and returns each time. The hub's count alone cannot see a leaked session task
/// (the socket is closed either way), so the page's own count of running WebSocket sessions (`data-ws-sessions` on the
/// live section, an RAII counter of `run_ws` calls) is asserted after every step too: removing
/// `shared.finish(Outcome::Stop)` from `close_connection` leaves it above zero after a hide and fails this test (task
/// #305 round 3; in round 2 this test passed with that line removed).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_remote_clients_websocket_streams_close_and_reopen() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Remote).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            hub.wait_until("both tiles open over the socket", HUB_GUARD, |s| s.open == 2)
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                assert_eq!(
                    page.evaluate(&format!("document.querySelector({:?}).dataset.transport", tile(camera)))
                        .await
                        .unwrap(),
                    "ws",
                    "{camera}"
                );
            }

            // A hidden page closes both sockets, and showing it opens them again.
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("hidden: every socket closed", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            sessions(&page, 0).await;
            page.evaluate(show_page()).await.unwrap();
            hub.wait_until("shown: both sockets open again", HUB_GUARD, |s| s.open == 2)
                .await
                .unwrap();
            sessions(&page, 2).await;
            page.wait_for(&plays(&format!("{} video", tile("cam-sub")))).await.unwrap();

            // Tiles scrolled out of the viewport close, and return.
            page.evaluate(
                "(() => { const d = document.createElement('div'); d.style.height = '4000px'; document.body.appendChild(d); window.scrollTo(0, 3000); return true; })()",
            )
            .await
            .unwrap();
            hub.wait_until("out of view: every socket closed", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            sessions(&page, 0).await;
            page.evaluate("window.scrollTo(0, 0)").await.unwrap();
            hub.wait_until("back in view: both sockets open again", HUB_GUARD, |s| s.open == 2)
                .await
                .unwrap();
            sessions(&page, 2).await;

            // Full screen holds one socket (the tiles are covered and closed); Esc closes it and the tiles return.
            click(&page, f.browser().layers(), &format!("{} .tile-open", tile("cam-sub"))).await;
            hub.wait_until("full screen: one main socket", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 1 && s.open == 1
            })
            .await
            .unwrap();
            sessions(&page, 1).await;
            assert_eq!(page.evaluate("document.querySelector('#live-full').dataset.transport").await.unwrap(), "ws");
            press_escape(f).await;
            page.wait_for("!document.querySelector('#live-full')").await.unwrap();
            hub.wait_until("Esc: the main socket closed and the tiles are back", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 0 && s.open == 2
            })
            .await
            .unwrap();
            sessions(&page, 2).await;
            // One Esc is one step back: the page is still the live page.
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The HTTP counterpart of `a_remote_clients_websocket_streams_close_and_reopen`: a client classed local on a page that
/// believes it is HTTP/2 (`pretend_http2`) streams over `fetch`, and each way a stream is closed (a hidden page, a tile
/// scrolled out of the viewport, Esc out of full screen) must abort that request, so the hub's open count drops to 0 and
/// returns, and free the tile's HTTP slot (`data-http-open`, asserted after every step). Mutation record (task #305
/// round 4): deleting `controller.abort()` from `Inner::close_connection` leaves the hub's count at 2 after a hide and
/// fails this test at "hidden: every request closed" (the hub still counts 2). Deleting only the slot release there is not
/// killed: the abort makes the request's task return at once and its drop frees the slot (the backstop), and the
/// assertions wait on conditions, so the difference is a few microtasks; the `released` flag and a `debug_assert` on
/// the counter guard against a double release.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_local_clients_http_streams_close_and_reopen() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Local).await;
        f.run(async |f| {
            pretend_http2(f).await;
            open_live(f).await;
            let page = f.page();
            hub.wait_until("both tiles open over HTTP", HUB_GUARD, |s| s.open == 2)
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                assert_eq!(
                    page.evaluate(&format!("document.querySelector({:?}).dataset.transport", tile(camera)))
                        .await
                        .unwrap(),
                    "http",
                    "{camera}"
                );
            }
            http_slots(&page, 2).await;
            sessions(&page, 0).await;

            // A hidden page aborts both requests, and showing it opens them again.
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("hidden: every request closed", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            http_slots(&page, 0).await;
            page.evaluate(show_page()).await.unwrap();
            hub.wait_until("shown: both requests open again", HUB_GUARD, |s| s.open == 2)
                .await
                .unwrap();
            http_slots(&page, 2).await;
            page.wait_for(&plays(&format!("{} video", tile("cam-sub")))).await.unwrap();

            // Tiles scrolled out of the viewport abort, and return.
            page.evaluate(
                "(() => { const d = document.createElement('div'); d.style.height = '4000px'; document.body.appendChild(d); window.scrollTo(0, 3000); return true; })()",
            )
            .await
            .unwrap();
            hub.wait_until("out of view: every request closed", HUB_GUARD, |s| s.open == 0)
                .await
                .unwrap();
            http_slots(&page, 0).await;
            page.evaluate("window.scrollTo(0, 0)").await.unwrap();
            hub.wait_until("back in view: both requests open again", HUB_GUARD, |s| s.open == 2)
                .await
                .unwrap();
            http_slots(&page, 2).await;

            // Full screen holds one request (the tiles are covered and closed); Esc aborts it and the tiles return.
            click(&page, f.browser().layers(), &format!("{} .tile-open", tile("cam-sub"))).await;
            hub.wait_until("full screen: one main request", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 1 && s.open == 1
            })
            .await
            .unwrap();
            http_slots(&page, 1).await;
            assert_eq!(page.evaluate("document.querySelector('#live-full').dataset.transport").await.unwrap(), "http");
            press_escape(f).await;
            page.wait_for("!document.querySelector('#live-full')").await.unwrap();
            hub.wait_until("Esc: the main request closed and the tiles are back", HUB_GUARD, |s| {
                s.open_of("cam-sub", Stream::Main) == 0 && s.open == 2
            })
            .await
            .unwrap();
            http_slots(&page, 2).await;
            sessions(&page, 0).await;
            assert_eq!(page.evaluate("location.pathname").await.unwrap(), "/live");
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A stop and a start in the same turn of the event loop (the page hidden and shown at once) must leave the new
/// connection owning its socket: the old session task finishes after the new one has stored its socket, and must clear
/// only its own slots. If it cleared the new one's, the next hide could not close that socket and the hub would keep it.
/// Mutation record (task #305 round 4): with both ownership guards of `release_slots` removed (the slots cleared
/// unconditionally) this test failed 10 of 10 runs (10/10), at the hub's open count after the final hide. It is a
/// timing-dependent race (the 24 cycles with 0 to 5 microtask gaps are what reach the bad order), so a single guard
/// removed or a different build could in principle pass a run; the 10/10 is for that mutant on this build.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_stop_and_a_start_in_one_turn_leave_the_new_websocket_closable() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Remote).await;
        f.run(async |f| {
            open_live(f).await;
            let page = f.page();
            hub.wait_until("both tiles open", HUB_GUARD, |s| s.open == 2).await.unwrap();
            // Hide and show with 0 to 5 microtask turns between them, several times: the reactive effect that stops
            // the stream runs in a microtask, and the turn on which the old session task resumes depends on how many
            // turns pass before the show. Some of these cycles put the stop, the start and the old task's end in
            // the order that matters.
            page.evaluate_awaited(&format!(
                "(async () => {{ for (let i = 0; i < 24; i++) {{ {} for (let k = 0; k < i % 6; k++) await Promise.resolve(); {} for (let k = 0; k < 3; k++) await Promise.resolve(); }} return true; }})()",
                "Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'hidden' }); document.dispatchEvent(new Event('visibilitychange'));",
                "Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => 'visible' }); document.dispatchEvent(new Event('visibilitychange'));",
            ))
            .await
            .unwrap();
            hub.wait_until("both tiles open again", HUB_GUARD, |s| s.open == 2).await.unwrap();
            sessions(&page, 2).await;
            page.evaluate(hide_page()).await.unwrap();
            hub.wait_until("hidden: every socket closed", HUB_GUARD, |s| s.open == 0).await.unwrap();
            sessions(&page, 0).await;
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// ADR 0008 section 8: on a multiplexed page at most `LIVE_STREAMS_PER_CONNECTION` (10) tiles hold an HTTP stream and the
/// rest use the socket. Twelve cameras at 1920 px show more than ten tiles; the HTTP/2 protocol is forced (see
/// `pretend_http2`), and only the tiles' `data-transport` is read (the plain HTTP/1.1 harness cannot carry ten HTTP
/// streams for real, and the decision, which is what this covers, is made before any connection opens).
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn at_most_ten_tiles_use_http_on_a_multiplexed_page_and_the_rest_use_the_websocket() {
    tokio::time::timeout(GUARD, async {
        let mut w = World::new().with_user("viewer-1", Role::Viewer).unwrap();
        for i in 0..12 {
            w = w.with_camera_and_sub(&format!("cam-{i}"), &format!("Camera {i}")).unwrap();
        }
        let hub = LiveHub::new().unwrap();
        let ui = dist::load_default().unwrap();
        let live = hub.settings(ClientClass::Local).unwrap();
        let f = Fixture::start_live(w, ui, live).await.unwrap();
        f.run(async |f| {
            pretend_http2(f).await;
            f.open("/login").await.unwrap();
            f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
            let body = json!({ "username": "viewer-1", "password": password() }).to_string();
            // Log in, then raise the grid's maximum to 16 tiles (the default 8 never reaches the HTTP budget).
            let status = f
                .page()
                .evaluate_awaited(&format!(
                    "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.json().then((j) => fetch('/api/v1/me/preferences', {{ method: 'PUT', headers: {{ 'Content-Type': 'application/json', 'X-Wardenlens-Csrf': j.csrf_token }}, body: JSON.stringify({{ grid_max: 16, tile_min_width: 160, tile_min_height: 90, recent_motion_minutes: 15, recap_speed: 1 }}) }})).then((r) => r.text().then(() => r.status)))"
                ))
                .await
                .unwrap();
            assert_eq!(status, 200, "the login and the preference");
            // The view is set before the tiles open: `set_view` waits for the page's requests to finish, and on this
            // HTTP/1.1 harness a forced-HTTP/2 page parks them behind its own streams.
            f.set_view(2560, Theme::Light).await.unwrap();
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            let page = f.page();
            let count = |transport: &str| {
                format!(
                    "Array.from(document.querySelectorAll('.live-tile')).filter((t) => t.dataset.transport === '{transport}' && t.dataset.streamState !== 'stopped').length"
                )
            };
            let seen = page.wait_for(&format!("{} + {} > 10", count("http"), count("ws"))).await;
            let dump = page.evaluate("Array.from(document.querySelectorAll('.live-tile')).map((t) => t.dataset.transport + ':' + t.dataset.streamState).join(' ')").await.unwrap();
            assert!(seen.is_ok(), "{dump}");
            // Settled: every streaming tile has chosen. Exactly ten are HTTP, however many more there are.
            page.wait_for(&format!("{} === 10 && {} >= 1", count("http"), count("ws"))).await.unwrap();
            assert_eq!(page.evaluate(&count("http")).await.unwrap(), 10);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// A remote client on a multiplexed page tries HTTP first (the page cannot know its class), is refused
/// `403 transport_not_allowed`, and from then on uses the socket for that tile: it plays, over `ws`, and the refused
/// requests never reached the hub. The capabilities fetch fails here (`503`, as for a server that cannot answer it), so the
/// page detects on its own, as before the document existed (#570): that is the path this test is about.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_remote_client_on_an_http2_page_is_refused_http_and_plays_over_the_websocket() {
    tokio::time::timeout(GUARD, async {
        let (f, hub) = start(ClientClass::Remote).await;
        f.run(async |f| {
            f.world().answer_503_on("/api/v1/live/capabilities");
            pretend_http2(f).await;
            open_live(f).await;
            let page = f.page();
            page.wait_for(&plays(&format!("{} video", tile("cam-sub"))))
                .await
                .unwrap();
            page.wait_for(&plays(&format!("{} video", tile("cam-main"))))
                .await
                .unwrap();
            for camera in ["cam-sub", "cam-main"] {
                assert_eq!(
                    page.evaluate(&format!(
                        "document.querySelector({:?}).dataset.transport",
                        tile(camera)
                    ))
                    .await
                    .unwrap(),
                    "ws",
                    "{camera}"
                );
            }
            assert_eq!(
                hub.snapshot().requests.len(),
                2,
                "one subscription per tile, over the socket"
            );
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
