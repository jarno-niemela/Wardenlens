//! #724 (follow-ups of #618): the live grid's recap window is the server's, through the real Leptos bundle in a real Chrome and
//! the real `wardenlens-api` recap, events and live-capabilities routes over the fake world (`World::with_clip_limits`).
//!
//! * the **wiring** (`live.rs` hands `limits.recap_window_secs` of the capabilities document to the motion store): a server set
//!   to 900 s and an event that ended 12 minutes ago give a playing recap, where the 600 s fallback gives none;
//! * the **hold**: no recap is asked for while the capabilities fetch is pending (a server window shorter than the fallback
//!   would be asked for an event it refuses);
//! * the **retry for the window**: a first capabilities fetch that failed is asked again by the page itself, so the window of a
//!   server set to 900 s still reaches a grid that never restarts a tile.
//!
//! The world: `cam-main` "Garage" with 30 s of recording around the event. The user's recent-motion window is 15 minutes (the
//! preference is set through the real route), so the server's window is what limits the recap. Times are relative to `T0`, the
//! world's start and the page's clock. Loopback only, an ephemeral port, no sleeps: every wait is a condition on the page (the
//! one real-time wait is the page's own 10 s backoff before it asks again, under a hang guard).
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
use wardenlens_core::live::{ClientClass, ClipLimits};
use wardenlens_core::user::Role;
use wardenlens_e2e::{
    EventSeed, Fixture, LiveHub, Run, START_UNIX_MS, Session, Theme, World, dist, password,
};

const READY: &str = "document.documentElement.getAttribute('data-wl-ready')";
const CAPABILITIES: &str = "/api/v1/live/capabilities";
const MIN: i64 = 60_000;
const T0: i64 = START_UNIX_MS;
/// The event of the tests: it ended 12 minutes before the start of the world, inside the user's 15 minutes and past the page's
/// 600 s fallback.
const ENDED: i64 = T0 - 12 * MIN;
const STARTED: i64 = ENDED - 24_000;
/// The same shape, ended 5 minutes ago: inside the fallback, past a server window of 60 s.
const ENDED_RECENT: i64 = T0 - 5 * MIN;
const STARTED_RECENT: i64 = ENDED_RECENT - 24_000;
/// How long the page may take to ask again after a failed fetch (its own backoff is 10 s of real time).
const RETRY_WAIT: Duration = Duration::from_secs(40);

/// A world with one camera, a minute of recording around the event, the event closed, and the server's recap window.
fn world(window_secs: u32, started: i64, ended: i64) -> World {
    let limits = ClipLimits::default().with_recap(30, window_secs).unwrap();
    let run = Run {
        ago_ms: T0.saturating_sub(started).saturating_add(30_000),
        segments: 30,
    };
    World::new()
        .with_clip_limits(limits)
        .with_user("viewer-1", Role::Viewer)
        .unwrap()
        .with_camera("cam-main", "Garage")
        .unwrap()
        .with_recordings("cam-main", &[run])
        .unwrap()
        .with_event(&EventSeed {
            id: 1,
            camera: "cam-main",
            kind: "motion",
            started_at_ms: started,
            ended_at_ms: Some(ended),
        })
        .unwrap()
}

async fn start(world: World) -> Fixture {
    let hub = LiveHub::new().unwrap();
    let live = hub.settings(ClientClass::Local).unwrap();
    Fixture::start_live(world, dist::load_default().unwrap(), live)
        .await
        .unwrap()
}

/// Signs in through the real login route and raises the user's recent-motion window to 15 minutes (the default 10 would end
/// the event's recap before the server's window does).
async fn sign_in(f: &Fixture) {
    f.open("/login").await.unwrap();
    f.wait_for(&format!("{READY} === 'login'")).await.unwrap();
    let body = json!({ "username": "viewer-1", "password": password() }).to_string();
    let status = f
        .page()
        .evaluate_awaited(&format!(
            "fetch('/api/v1/session', {{ method: 'POST', headers: {{ 'Content-Type': 'application/json' }}, body: {body:?} }}).then((r) => r.json().then((j) => fetch('/api/v1/me/preferences', {{ method: 'PUT', headers: {{ 'Content-Type': 'application/json', 'X-Wardenlens-Csrf': j.csrf_token }}, body: JSON.stringify({{ grid_max: 16, tile_min_width: 160, tile_min_height: 90, recent_motion_minutes: 15, recap_speed: 1 }}) }})).then((r) => r.text().then(() => r.status)))"
        ))
        .await
        .unwrap();
    assert_eq!(status, 200, "the login and the preference");
}

/// Opens the grid and waits until it has drawn the motion it was given.
async fn open_live(f: &Fixture) {
    f.set_view(1280, Theme::Light).await.unwrap();
    f.open("/live").await.unwrap();
    f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
    f.wait_for("document.getElementById('live-page')?.dataset.motionFeed === 'synced'")
        .await
        .unwrap();
}

const TILE: &str = "document.querySelector('.live-tile[data-camera-id=\"cam-main\"]')";

fn tile_attr(name: &str) -> String {
    format!("{TILE}?.dataset.{name}")
}

async fn recap_attr(page: &Session) -> String {
    page.evaluate(&format!("String({})", tile_attr("recap")))
        .await
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn requests_of(f: &Fixture, prefix: &str) -> usize {
    f.world()
        .requests()
        .iter()
        .filter(|r| r.starts_with(prefix))
        .count()
}

fn recap_requests(f: &Fixture) -> usize {
    requests_of(f, "/api/v1/cameras/cam-main/recap")
}

/// A round trip to the server: every request the page made before it has been logged (the server logs on arrival), so a count read
/// after it is not early.
async fn round_trip(f: &Fixture) {
    let status = f
        .page()
        .evaluate_awaited("fetch('/api/v1/cameras').then((r) => r.text().then(() => r.status))")
        .await
        .unwrap();
    assert_eq!(status, 200);
}

/// The wiring: the server's 900 s reaches the grid. An event that ended 12 minutes ago is past the 600 s fallback and inside
/// 900 s; the amber tile plays its recap. Without `live.rs` handing the window to the store the tile says `none`.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_server_window_of_900_s_gives_a_recap_to_an_event_that_ended_12_minutes_ago() {
    tokio::time::timeout(GUARD, async {
        let f = start(world(900, STARTED, ENDED)).await;
        f.run(async |f| {
            sign_in(f).await;
            open_live(f).await;
            f.wait_for(&format!("{} === 'recent'", tile_attr("motion")))
                .await
                .unwrap();
            f.wait_for(&format!("{} === 'playing'", tile_attr("recap")))
                .await
                .unwrap();
            assert_eq!(recap_requests(f), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// Holds the page's capabilities request (until `window.__release_caps()` is called) and counts it in `window.__caps_held`;
/// every other request goes through.
const HOLD_CAPABILITIES: &str = "(() => { const real = window.fetch.bind(window); window.__caps_held = 0; window.__caps_released = false; window.fetch = (...a) => { const url = String(a[0] instanceof Request ? a[0].url : a[0]); if (!url.includes('/live/capabilities')) return real(...a); window.__caps_held += 1; return new Promise((resolve, reject) => { const go = () => real(...a).then((r) => { window.__caps_released = true; resolve(r); }, reject); if (window.__caps_go) go(); else window.__release_caps = () => { window.__caps_go = true; go(); }; }); }; })();";

/// The hold: while the capabilities fetch is pending, the grid asks for no recap. The server's window is 60 s and the event ended 5
/// minutes ago: the 600 s fallback would ask for it (and the server refuse it, `404`). Without the hold there is one request.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn no_recap_is_asked_for_while_the_capabilities_are_pending() {
    tokio::time::timeout(GUARD, async {
        let f = start(world(60, STARTED_RECENT, ENDED_RECENT)).await;
        f.run(async |f| {
            sign_in(f).await;
            f.page()
                .send(
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": HOLD_CAPABILITIES }),
                )
                .await
                .unwrap();
            f.set_view(1280, Theme::Light).await.unwrap();
            f.open("/live").await.unwrap();
            f.wait_for(&format!("{READY} === 'live'")).await.unwrap();
            let page = f.page();
            // The tile is amber (the event is inside the user's window) while the capabilities request is still held.
            f.wait_for(&format!("{} === 'recent'", tile_attr("motion")))
                .await
                .unwrap();
            f.wait_for("window.__caps_held >= 1").await.unwrap();
            round_trip(f).await;
            assert_eq!(
                page.evaluate("window.__caps_released").await.unwrap(),
                json!(false)
            );
            assert_eq!(recap_requests(f), 0, "{:?}", f.world().requests());
            assert_eq!(recap_attr(&page).await, "none");
            // The answer comes: the window is 60 s, the event is past it, so there is still nothing to ask for.
            page.evaluate("(window.__release_caps(), true)")
                .await
                .unwrap();
            f.wait_for("window.__caps_released === true").await.unwrap();
            round_trip(f).await;
            assert_eq!(recap_requests(f), 0, "{:?}", f.world().requests());
            assert_eq!(recap_attr(&page).await, "none");
            assert_eq!(requests_of(f, CAPABILITIES), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}

/// The retry for the window: the first capabilities fetch answers `503`, the grid uses the 600 s fallback (no recap for an event
/// that ended 12 minutes ago), the server recovers, and the page asks again by itself after its 10 s backoff: the server's 900 s
/// arrives and the tile plays its recap. No tile restarted. Without the page's own retry the tile stays `none` until a reload.
#[tokio::test]
#[ignore = "needs Chrome and the built bundle; run by scripts/gate-ui"]
async fn a_failed_capabilities_fetch_is_asked_again_for_the_recap_window() {
    tokio::time::timeout(GUARD, async {
        let f = start(world(900, STARTED, ENDED)).await;
        f.run(async |f| {
            sign_in(f).await;
            f.world().answer_503_on(CAPABILITIES);
            open_live(f).await;
            let page = f.page();
            f.wait_for(&format!("{} === 'recent'", tile_attr("motion")))
                .await
                .unwrap();
            f.wait_for(&format!("{} === 'none'", tile_attr("recap")))
                .await
                .unwrap();
            assert_eq!(requests_of(f, CAPABILITIES), 1);
            assert_eq!(recap_requests(f), 0);
            // The server recovers; the page asks again by itself.
            f.world().stop_answering_503_on(CAPABILITIES);
            page.wait_for_within(&format!("{} === 'playing'", tile_attr("recap")), RETRY_WAIT)
                .await
                .unwrap();
            assert_eq!(requests_of(f, CAPABILITIES), 2);
            assert_eq!(recap_requests(f), 1);
        })
        .await
        .unwrap();
    })
    .await
    .expect("the test hung");
}
